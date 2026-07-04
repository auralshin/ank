//! Adapter for the official Aave protocol subgraph.
//!
//! Field names and units follow `schemas/v3.schema.graphql` in
//! [aave/protocol-subgraphs](https://github.com/aave/protocol-subgraphs). This
//! module does no networking: you run [`RESERVES_QUERY`] with whatever GraphQL
//! client you already use, hand the response body here, and get an
//! [`AaveSnapshot`] back.
//!
//! ```no_run
//! # use ank_ingest::{subgraph, TargetModel};
//! # fn post(_url: &str, _q: &str) -> String { unimplemented!() }
//! let url = subgraph::gateway_url(&std::env::var("GRAPH_API_KEY").unwrap(),
//!                                 subgraph::ids::ETHEREUM_V3);
//! let body = post(&url, subgraph::RESERVES_QUERY);
//!
//! let opts = subgraph::MappingOptions::default()
//!     .token("WETH", 1)
//!     .token("USDC", 2)
//!     .ticks_per_year(365 * 24);
//!
//! let snap = subgraph::snapshot_from_response(&body, 1_704_067_200, &opts)?;
//! let events = snap.to_events("aave-v3", TargetModel::V3)?;
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! # Units as the subgraph publishes them
//!
//! | Field | Subgraph unit | Converted to |
//! | --- | --- | --- |
//! | `baseLTVasCollateral` | bps | bps, unchanged |
//! | `reserveLiquidationThreshold` | bps | bps, unchanged |
//! | `reserveLiquidationBonus` | bps **over** 10 000 | bps, unchanged |
//! | `variableBorrowRate` | RAY, annualised | RAY fraction per tick |
//! | `price.priceInEth` | ETH, `1e18` | 1e18 USD via `usdPriceEth` |
//!
//! `priceInEth` is denominated in ETH, so a USD price needs the oracle's
//! `usdPriceEth`. Supply it through [`MappingOptions::eth_usd_e18`]; without it
//! prices stay ETH-denominated, which is self-consistent but not USD.

use std::collections::BTreeMap;

use ank_math::mul_div_small;
use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::{apr_ray_to_per_tick, AaveSnapshot, ReserveState};

/// Subgraph IDs published in the
/// [aave/protocol-subgraphs](https://github.com/aave/protocol-subgraphs) README.
///
/// These address deployments on The Graph's decentralised network. The hosted
/// service that served `api.thegraph.com/subgraphs/name/aave/...` was retired in
/// June 2024; those URLs no longer resolve.
pub mod ids {
    /// Aave V3, Ethereum mainnet.
    pub const ETHEREUM_V3: &str = "Cd2gEDVeqnjBn1hSeqFMitw8Q1iiyV9FYUZkLNRcL87g";
    /// Aave V3 GHO market, Ethereum mainnet.
    pub const ETHEREUM_V3_GHO: &str = "BQN5t5Mgti3BNLsZYEiL1MtiBJLa1DQJnaquXR1zTBjn";
    /// Aave V3, Polygon.
    pub const POLYGON_V3: &str = "Co2URyXjnxaw8WqxKyVHdirq9Ahhm5vcTs4dMedAq211";
    /// Aave V3, Arbitrum.
    pub const ARBITRUM_V3: &str = "DLuE98kEb5pQNXAcKFQGQgfSQ57Xdou4jnVbAEqMfy3B";
    /// Aave V3, Optimism.
    pub const OPTIMISM_V3: &str = "DSfLz8oQBUeU5atALgUFQKMTSYV9mZAVYp4noLSXAfvb";
    /// Aave V3, Avalanche.
    pub const AVALANCHE_V3: &str = "2h9woxy8RTjHu1HJsCEnmzpPHFArU33avmUh4f71JpVn";
    /// Aave V3, Base.
    pub const BASE_V3: &str = "GQFbb95cE6d8mV989mL5figjaGaKCQB3xqYrr1bRyXqF";
    /// Aave V3, Gnosis.
    pub const GNOSIS_V3: &str = "HtcDaL8L8iZ2KQNNS44EBVmLruzxuNAz1RkBYdui1QUT";
    /// Aave V3, BNB Chain.
    pub const BNB_V3: &str = "7Jk85XgkV1MQ7u56hD8rr65rfASbayJXopugWkUoBMnZ";
}

/// Query URL for a subgraph on The Graph's decentralised network.
///
/// The gateway requires an API key; queries are metered against it.
#[must_use]
pub fn gateway_url(api_key: &str, subgraph_id: &str) -> String {
    format!("https://gateway.thegraph.com/api/{api_key}/subgraphs/id/{subgraph_id}")
}

/// GraphQL query returning everything [`snapshot_from_response`] needs.
///
/// Kept as a plain string so it can be pasted into a GraphQL explorer verbatim.
pub const RESERVES_QUERY: &str = r#"{
  reserves(where: { isActive: true, isFrozen: false }, first: 200) {
    id
    symbol
    decimals
    baseLTVasCollateral
    reserveLiquidationThreshold
    reserveLiquidationBonus
    variableBorrowRate
    liquidityRate
    borrowingEnabled
    usageAsCollateralEnabled
    price { priceInEth }
  }
}"#;

/// A `Reserve` as returned by the subgraph.
///
/// Numeric fields arrive as decimal strings because they are `BigInt`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubgraphReserve {
    /// Reserve address.
    pub id: String,
    /// Asset symbol, e.g. `WETH`.
    pub symbol: String,
    /// Underlying token decimals.
    pub decimals: u32,
    /// Loan-to-value in bps.
    #[serde(rename = "baseLTVasCollateral")]
    pub base_ltv_as_collateral: String,
    /// Liquidation threshold in bps.
    pub reserve_liquidation_threshold: String,
    /// Liquidation bonus in bps over 10 000.
    pub reserve_liquidation_bonus: String,
    /// Annualised variable borrow rate in RAY.
    pub variable_borrow_rate: String,
    /// Whether borrowing is currently enabled.
    #[serde(default)]
    pub borrowing_enabled: bool,
    /// Whether the asset may be used as collateral.
    #[serde(default)]
    pub usage_as_collateral_enabled: bool,
    /// Oracle price wrapper.
    pub price: SubgraphPrice,
}

/// The `price` sub-selection.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubgraphPrice {
    /// Price denominated in ETH, scaled 1e18.
    pub price_in_eth: String,
}

#[derive(Debug, Deserialize)]
struct ReservesData {
    reserves: Vec<SubgraphReserve>,
}

#[derive(Debug, Deserialize)]
struct GraphQlResponse {
    #[serde(default)]
    data: Option<ReservesData>,
    #[serde(default)]
    errors: Option<Vec<GraphQlError>>,
}

#[derive(Debug, Deserialize)]
struct GraphQlError {
    message: String,
}

/// How subgraph reserves map onto engine tokens.
///
/// The engine addresses assets by numeric `TokenId`, so the caller decides
/// which symbols to admit and what ids they take. Symbols not listed are
/// skipped rather than guessed at — silently inventing ids would produce a
/// market that looks real and is not.
#[derive(Debug, Clone)]
pub struct MappingOptions {
    tokens: BTreeMap<String, u32>,
    ticks_per_year: u64,
    eth_usd_e18: Option<u128>,
    credit_line_e18: u128,
    collateral_risk_bps: BTreeMap<String, u32>,
    spoke: Option<String>,
}

impl Default for MappingOptions {
    fn default() -> Self {
        Self {
            tokens: BTreeMap::new(),
            ticks_per_year: 365 * 24,
            eth_usd_e18: None,
            credit_line_e18: 0,
            collateral_risk_bps: BTreeMap::new(),
            spoke: None,
        }
    }
}

impl MappingOptions {
    /// Admit `symbol` and bind it to engine token `id`.
    #[must_use]
    pub fn token(mut self, symbol: &str, id: u32) -> Self {
        self.tokens.insert(symbol.to_ascii_uppercase(), id);
        self
    }

    /// Ticks per simulated year, used to convert the annualised rate.
    #[must_use]
    pub fn ticks_per_year(mut self, n: u64) -> Self {
        self.ticks_per_year = n;
        self
    }

    /// ETH price in USD, 1e18. Converts `priceInEth` into USD terms.
    #[must_use]
    pub fn eth_usd_e18(mut self, p: u128) -> Self {
        self.eth_usd_e18 = Some(p);
        self
    }

    /// Credit line applied to every reserve when targeting V4.
    #[must_use]
    pub fn credit_line_e18(mut self, v: u128) -> Self {
        self.credit_line_e18 = v;
        self
    }

    /// V4 collateral risk for `symbol`. The subgraph has no equivalent field,
    /// so this is a modelling input rather than observed data.
    #[must_use]
    pub fn risk_bps(mut self, symbol: &str, bps: u32) -> Self {
        self.collateral_risk_bps
            .insert(symbol.to_ascii_uppercase(), bps);
        self
    }

    /// Spoke name to emit when targeting V4.
    #[must_use]
    pub fn spoke(mut self, name: &str) -> Self {
        self.spoke = Some(name.to_string());
        self
    }
}

fn parse_u128(s: &str, field: &str, symbol: &str) -> Result<u128> {
    s.parse::<u128>()
        .with_context(|| format!("reserve {symbol}: field {field} is not an integer: {s:?}"))
}

/// Convert one subgraph reserve into a [`ReserveState`].
pub fn map_reserve(r: &SubgraphReserve, opts: &MappingOptions) -> Result<Option<ReserveState>> {
    let key = r.symbol.to_ascii_uppercase();
    let Some(&token) = opts.tokens.get(&key) else {
        return Ok(None);
    };

    let ltv = parse_u128(&r.base_ltv_as_collateral, "baseLTVasCollateral", &r.symbol)?;
    let thr = parse_u128(
        &r.reserve_liquidation_threshold,
        "reserveLiquidationThreshold",
        &r.symbol,
    )?;
    let bonus = parse_u128(
        &r.reserve_liquidation_bonus,
        "reserveLiquidationBonus",
        &r.symbol,
    )?;
    let rate_ray = parse_u128(&r.variable_borrow_rate, "variableBorrowRate", &r.symbol)?;
    let price_eth = parse_u128(&r.price.price_in_eth, "price.priceInEth", &r.symbol)?;

    if price_eth == 0 {
        bail!("reserve {} reports a zero oracle price", r.symbol);
    }

    // priceInEth is 1e18-scaled ETH, so USD = price * eth_usd / 1e18. Computing
    // that product in u128 first overflows for ordinary values (1e18 * 3e21),
    // so it goes through the exact mul-div helper.
    let price_e18 = match opts.eth_usd_e18 {
        Some(eth_usd) => mul_div_small(price_eth, eth_usd, 1_000_000_000_000_000_000u128),
        None => price_eth,
    };

    Ok(Some(ReserveState {
        token,
        symbol: r.symbol.clone(),
        price_e18,
        ltv_bps: ltv.min(u16::MAX as u128) as u16,
        liq_threshold_bps: thr.min(u16::MAX as u128) as u16,
        liq_bonus_bps: bonus.min(u16::MAX as u128) as u16,
        variable_rate_ray_per_tick: apr_ray_to_per_tick(rate_ray, opts.ticks_per_year),
        collateral_risk_bps: opts.collateral_risk_bps.get(&key).copied().unwrap_or(0),
        credit_line_e18: opts.credit_line_e18,
    }))
}

/// Build a snapshot from a raw GraphQL response body.
///
/// Accepts either the full `{"data": {...}}` envelope or a bare
/// `{"reserves": [...]}` payload, so a response saved from a GraphQL explorer
/// works without reshaping.
pub fn snapshot_from_response(body: &str, ts: u64, opts: &MappingOptions) -> Result<AaveSnapshot> {
    let reserves = if let Ok(resp) = serde_json::from_str::<GraphQlResponse>(body) {
        if let Some(errors) = resp.errors.filter(|e| !e.is_empty()) {
            let joined: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
            bail!("subgraph returned errors: {}", joined.join("; "));
        }
        match resp.data {
            Some(d) => d.reserves,
            None => {
                serde_json::from_str::<ReservesData>(body)
                    .context("response has neither `data.reserves` nor `reserves`")?
                    .reserves
            }
        }
    } else {
        serde_json::from_str::<ReservesData>(body)
            .context("response has neither `data.reserves` nor `reserves`")?
            .reserves
    };

    let mut mapped = Vec::new();
    for r in &reserves {
        if let Some(state) = map_reserve(r, opts)? {
            mapped.push(state);
        }
    }
    if mapped.is_empty() {
        bail!(
            "no reserves matched the token mapping ({} returned by the subgraph)",
            reserves.len()
        );
    }

    Ok(AaveSnapshot {
        ts,
        reserves: mapped,
        spoke: opts.spoke.clone(),
    })
}
