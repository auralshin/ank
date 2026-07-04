#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Declarative market construction.
//!
//! A *market* is a set of named assets plus the protocols listed against them.
//! [`Market`] describes one as data; [`Market::build`] resolves the asset names
//! to [`TokenId`]s, validates the description, and returns a [`Registry`] — the
//! `IndexMap<String, Box<dyn Protocol>>` the engine runs, plus the name → id
//! mapping used to build it.
//!
//! ```
//! use ank_market::{Asset, Market, Reserve, Spoke};
//!
//! const WAD: u128 = 1_000_000_000_000_000_000;
//!
//! let market = Market::new()
//!     .asset("WETH", Asset::new(3_000 * WAD).risk_bps(0))
//!     .asset("USDC", Asset::new(WAD).risk_bps(0))
//!     .aave_v4(|a| {
//!         a.spoke(
//!             "core",
//!             Spoke::new()
//!                 .ltv_bps(8_000)
//!                 .liq_threshold_bps(8_500)
//!                 .credit_line("USDC", 1_000_000 * WAD),
//!         )
//!     })
//!     .aave_v3(|a| a.reserve("WETH", Reserve::new().ltv_bps(8_000)))
//!     .build()
//!     .unwrap();
//!
//! assert!(market.protocol("aave-v4").is_some());
//! assert_ne!(market.token("WETH"), market.token("USDC"));
//! ```
//!
//! ## Defaults
//!
//! The parameter defaults reproduce the hardcoded registry in
//! `apps/api/src/registry.rs`: LTV 8000 bps, liquidation threshold 8250 bps,
//! a `1e18` RAY-per-tick borrow rate, 5000 bps close factor, 500 bps
//! liquidation bonus and no protocol fee. [`Market::aave_v3_default`] and
//! [`Market::aave_v4_default`] assemble whole markets from them.
//!
//! ## Units
//!
//! Prices, amounts and credit lines are 1e18-scaled (WAD). Rates are 1e27
//! (RAY) per tick. LTVs, thresholds, bonuses and collateral risk are basis
//! points.

use ank_accounting::{Timestamp, TokenId};
use ank_protocol::Protocol;
use ank_protocol_aave_v3 as v3;
use ank_protocol_aave_v4 as v4;
use ank_protocol_lido as lido;
use ank_protocol_uniswap_v3 as uni;
use anyhow::{anyhow, bail, Result};
use indexmap::{IndexMap, IndexSet};
use serde_json::json;

/// `1e18`, the scale of every price and amount here.
pub const WAD: u128 = 1_000_000_000_000_000_000;

/// Default loan-to-value, in bps.
pub const DEFAULT_LTV_BPS: u16 = 8_000;
/// Default liquidation threshold, in bps.
pub const DEFAULT_LIQ_THRESHOLD_BPS: u16 = 8_250;
/// Default per-tick borrow rate, in RAY.
pub const DEFAULT_RATE_RAY_PER_TICK: u128 = WAD;
/// Default share of a position one liquidation may repay, in bps.
pub const DEFAULT_CLOSE_FACTOR_BPS: u16 = 5_000;
/// Default collateral bonus paid to a liquidator, in bps.
pub const DEFAULT_LIQ_BONUS_BPS: u16 = 500;

/// Token id the auto-assigner starts from. `0` is left free so callers can pin
/// it themselves.
const FIRST_AUTO_TOKEN_ID: u32 = 1;

/// Protocols are constructed at tick 0, so a run that starts later accrues from
/// there — the same convention as the registry this replaces.
const GENESIS_TS: Timestamp = 0;

// ------------------------------------------------------------------- assets

/// One asset in the market: its price plus the risk parameters that every
/// protocol listing it inherits.
#[derive(Clone, Debug)]
pub struct Asset {
    price_e18: u128,
    risk_bps: u32,
    rate_ray_per_tick: u128,
    token_id: Option<u32>,
}

impl Asset {
    /// An asset priced at `price_e18` (WAD), zero collateral risk, and
    /// [`DEFAULT_RATE_RAY_PER_TICK`].
    pub fn new(price_e18: u128) -> Self {
        Self {
            price_e18,
            risk_bps: 0,
            rate_ray_per_tick: DEFAULT_RATE_RAY_PER_TICK,
            token_id: None,
        }
    }

    /// Aave V4 collateral risk in bps: the premium a borrower pays for posting
    /// this asset. `0` is the highest quality.
    pub fn risk_bps(mut self, bps: u32) -> Self {
        self.risk_bps = bps;
        self
    }

    /// Per-tick borrow rate in RAY — the growth added each tick, not `1 + g`.
    pub fn rate_ray_per_tick(mut self, rate: u128) -> Self {
        self.rate_ray_per_tick = rate;
        self
    }

    /// Pin this asset to a [`TokenId`]. Needed when the ids have to line up
    /// with an external source (a price feed, a replay file); otherwise
    /// [`Market::build`] assigns them in declaration order.
    pub fn token_id(mut self, id: u32) -> Self {
        self.token_id = Some(id);
        self
    }
}

// ------------------------------------------------------------------ aave v4

/// One Aave V4 Spoke: the user-facing market, drawing on the Hub's liquidity
/// under a credit line.
///
/// The Spoke lists every Hub asset, so all of them can be posted as collateral;
/// only the ones given a [`credit_line`](Spoke::credit_line) can be borrowed.
#[derive(Clone, Debug)]
pub struct Spoke {
    ltv_bps: u16,
    liq_threshold_bps: u16,
    liquidation: v4::LiquidationConfig,
    credit_lines: IndexMap<String, u128>,
    risk_overrides: IndexMap<String, (u16, u16)>,
}

impl Default for Spoke {
    /// [`DEFAULT_LTV_BPS`] / [`DEFAULT_LIQ_THRESHOLD_BPS`], V4's default
    /// liquidation parameters, and no credit lines.
    fn default() -> Self {
        Self {
            ltv_bps: DEFAULT_LTV_BPS,
            liq_threshold_bps: DEFAULT_LIQ_THRESHOLD_BPS,
            liquidation: v4::LiquidationConfig::default(),
            credit_lines: IndexMap::new(),
            risk_overrides: IndexMap::new(),
        }
    }
}

impl Spoke {
    /// A Spoke with the default parameters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Borrow power granted against every asset this Spoke lists, in bps.
    pub fn ltv_bps(mut self, bps: u16) -> Self {
        self.ltv_bps = bps;
        self
    }

    /// Liquidation threshold applied to every asset this Spoke lists, in bps.
    pub fn liq_threshold_bps(mut self, bps: u16) -> Self {
        self.liq_threshold_bps = bps;
        self
    }

    /// Ceiling on what this Spoke may draw of `asset` from the Hub (WAD).
    /// Assets without one cannot be borrowed here.
    pub fn credit_line(mut self, asset: impl Into<String>, credit_e18: u128) -> Self {
        self.credit_lines.insert(asset.into(), credit_e18);
        self
    }

    /// Override this Spoke's LTV and threshold for a single asset.
    pub fn asset_risk(
        mut self,
        asset: impl Into<String>,
        ltv_bps: u16,
        liq_threshold_bps: u16,
    ) -> Self {
        self.risk_overrides
            .insert(asset.into(), (ltv_bps, liq_threshold_bps));
        self
    }

    /// Liquidation parameters: target health factor and Dutch-auction bonus.
    pub fn liquidation(mut self, cfg: v4::LiquidationConfig) -> Self {
        self.liquidation = cfg;
        self
    }

    fn risk_for(&self, asset: &str) -> (u16, u16) {
        self.risk_overrides
            .get(asset)
            .copied()
            .unwrap_or((self.ltv_bps, self.liq_threshold_bps))
    }
}

/// The Aave V4 deployment: which assets the Hub lists, and the Spokes on it.
#[derive(Clone, Debug, Default)]
pub struct AaveV4Spec {
    hub_assets: IndexSet<String>,
    spokes: IndexMap<String, Spoke>,
}

impl AaveV4Spec {
    /// List an asset on the Hub. Naming none lists every market asset.
    pub fn hub_asset(mut self, asset: impl Into<String>) -> Self {
        self.hub_assets.insert(asset.into());
        self
    }

    /// Attach a Spoke under `id`.
    pub fn spoke(mut self, id: impl Into<String>, spoke: Spoke) -> Self {
        self.spokes.insert(id.into(), spoke);
        self
    }
}

// ------------------------------------------------------------------ aave v3

/// One Aave V3 reserve. Price and borrow rate come from the [`Asset`].
#[derive(Clone, Debug)]
pub struct Reserve {
    ltv_bps: u16,
    liq_threshold_bps: u16,
    close_factor_bps: u16,
    liq_bonus_bps: u16,
    protocol_fee_bps: u16,
}

impl Default for Reserve {
    /// The `registry.rs` values: 8000 / 8250 bps, 50% close factor, 5% bonus,
    /// no protocol fee.
    fn default() -> Self {
        Self {
            ltv_bps: DEFAULT_LTV_BPS,
            liq_threshold_bps: DEFAULT_LIQ_THRESHOLD_BPS,
            close_factor_bps: DEFAULT_CLOSE_FACTOR_BPS,
            liq_bonus_bps: DEFAULT_LIQ_BONUS_BPS,
            protocol_fee_bps: 0,
        }
    }
}

impl Reserve {
    /// A reserve with the default parameters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Borrow power granted against this collateral, in bps.
    pub fn ltv_bps(mut self, bps: u16) -> Self {
        self.ltv_bps = bps;
        self
    }

    /// Health-factor threshold for this collateral, in bps.
    pub fn liq_threshold_bps(mut self, bps: u16) -> Self {
        self.liq_threshold_bps = bps;
        self
    }

    /// Share of a position one liquidation may repay, in bps.
    pub fn close_factor_bps(mut self, bps: u16) -> Self {
        self.close_factor_bps = bps;
        self
    }

    /// Collateral bonus paid to a liquidator, in bps.
    pub fn liq_bonus_bps(mut self, bps: u16) -> Self {
        self.liq_bonus_bps = bps;
        self
    }

    /// Share of seized collateral kept by the protocol, in bps.
    pub fn protocol_fee_bps(mut self, bps: u16) -> Self {
        self.protocol_fee_bps = bps;
        self
    }
}

/// The Aave V3 deployment: one reserve per listed asset.
#[derive(Clone, Debug, Default)]
pub struct AaveV3Spec {
    reserves: IndexMap<String, Reserve>,
}

impl AaveV3Spec {
    /// List `asset` as a reserve.
    pub fn reserve(mut self, asset: impl Into<String>, reserve: Reserve) -> Self {
        self.reserves.insert(asset.into(), reserve);
        self
    }
}

// -------------------------------------------------------------- lido / uni

/// Liquid-staking parameters: stake one asset, receive a non-rebasing share
/// token that grows at `rate_ray_per_tick`.
#[derive(Clone, Debug)]
pub struct Staking {
    rate_ray_per_tick: u128,
}

impl Default for Staking {
    /// [`DEFAULT_RATE_RAY_PER_TICK`].
    fn default() -> Self {
        Self {
            rate_ray_per_tick: DEFAULT_RATE_RAY_PER_TICK,
        }
    }
}

impl Staking {
    /// Staking with the default reward rate.
    pub fn new() -> Self {
        Self::default()
    }

    /// Per-tick reward index growth, in RAY.
    pub fn rate_ray_per_tick(mut self, rate: u128) -> Self {
        self.rate_ray_per_tick = rate;
        self
    }
}

/// Uniswap V3 pool parameters, with optional bootstrap liquidity.
#[derive(Clone, Debug)]
pub struct Pool {
    fee_bps: u16,
    tick_spacing: i32,
    bootstrap: Option<(u128, u128)>,
}

impl Default for Pool {
    /// The `registry.rs` pool: 0.30% fee, tick spacing 60, no liquidity.
    fn default() -> Self {
        Self {
            fee_bps: 30,
            tick_spacing: 60,
            bootstrap: None,
        }
    }
}

impl Pool {
    /// A pool with the default parameters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Swap fee in bps. This is the only place the fee tier is set — callers
    /// that expose it to users must pass it here.
    pub fn fee_bps(mut self, bps: u16) -> Self {
        self.fee_bps = bps;
        self
    }

    /// Tick spacing, which must match the fee tier (60 for 0.30%).
    pub fn tick_spacing(mut self, spacing: i32) -> Self {
        self.tick_spacing = spacing;
        self
    }

    /// Seed the pool with liquidity at construction, so the first swap has a
    /// counterparty.
    pub fn bootstrap(mut self, amount0: u128, amount1: u128) -> Self {
        self.bootstrap = Some((amount0, amount1));
        self
    }
}

// ------------------------------------------------------------------ registry

/// A built market: the protocols to run, and the asset names behind their
/// token ids.
pub struct Registry {
    /// Protocols keyed by [`Protocol::id`], in declaration order.
    pub protocols: IndexMap<String, Box<dyn Protocol>>,
    /// Asset name → token id, in declaration order.
    pub tokens: IndexMap<String, TokenId>,
}

impl Registry {
    /// Token id for an asset name.
    pub fn token(&self, asset: &str) -> Option<TokenId> {
        self.tokens.get(asset).copied()
    }

    /// Asset name behind a token id — the reverse of [`Registry::token`], for
    /// turning protocol views back into something readable.
    pub fn asset_name(&self, token: TokenId) -> Option<&str> {
        self.tokens
            .iter()
            .find(|(_, t)| **t == token)
            .map(|(n, _)| n.as_str())
    }

    /// Borrow a protocol by id (`"aave-v4"`, `"lido"`, …).
    pub fn protocol(&self, id: &str) -> Option<&dyn Protocol> {
        self.protocols.get(id).map(|p| p.as_ref())
    }

    /// Mutably borrow a protocol by id.
    pub fn protocol_mut(&mut self, id: &str) -> Option<&mut (dyn Protocol + 'static)> {
        self.protocols.get_mut(id).map(|p| p.as_mut())
    }

    /// Take the protocol map, dropping the name mapping.
    pub fn into_protocols(self) -> IndexMap<String, Box<dyn Protocol>> {
        self.protocols
    }
}

// -------------------------------------------------------------------- market

/// A market description: assets, then the protocols listed against them.
///
/// Every method is a builder step; nothing is validated until
/// [`build`](Market::build).
#[derive(Clone, Debug, Default)]
pub struct Market {
    assets: Vec<(String, Asset)>,
    aave_v4: Option<AaveV4Spec>,
    aave_v3: Option<AaveV3Spec>,
    lido: Option<(String, String, Staking)>,
    uniswap_v3: Option<(String, String, Pool)>,
}

impl Market {
    /// An empty market.
    pub fn new() -> Self {
        Self::default()
    }

    /// Declare an asset. Names are how everything else refers to it.
    pub fn asset(mut self, name: impl Into<String>, asset: Asset) -> Self {
        self.assets.push((name.into(), asset));
        self
    }

    /// Configure the Aave V4 deployment. Calling it again extends the existing
    /// spec rather than replacing it.
    pub fn aave_v4(mut self, f: impl FnOnce(AaveV4Spec) -> AaveV4Spec) -> Self {
        self.aave_v4 = Some(f(self.aave_v4.take().unwrap_or_default()));
        self
    }

    /// Configure the Aave V3 deployment. Calling it again extends the existing
    /// spec rather than replacing it.
    pub fn aave_v3(mut self, f: impl FnOnce(AaveV3Spec) -> AaveV3Spec) -> Self {
        self.aave_v3 = Some(f(self.aave_v3.take().unwrap_or_default()));
        self
    }

    /// Add liquid staking of `stake_asset` into `receive_asset`.
    pub fn lido(
        mut self,
        stake_asset: impl Into<String>,
        receive_asset: impl Into<String>,
        staking: Staking,
    ) -> Self {
        self.lido = Some((stake_asset.into(), receive_asset.into(), staking));
        self
    }

    /// Add a Uniswap V3 pool over an asset pair.
    pub fn uniswap_v3(
        mut self,
        token0: impl Into<String>,
        token1: impl Into<String>,
        pool: Pool,
    ) -> Self {
        self.uniswap_v3 = Some((token0.into(), token1.into(), pool));
        self
    }

    /// Validate the description and construct the protocols.
    ///
    /// # Errors
    ///
    /// Names the offending asset or spoke when an asset is declared twice, two
    /// assets claim one token id, an asset has no price, a protocol references
    /// an asset that was never declared, or a Spoke credits an asset the Hub
    /// does not list.
    pub fn build(self) -> Result<Registry> {
        let resolved = resolve_assets(&self.assets)?;
        let tokens: IndexMap<String, TokenId> = resolved
            .iter()
            .map(|(name, (id, _))| (name.clone(), *id))
            .collect();

        let mut protocols: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();

        if let Some(spec) = self.aave_v4 {
            protocols.insert("aave-v4".to_string(), Box::new(build_v4(&spec, &resolved)?));
        }
        if let Some(spec) = self.aave_v3 {
            protocols.insert("aave-v3".to_string(), Box::new(build_v3(&spec, &resolved)?));
        }
        if let Some((stake, receive, cfg)) = self.lido {
            let token_in = lookup(&tokens, &stake, "lido")?;
            let token_out = lookup(&tokens, &receive, "lido")?;
            protocols.insert(
                "lido".to_string(),
                Box::new(lido::Lido::new(lido::LidoConfig {
                    token_in,
                    token_out,
                    reward_rate_ray_per_tick: cfg.rate_ray_per_tick,
                })),
            );
        }
        if let Some((name0, name1, pool)) = self.uniswap_v3 {
            let token0 = lookup(&tokens, &name0, "the uniswap-v3 pool")?;
            let token1 = lookup(&tokens, &name1, "the uniswap-v3 pool")?;
            let mut univ3 = uni::Uniswapv3::new(uni::PoolConfig {
                token0,
                token1,
                fee_bps: pool.fee_bps,
                tick_spacing: pool.tick_spacing,
            });
            if let Some((amount0, amount1)) = pool.bootstrap {
                univ3.apply_historical(
                    GENESIS_TS,
                    None,
                    json!({
                        "kind": "add_liquidity",
                        "token0": token0.0,
                        "token1": token1.0,
                        "amount0": amount0.to_string(),
                        "amount1": amount1.to_string(),
                    }),
                )?;
            }
            protocols.insert("uniswap-v3".to_string(), Box::new(univ3));
        }

        Ok(Registry { protocols, tokens })
    }

    /// The market `apps/api/src/registry.rs` hardcodes: Aave V3 over WETH and
    /// wstETH, Lido staking ETH into wstETH, and a 0.30% WETH/USDC pool seeded
    /// with 100 WETH / 180 USDC. Token ids are pinned to the values that file
    /// uses (WETH 1, USDC 6, wstETH 102).
    pub fn aave_v3_default() -> Self {
        registry_assets()
            .aave_v3(|a| {
                a.reserve("WETH", Reserve::new())
                    .reserve("wstETH", Reserve::new())
            })
            .lido("WETH", "wstETH", Staking::new())
            .uniswap_v3("WETH", "USDC", Pool::new().bootstrap(100 * WAD, 180 * WAD))
    }

    /// The same assets, Lido and Uniswap pool as [`Market::aave_v3_default`],
    /// with the lending market expressed as a V4 Hub plus a single `core`
    /// Spoke at the same LTV and threshold.
    ///
    /// V4 has no counterpart in `registry.rs`, so the credit lines are this
    /// crate's choice: 10M USDC and 10k of each ETH asset, enough that the
    /// Hub's own liquidity is the binding constraint.
    pub fn aave_v4_default() -> Self {
        registry_assets()
            .aave_v4(|a| {
                a.spoke(
                    "core",
                    Spoke::new()
                        .credit_line("USDC", 10_000_000 * WAD)
                        .credit_line("WETH", 10_000 * WAD)
                        .credit_line("wstETH", 10_000 * WAD),
                )
            })
            .lido("WETH", "wstETH", Staking::new())
            .uniswap_v3("WETH", "USDC", Pool::new().bootstrap(100 * WAD, 180 * WAD))
    }
}

/// The three assets `registry.rs` deals in, at its prices and token ids. USDC
/// has no price there — it only appears in the Uniswap pool — so it is listed
/// at $1.
fn registry_assets() -> Market {
    Market::new()
        .asset("WETH", Asset::new(3_000 * WAD).token_id(1))
        .asset("USDC", Asset::new(WAD).token_id(6))
        .asset("wstETH", Asset::new(3_000 * WAD).token_id(102))
}

// ----------------------------------------------------------------- validation

/// Assign a token id to every asset, rejecting duplicate names, duplicate ids
/// and missing prices.
fn resolve_assets(assets: &[(String, Asset)]) -> Result<IndexMap<String, (TokenId, Asset)>> {
    let mut seen: IndexSet<&str> = IndexSet::new();
    let mut pinned: IndexMap<u32, &str> = IndexMap::new();

    for (name, asset) in assets {
        if !seen.insert(name.as_str()) {
            bail!("duplicate asset {name:?}");
        }
        if asset.price_e18 == 0 {
            bail!("asset {name:?} has no price (price_e18 is 0)");
        }
        if let Some(id) = asset.token_id {
            if let Some(other) = pinned.insert(id, name.as_str()) {
                bail!("assets {other:?} and {name:?} both claim token id {id}");
            }
        }
    }

    let mut next = FIRST_AUTO_TOKEN_ID;
    let mut out = IndexMap::new();
    for (name, asset) in assets {
        let id = match asset.token_id {
            Some(id) => id,
            None => {
                while pinned.contains_key(&next) {
                    next += 1;
                }
                let id = next;
                next += 1;
                id
            }
        };
        out.insert(name.clone(), (TokenId(id), asset.clone()));
    }
    Ok(out)
}

fn lookup(tokens: &IndexMap<String, TokenId>, asset: &str, referrer: &str) -> Result<TokenId> {
    tokens
        .get(asset)
        .copied()
        .ok_or_else(|| anyhow!("unknown asset {asset:?} referenced by {referrer}"))
}

// -------------------------------------------------------------- construction

fn build_v4(
    spec: &AaveV4Spec,
    resolved: &IndexMap<String, (TokenId, Asset)>,
) -> Result<v4::AaveV4> {
    let hub_assets: Vec<&str> = if spec.hub_assets.is_empty() {
        resolved.keys().map(|n| n.as_str()).collect()
    } else {
        spec.hub_assets.iter().map(|n| n.as_str()).collect()
    };

    let mut market = v4::AaveV4::new();
    for name in &hub_assets {
        let (token, asset) = resolved
            .get(*name)
            .ok_or_else(|| anyhow!("unknown asset {name:?} referenced by the aave-v4 hub"))?;
        market.add_hub_asset(
            *token,
            v4::HubAssetConfig {
                price_e18: asset.price_e18,
                base_rate_ray_per_tick: asset.rate_ray_per_tick,
                collateral_risk_bps: asset.risk_bps,
            },
        )?;
    }

    for (id, spoke) in &spec.spokes {
        // Check the Spoke's own references first, so the error names the Spoke
        // rather than surfacing as the Hub's "not listed" complaint.
        for asset in spoke.credit_lines.keys().chain(spoke.risk_overrides.keys()) {
            if !resolved.contains_key(asset) {
                bail!("unknown asset {asset:?} referenced by spoke {id:?}");
            }
        }
        for asset in spoke.credit_lines.keys() {
            if !hub_assets.contains(&asset.as_str()) {
                bail!("spoke {id:?} credits asset {asset:?}, which the aave-v4 hub does not list");
            }
        }

        market.add_spoke(id.clone(), spoke.liquidation.clone());
        for name in &hub_assets {
            let (token, _) = &resolved[*name];
            let (ltv_bps, liq_threshold_bps) = spoke.risk_for(name);
            market.add_spoke_reserve(
                id,
                *token,
                v4::SpokeReserveConfig {
                    ltv_bps,
                    liq_threshold_bps,
                    credit_line_e18: spoke.credit_lines.get(*name).copied().unwrap_or(0),
                },
            )?;
        }
    }
    Ok(market)
}

fn build_v3(
    spec: &AaveV3Spec,
    resolved: &IndexMap<String, (TokenId, Asset)>,
) -> Result<v3::AaveV3> {
    let mut market: Option<v3::AaveV3> = None;
    for (name, reserve) in &spec.reserves {
        let (token, asset) = resolved
            .get(name)
            .ok_or_else(|| anyhow!("unknown asset {name:?} referenced by an aave-v3 reserve"))?;
        let cfg = v3::ReserveConfig {
            ltv_bps: reserve.ltv_bps,
            liq_threshold_bps: reserve.liq_threshold_bps,
            price_e18: asset.price_e18,
            variable_rate_ray_per_tick: asset.rate_ray_per_tick,
            liq_fraction_bps: DEFAULT_CLOSE_FACTOR_BPS, // legacy field, unused by the protocol
            liq_close_factor_bps: reserve.close_factor_bps,
            liq_bonus_bps: reserve.liq_bonus_bps,
            protocol_fee_bps: reserve.protocol_fee_bps,
        };
        match market.as_mut() {
            // `with_token` is what enables auto-liquidation, so the first
            // reserve has to go through it.
            None => market = Some(v3::AaveV3::with_token(*token, cfg, GENESIS_TS)),
            Some(m) => m.add_token(*token, cfg, GENESIS_TS),
        }
    }
    Ok(market.unwrap_or_default())
}
