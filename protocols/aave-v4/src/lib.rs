#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Aave V4 simulation: Liquidity Hub, Spokes, risk premiums, target-HF liquidation.
//!
//! V4 replaces V3's per-chain monolithic pool with a **Liquidity Hub** that owns
//! all liquidity for an asset, and **Spokes** that provide the user-facing market
//! (collateral list, LTV, liquidation rules) while drawing from the Hub under a
//! governance-set **credit line**.
//!
//! What this models, and how it differs from [`ank_protocol_aave_v3`]:
//!
//! | Concept | V3 | V4 (here) |
//! | --- | --- | --- |
//! | Liquidity | per-reserve pool | shared Hub, many Spokes |
//! | Borrow cap | per-reserve | per-Spoke **credit line** on Hub assets |
//! | Borrow rate | one rate per reserve | base rate **plus a per-user risk premium** |
//! | Liquidation size | fixed close factor | repay to a **target health factor** |
//! | Liquidation bonus | fixed | **Dutch auction**, widening as HF falls |
//!
//! ## Risk premiums
//!
//! Every asset carries a *collateral risk* `CR` in bps over the range
//! `0..=`[`MAX_COLLATERAL_RISK_BPS`] (0 is the highest quality). A borrower's
//! premium is the value-weighted mean of the risk of the collateral they posted:
//!
//! ```text
//! RP_u = Σ(CR_i · C_i · P_i) / Σ(C_i · P_i)
//! ```
//!
//! Debt then accrues in two streams against the same base rate `R`:
//!
//! ```text
//! base(t)    = base(t-1)    + R · base(t-1)
//! premium(t) = premium(t-1) + R · RP_u · base(t-1)
//! ```
//!
//! Premium debt is interest-only — it is never repayable principal, and repaying
//! does not recompute `RP_u` (only risk-increasing actions do).
//!
//! ## Units
//!
//! Amounts and prices are 1e18-scaled (`WAD`). Rates and indexes are 1e27
//! (`RAY`). Risk, LTV, thresholds and bonuses are basis points. Health factors
//! are reported in bps, matching the V3 model and [`ank_risk`].

use std::collections::BTreeMap;

use ank_accounting::{BalancesDelta, Timestamp, TokenId, UserId};
use ank_math::{mul_div_small, ray_mul, wad_mul, RAY, WAD};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};
use anyhow::{anyhow, bail, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Highest collateral risk an asset may be assigned (1000% in bps).
pub const MAX_COLLATERAL_RISK_BPS: u32 = 100_000;

/// Health factor reported when a user has no debt.
pub const INFINITE_HF_BPS: u64 = u64::MAX;

/// Below this debt value (WAD) a liquidation clears the whole position rather
/// than leaving dust behind.
pub const DUST_LIQUIDATION_THRESHOLD_E18: u128 = 1_000 * WAD;

// ---------------------------------------------------------------- configuration

/// Hub-level parameters for one asset.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HubAssetConfig {
    /// Price in WAD.
    pub price_e18: u128,
    /// Base borrow rate per tick as a **fraction** in RAY — the growth added
    /// each tick, not `1 + growth`. `1e21` is ~1e-6 per tick. Matches
    /// `ank_protocol_aave_v3::ReserveConfig::variable_rate_ray_per_tick`.
    pub base_rate_ray_per_tick: u128,
    /// Collateral risk `CR` in bps, `0..=`[`MAX_COLLATERAL_RISK_BPS`].
    pub collateral_risk_bps: u32,
}

/// Spoke-level parameters for one asset the Spoke lists.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpokeReserveConfig {
    /// Max borrow power granted against this collateral, in bps.
    pub ltv_bps: u16,
    /// Health-factor threshold for this collateral, in bps.
    pub liq_threshold_bps: u16,
    /// Ceiling on what this Spoke may draw of this asset from the Hub (WAD).
    /// This is V4's credit line; `0` means the Spoke cannot borrow the asset.
    pub credit_line_e18: u128,
}

/// Liquidation parameters, owned by the Spoke.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiquidationConfig {
    /// Health factor a liquidation restores the borrower to, in bps (> 10_000).
    pub target_health_factor_bps: u64,
    /// Largest bonus a liquidator can earn, in bps (>= 10_000).
    pub max_liquidation_bonus_bps: u32,
    /// Health factor at or below which the max bonus applies, in bps (< 10_000).
    pub health_factor_for_max_bonus_bps: u64,
    /// Minimum bonus as a fraction of the max, in bps (<= 10_000).
    pub liquidation_bonus_factor_bps: u32,
}

impl Default for LiquidationConfig {
    fn default() -> Self {
        Self {
            target_health_factor_bps: 11_000,       // restore to 1.10
            max_liquidation_bonus_bps: 11_000,      // 10% bonus at worst
            health_factor_for_max_bonus_bps: 9_500, // full bonus at HF <= 0.95
            liquidation_bonus_factor_bps: 5_000,    // floor at half the max
        }
    }
}

// ------------------------------------------------------------------- hub state

#[derive(Clone, Debug)]
struct HubAsset {
    cfg: HubAssetConfig,
    /// Liquidity supplied into the Hub across every Spoke (WAD).
    total_supplied_e18: u128,
    /// Principal drawn out of the Hub across every Spoke (WAD).
    total_drawn_e18: u128,
    /// Monotonic drawn index; never decreases.
    drawn_index_ray: u128,
    /// Per-Spoke drawn principal, checked against each credit line.
    drawn_by_spoke: IndexMap<String, u128>,
}

impl HubAsset {
    fn new(cfg: HubAssetConfig) -> Self {
        Self {
            cfg,
            total_supplied_e18: 0,
            total_drawn_e18: 0,
            drawn_index_ray: RAY,
            drawn_by_spoke: IndexMap::new(),
        }
    }

    /// Liquidity available to draw right now.
    fn available_e18(&self) -> u128 {
        self.total_supplied_e18.saturating_sub(self.total_drawn_e18)
    }
}

// ----------------------------------------------------------------- user state

/// A borrower's position within one Spoke.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UserPosition {
    /// Collateral supplied, by token (WAD).
    pub collateral: BTreeMap<u32, u128>,
    /// Repayable principal, by token (WAD).
    pub base_debt: BTreeMap<u32, u128>,
    /// Accrued premium interest, by token (WAD). Never repayable principal —
    /// it is settled alongside the base debt but does not reduce it.
    pub premium_debt: BTreeMap<u32, u128>,
    /// Risk premium in bps, refreshed on risk-increasing actions only.
    pub risk_premium_bps: u32,
}

impl UserPosition {
    fn total_debt_of(&self, token: u32) -> u128 {
        self.base_debt
            .get(&token)
            .copied()
            .unwrap_or(0)
            .saturating_add(self.premium_debt.get(&token).copied().unwrap_or(0))
    }

    fn has_debt(&self) -> bool {
        self.base_debt.values().any(|v| *v > 0) || self.premium_debt.values().any(|v| *v > 0)
    }
}

#[derive(Clone, Debug)]
struct Spoke {
    reserves: IndexMap<TokenId, SpokeReserveConfig>,
    liquidation: LiquidationConfig,
    users: IndexMap<UserId, UserPosition>,
}

// --------------------------------------------------------------------- protocol

/// An Aave V4 deployment: one Liquidity Hub plus the Spokes attached to it.
pub struct AaveV4 {
    hub: IndexMap<TokenId, HubAsset>,
    spokes: IndexMap<String, Spoke>,
    last_update_ts: Timestamp,
}

impl Default for AaveV4 {
    fn default() -> Self {
        Self::new()
    }
}

impl AaveV4 {
    /// A deployment with no assets and no Spokes.
    pub fn new() -> Self {
        Self {
            hub: IndexMap::new(),
            spokes: IndexMap::new(),
            last_update_ts: 0,
        }
    }

    /// List an asset on the Hub.
    pub fn add_hub_asset(&mut self, token: TokenId, cfg: HubAssetConfig) -> Result<()> {
        if cfg.collateral_risk_bps > MAX_COLLATERAL_RISK_BPS {
            bail!(
                "collateral_risk_bps {} exceeds max {}",
                cfg.collateral_risk_bps,
                MAX_COLLATERAL_RISK_BPS
            );
        }
        self.hub.insert(token, HubAsset::new(cfg));
        Ok(())
    }

    /// Attach a Spoke. Spokes share the Hub's liquidity but keep their own risk
    /// configuration.
    pub fn add_spoke(&mut self, id: impl Into<String>, liquidation: LiquidationConfig) {
        self.spokes.insert(
            id.into(),
            Spoke {
                reserves: IndexMap::new(),
                liquidation,
                users: IndexMap::new(),
            },
        );
    }

    /// List an asset on a Spoke, with its credit line against the Hub.
    pub fn add_spoke_reserve(
        &mut self,
        spoke: &str,
        token: TokenId,
        cfg: SpokeReserveConfig,
    ) -> Result<()> {
        if !self.hub.contains_key(&token) {
            bail!("token {} is not listed on the hub", token.0);
        }
        self.spoke_mut(spoke)?.reserves.insert(token, cfg);
        Ok(())
    }

    fn spoke_mut(&mut self, id: &str) -> Result<&mut Spoke> {
        self.spokes
            .get_mut(id)
            .ok_or_else(|| anyhow!("unknown spoke {id:?}"))
    }

    fn hub_asset(&self, token: TokenId) -> Result<&HubAsset> {
        self.hub
            .get(&token)
            .ok_or_else(|| anyhow!("token {} is not listed on the hub", token.0))
    }

    /// Price of `token` in WAD.
    pub fn price_e18(&self, token: TokenId) -> u128 {
        self.hub.get(&token).map(|a| a.cfg.price_e18).unwrap_or(0)
    }

    /// Set an asset's price.
    pub fn set_price(&mut self, token: TokenId, price_e18: u128) -> Result<()> {
        self.hub
            .get_mut(&token)
            .ok_or_else(|| anyhow!("token {} is not listed on the hub", token.0))?
            .cfg
            .price_e18 = price_e18;
        Ok(())
    }

    /// Liquidity available to draw for `token`.
    pub fn available_liquidity_e18(&self, token: TokenId) -> u128 {
        self.hub.get(&token).map(|a| a.available_e18()).unwrap_or(0)
    }

    // ------------------------------------------------------------ risk premium

    /// Value-weighted collateral risk for a position: `Σ(CR·C·P) / Σ(C·P)`.
    ///
    /// Returns 0 when there is no collateral, matching the highest-quality case.
    fn compute_risk_premium_bps(&self, pos: &UserPosition) -> u32 {
        let mut weighted: u128 = 0;
        let mut total: u128 = 0;
        for (tok, amt) in pos.collateral.iter() {
            if *amt == 0 {
                continue;
            }
            let token = TokenId(*tok);
            let Some(asset) = self.hub.get(&token) else {
                continue;
            };
            let value = wad_mul(*amt, asset.cfg.price_e18);
            weighted = weighted
                .saturating_add(value.saturating_mul(asset.cfg.collateral_risk_bps as u128));
            total = total.saturating_add(value);
        }
        if total == 0 {
            return 0;
        }
        (weighted / total).min(MAX_COLLATERAL_RISK_BPS as u128) as u32
    }

    /// Recompute a user's risk premium. V4 refreshes on risk-*increasing*
    /// actions (borrow, withdraw, collateral changes) but never on repay.
    fn refresh_premium(&mut self, spoke: &str, user: UserId) -> Result<()> {
        let pos = self
            .spokes
            .get(spoke)
            .and_then(|s| s.users.get(&user))
            .cloned()
            .unwrap_or_default();
        let rp = self.compute_risk_premium_bps(&pos);
        if let Some(p) = self
            .spokes
            .get_mut(spoke)
            .and_then(|s| s.users.get_mut(&user))
        {
            p.risk_premium_bps = rp;
        }
        Ok(())
    }

    /// Mean risk premium across a Spoke's borrowers, weighted by base debt value.
    pub fn spoke_risk_premium_bps(&self, spoke: &str) -> u32 {
        let Some(s) = self.spokes.get(spoke) else {
            return 0;
        };
        let mut weighted: u128 = 0;
        let mut total: u128 = 0;
        for pos in s.users.values() {
            let debt_value: u128 = pos
                .base_debt
                .iter()
                .map(|(t, amt)| wad_mul(*amt, self.price_e18(TokenId(*t))))
                .fold(0u128, |a, b| a.saturating_add(b));
            if debt_value == 0 {
                continue;
            }
            weighted =
                weighted.saturating_add(debt_value.saturating_mul(pos.risk_premium_bps as u128));
            total = total.saturating_add(debt_value);
        }
        if total == 0 {
            0
        } else {
            (weighted / total) as u32
        }
    }

    // -------------------------------------------------------------- valuation

    /// Total collateral value (WAD) for a position.
    pub fn collateral_value_e18(&self, spoke: &str, user: UserId) -> u128 {
        self.with_position(spoke, user, |pos| {
            pos.collateral
                .iter()
                .map(|(t, amt)| wad_mul(*amt, self.price_e18(TokenId(*t))))
                .fold(0u128, |a, b| a.saturating_add(b))
        })
    }

    /// Total debt value (WAD), including accrued premium.
    pub fn debt_value_e18(&self, spoke: &str, user: UserId) -> u128 {
        self.with_position(spoke, user, |pos| {
            let tokens: Vec<u32> = pos
                .base_debt
                .keys()
                .chain(pos.premium_debt.keys())
                .copied()
                .collect();
            let mut seen = std::collections::BTreeSet::new();
            tokens
                .into_iter()
                .filter(|t| seen.insert(*t))
                .map(|t| wad_mul(pos.total_debt_of(t), self.price_e18(TokenId(t))))
                .fold(0u128, |a, b| a.saturating_add(b))
        })
    }

    fn with_position<T: Default>(
        &self,
        spoke: &str,
        user: UserId,
        f: impl FnOnce(&UserPosition) -> T,
    ) -> T {
        self.spokes
            .get(spoke)
            .and_then(|s| s.users.get(&user))
            .map(f)
            .unwrap_or_default()
    }

    /// Risk-adjusted collateral: `Σ(C·P·liq_threshold)`.
    fn weighted_threshold_value_e18(&self, spoke: &str, user: UserId) -> u128 {
        let Some(s) = self.spokes.get(spoke) else {
            return 0;
        };
        let Some(pos) = s.users.get(&user) else {
            return 0;
        };
        pos.collateral
            .iter()
            .map(|(t, amt)| {
                let token = TokenId(*t);
                let thr = s
                    .reserves
                    .get(&token)
                    .map(|r| r.liq_threshold_bps as u128)
                    .unwrap_or(0);
                mul_div_small(wad_mul(*amt, self.price_e18(token)), thr, 10_000)
            })
            .fold(0u128, |a, b| a.saturating_add(b))
    }

    /// Borrowing power: `Σ(C·P·ltv)`.
    fn borrow_power_e18(&self, spoke: &str, user: UserId) -> u128 {
        let Some(s) = self.spokes.get(spoke) else {
            return 0;
        };
        let Some(pos) = s.users.get(&user) else {
            return 0;
        };
        pos.collateral
            .iter()
            .map(|(t, amt)| {
                let token = TokenId(*t);
                let ltv = s
                    .reserves
                    .get(&token)
                    .map(|r| r.ltv_bps as u128)
                    .unwrap_or(0);
                mul_div_small(wad_mul(*amt, self.price_e18(token)), ltv, 10_000)
            })
            .fold(0u128, |a, b| a.saturating_add(b))
    }

    /// Health factor in bps. [`INFINITE_HF_BPS`] when the user has no debt.
    pub fn health_factor_bps(&self, spoke: &str, user: UserId) -> u64 {
        let debt = self.debt_value_e18(spoke, user);
        if debt == 0 {
            return INFINITE_HF_BPS;
        }
        let adjusted = self.weighted_threshold_value_e18(spoke, user);
        mul_div_small(adjusted, 10_000, debt).min(u64::MAX as u128) as u64
    }

    // ------------------------------------------------------------------ actions

    /// Supply `amount` of `token` into the Hub through `spoke`, as collateral.
    pub fn supply(
        &mut self,
        spoke: &str,
        user: UserId,
        token: TokenId,
        amount: u128,
    ) -> Result<BalancesDelta> {
        if amount == 0 {
            bail!("supply amount must be > 0");
        }
        if !self
            .spokes
            .get(spoke)
            .ok_or_else(|| anyhow!("unknown spoke {spoke:?}"))?
            .reserves
            .contains_key(&token)
        {
            bail!("spoke {spoke:?} does not list token {}", token.0);
        }

        self.hub
            .get_mut(&token)
            .ok_or_else(|| anyhow!("token {} is not listed on the hub", token.0))?
            .total_supplied_e18 += amount;

        let pos = self.spoke_mut(spoke)?.users.entry(user).or_default();
        *pos.collateral.entry(token.0).or_insert(0) += amount;

        // Supplying changes the collateral mix, so the premium is restated.
        self.refresh_premium(spoke, user)?;

        let mut delta = BalancesDelta::default();
        delta.0.insert(token, -(amount as i128));
        Ok(delta)
    }

    /// Withdraw collateral, refusing anything that would leave HF below 1.
    pub fn withdraw(
        &mut self,
        spoke: &str,
        user: UserId,
        token: TokenId,
        amount: u128,
    ) -> Result<BalancesDelta> {
        let held = self.with_position(spoke, user, |p| {
            p.collateral.get(&token.0).copied().unwrap_or(0)
        });
        if amount == 0 || amount > held {
            bail!("cannot withdraw {amount}: holding {held}");
        }

        // Apply, then check; revert if the position would be unsafe.
        if let Some(p) = self
            .spokes
            .get_mut(spoke)
            .and_then(|s| s.users.get_mut(&user))
        {
            *p.collateral.entry(token.0).or_insert(0) -= amount;
        }
        self.refresh_premium(spoke, user)?;

        if self.health_factor_bps(spoke, user) < 10_000 {
            if let Some(p) = self
                .spokes
                .get_mut(spoke)
                .and_then(|s| s.users.get_mut(&user))
            {
                *p.collateral.entry(token.0).or_insert(0) += amount;
            }
            self.refresh_premium(spoke, user)?;
            bail!("withdrawal would put health factor below 1");
        }

        self.hub
            .get_mut(&token)
            .ok_or_else(|| anyhow!("token {} is not listed on the hub", token.0))?
            .total_supplied_e18 -= amount;

        let mut delta = BalancesDelta::default();
        delta.0.insert(token, amount as i128);
        Ok(delta)
    }

    /// Draw `amount` of `token` from the Hub through `spoke`.
    ///
    /// Fails if the Spoke's credit line is exhausted, if the Hub lacks free
    /// liquidity, or if the borrow exceeds the user's LTV-derived power.
    pub fn borrow(
        &mut self,
        spoke: &str,
        user: UserId,
        token: TokenId,
        amount: u128,
    ) -> Result<BalancesDelta> {
        if amount == 0 {
            bail!("borrow amount must be > 0");
        }
        let credit_line = self
            .spokes
            .get(spoke)
            .ok_or_else(|| anyhow!("unknown spoke {spoke:?}"))?
            .reserves
            .get(&token)
            .ok_or_else(|| anyhow!("spoke {spoke:?} does not list token {}", token.0))?
            .credit_line_e18;

        let asset = self.hub_asset(token)?;
        let already = asset.drawn_by_spoke.get(spoke).copied().unwrap_or(0);
        if already + amount > credit_line {
            bail!(
                "credit line exceeded for spoke {spoke:?}: drawn {already} + {amount} > {credit_line}"
            );
        }
        if amount > asset.available_e18() {
            bail!(
                "hub has {} available, cannot lend {amount}",
                asset.available_e18()
            );
        }

        let power = self.borrow_power_e18(spoke, user);
        let debt_after = self
            .debt_value_e18(spoke, user)
            .saturating_add(wad_mul(amount, self.price_e18(token)));
        if debt_after > power {
            bail!("borrow exceeds LTV: debt {debt_after} > power {power}");
        }

        {
            let asset = self.hub.get_mut(&token).expect("checked above");
            asset.total_drawn_e18 += amount;
            *asset.drawn_by_spoke.entry(spoke.to_string()).or_insert(0) += amount;
        }
        if let Some(p) = self
            .spokes
            .get_mut(spoke)
            .and_then(|s| s.users.get_mut(&user))
        {
            *p.base_debt.entry(token.0).or_insert(0) += amount;
        } else {
            bail!("user {user} has no position in spoke {spoke:?}");
        }

        // Borrowing raises risk, so the premium is restated.
        self.refresh_premium(spoke, user)?;

        let mut delta = BalancesDelta::default();
        delta.0.insert(token, amount as i128);
        Ok(delta)
    }

    /// Repay debt, premium first (it is interest, so it settles ahead of principal).
    ///
    /// Does **not** refresh the risk premium: V4 only recomputes on actions that
    /// increase risk.
    pub fn repay(
        &mut self,
        spoke: &str,
        user: UserId,
        token: TokenId,
        amount: u128,
    ) -> Result<BalancesDelta> {
        if amount == 0 {
            bail!("repay amount must be > 0");
        }
        let (base, premium) = self.with_position(spoke, user, |p| {
            (
                p.base_debt.get(&token.0).copied().unwrap_or(0),
                p.premium_debt.get(&token.0).copied().unwrap_or(0),
            )
        });
        let owed = base.saturating_add(premium);
        if owed == 0 {
            bail!("nothing to repay for token {}", token.0);
        }
        let paid = amount.min(owed);

        let premium_paid = paid.min(premium);
        let base_paid = paid - premium_paid;

        if let Some(p) = self
            .spokes
            .get_mut(spoke)
            .and_then(|s| s.users.get_mut(&user))
        {
            *p.premium_debt.entry(token.0).or_insert(0) -= premium_paid;
            *p.base_debt.entry(token.0).or_insert(0) -= base_paid;
        }
        // Only principal returns liquidity to the Hub; premium is protocol revenue.
        if base_paid > 0 {
            let asset = self.hub.get_mut(&token).expect("token listed");
            asset.total_drawn_e18 = asset.total_drawn_e18.saturating_sub(base_paid);
            let e = asset.drawn_by_spoke.entry(spoke.to_string()).or_insert(0);
            *e = e.saturating_sub(base_paid);
        }

        let mut delta = BalancesDelta::default();
        delta.0.insert(token, -(paid as i128));
        Ok(delta)
    }

    // -------------------------------------------------------------- liquidation

    /// Liquidation bonus in bps for a health factor, as a Dutch auction.
    ///
    /// The bonus starts at a floor and widens linearly as HF falls, reaching the
    /// maximum at `health_factor_for_max_bonus_bps`.
    pub fn liquidation_bonus_bps(&self, spoke: &str, hf_bps: u64) -> u32 {
        let Some(s) = self.spokes.get(spoke) else {
            return 10_000;
        };
        let c = &s.liquidation;
        let max_lb = c.max_liquidation_bonus_bps;
        // min = (max - 1) * factor + 1, in bps space
        let min_lb = 10_000
            + ((max_lb.saturating_sub(10_000) as u64 * c.liquidation_bonus_factor_bps as u64)
                / 10_000) as u32;

        if hf_bps <= c.health_factor_for_max_bonus_bps {
            return max_lb;
        }
        if hf_bps >= 10_000 {
            return min_lb;
        }
        // Interpolate between the max-bonus HF and 1.0.
        let span = 10_000u64.saturating_sub(c.health_factor_for_max_bonus_bps);
        if span == 0 {
            return max_lb;
        }
        let pos = 10_000u64.saturating_sub(hf_bps);
        min_lb + (((max_lb - min_lb) as u64 * pos) / span) as u32
    }

    /// Liquidate `user`, repaying `debt_token` and seizing `collateral_token`.
    ///
    /// Repays however much is needed to restore the borrower to the Spoke's
    /// target health factor, capped by the position and by `max_repay`. If the
    /// leftover debt would fall under [`DUST_LIQUIDATION_THRESHOLD_E18`], the
    /// whole position is cleared instead.
    ///
    /// # Bad debt
    ///
    /// The bonus means a liquidation removes more collateral value than the debt
    /// it clears. While collateral still covers the debt that raises the health
    /// factor; once the position is underwater it *lowers* it, and repeated
    /// liquidation drains the collateral to zero while debt remains. That is
    /// real protocol behaviour, not a modelling artefact — it is the deficit
    /// that V4 governance covers via `eliminateDeficit`. Size Spoke credit lines
    /// against it.
    pub fn liquidate(
        &mut self,
        spoke: &str,
        liquidator: UserId,
        user: UserId,
        debt_token: TokenId,
        collateral_token: TokenId,
        max_repay: u128,
    ) -> Result<(BalancesDelta, u128, u128)> {
        let hf = self.health_factor_bps(spoke, user);
        let target = self
            .spokes
            .get(spoke)
            .ok_or_else(|| anyhow!("unknown spoke {spoke:?}"))?
            .liquidation
            .target_health_factor_bps;
        if hf >= 10_000 {
            bail!("position is healthy (hf {hf} bps)");
        }

        let debt_owed = self.with_position(spoke, user, |p| p.total_debt_of(debt_token.0));
        if debt_owed == 0 {
            bail!("user has no {} debt", debt_token.0);
        }

        // Repay enough that weighted-threshold / debt >= target.
        let adjusted = self.weighted_threshold_value_e18(spoke, user);
        let debt_value = self.debt_value_e18(spoke, user);
        let target_debt_value = if target == 0 {
            0
        } else {
            mul_div_small(adjusted, 10_000, target as u128)
        };
        let repay_value = debt_value.saturating_sub(target_debt_value);

        let price = self.price_e18(debt_token);
        let mut repay_amount = if price == 0 {
            0
        } else {
            mul_div_small(repay_value, WAD, price)
        };
        repay_amount = repay_amount.min(debt_owed).min(max_repay);

        // Avoid leaving a dust position behind.
        let leftover_value = wad_mul(debt_owed.saturating_sub(repay_amount), price);
        if leftover_value > 0 && leftover_value < DUST_LIQUIDATION_THRESHOLD_E18 {
            repay_amount = debt_owed.min(max_repay);
        }
        if repay_amount == 0 {
            bail!("nothing to liquidate");
        }

        let bonus_bps = self.liquidation_bonus_bps(spoke, hf);
        let seize_value = mul_div_small(wad_mul(repay_amount, price), bonus_bps as u128, 10_000);
        let coll_price = self.price_e18(collateral_token);
        if coll_price == 0 {
            bail!("collateral token {} has no price", collateral_token.0);
        }
        let mut seize_amount = mul_div_small(seize_value, WAD, coll_price);

        let held = self.with_position(spoke, user, |p| {
            p.collateral.get(&collateral_token.0).copied().unwrap_or(0)
        });
        seize_amount = seize_amount.min(held);

        // Settle: premium interest clears before principal.
        let (base, premium) = self.with_position(spoke, user, |p| {
            (
                p.base_debt.get(&debt_token.0).copied().unwrap_or(0),
                p.premium_debt.get(&debt_token.0).copied().unwrap_or(0),
            )
        });
        let premium_paid = repay_amount.min(premium);
        let base_paid = (repay_amount - premium_paid).min(base);

        if let Some(p) = self
            .spokes
            .get_mut(spoke)
            .and_then(|s| s.users.get_mut(&user))
        {
            *p.premium_debt.entry(debt_token.0).or_insert(0) -= premium_paid;
            *p.base_debt.entry(debt_token.0).or_insert(0) -= base_paid;
            *p.collateral.entry(collateral_token.0).or_insert(0) -= seize_amount;
        }
        if base_paid > 0 {
            let asset = self.hub.get_mut(&debt_token).expect("token listed");
            asset.total_drawn_e18 = asset.total_drawn_e18.saturating_sub(base_paid);
            let e = asset.drawn_by_spoke.entry(spoke.to_string()).or_insert(0);
            *e = e.saturating_sub(base_paid);
        }
        if seize_amount > 0 {
            let asset = self.hub.get_mut(&collateral_token).expect("token listed");
            asset.total_supplied_e18 = asset.total_supplied_e18.saturating_sub(seize_amount);
        }

        let mut delta = BalancesDelta::default();
        delta.0.insert(debt_token, -(repay_amount as i128));
        delta.0.insert(collateral_token, seize_amount as i128);
        let _ = liquidator;
        Ok((delta, repay_amount, seize_amount))
    }

    // ------------------------------------------------------------------ accrual

    /// Accrue one tick of interest: base debt at the Hub rate, premium debt at
    /// `rate · RP_u` against the base.
    fn accrue(&mut self, _ts: Timestamp) {
        let rates: Vec<(TokenId, u128)> = self
            .hub
            .iter()
            .map(|(t, a)| (*t, a.cfg.base_rate_ray_per_tick))
            .collect();

        for (token, rate_ray) in rates {
            if rate_ray == 0 {
                continue;
            }
            // Per-tick fractional growth in RAY, matching the V3 convention
            // (`one_plus_b = RAY + rate`). Not `1 + growth`.
            let growth = rate_ray;

            for spoke in self.spokes.values_mut() {
                for pos in spoke.users.values_mut() {
                    let base = pos.base_debt.get(&token.0).copied().unwrap_or(0);
                    if base == 0 {
                        continue;
                    }
                    // base += R · base
                    let base_interest = ray_mul(base, growth);
                    // premium += R · RP · base. Multiplying before dividing here
                    // overflows u128 at high rates over long horizons.
                    let premium_interest =
                        mul_div_small(base_interest, pos.risk_premium_bps as u128, 10_000);

                    *pos.base_debt.entry(token.0).or_insert(0) = base.saturating_add(base_interest);
                    if premium_interest > 0 {
                        *pos.premium_debt.entry(token.0).or_insert(0) = pos
                            .premium_debt
                            .get(&token.0)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(premium_interest);
                    }
                }
            }

            if let Some(asset) = self.hub.get_mut(&token) {
                asset.drawn_index_ray = ray_mul(asset.drawn_index_ray, rate_ray);
                let extra = ray_mul(asset.total_drawn_e18, growth);
                asset.total_drawn_e18 = asset.total_drawn_e18.saturating_add(extra);
                // Interest owed accrues to suppliers.
                asset.total_supplied_e18 = asset.total_supplied_e18.saturating_add(extra);
            }
        }
    }
}

// ---------------------------------------------------------------- action wire

/// JSON actions accepted by [`AaveV4`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum V4Msg {
    /// List an asset on the Hub.
    AddHubAsset {
        /// Token id.
        token: u32,
        /// Price in WAD, decimal string.
        price_e18: String,
        /// Base borrow rate per tick in RAY, decimal string.
        base_rate_ray_per_tick: String,
        /// Collateral risk in bps.
        collateral_risk_bps: u32,
    },
    /// Attach a Spoke.
    AddSpoke {
        /// Spoke id.
        spoke: String,
        /// Health factor a liquidation restores to, bps.
        #[serde(default = "default_target_hf")]
        target_health_factor_bps: u64,
        /// Max liquidation bonus, bps.
        #[serde(default = "default_max_bonus")]
        max_liquidation_bonus_bps: u32,
        /// HF at or below which the max bonus applies, bps.
        #[serde(default = "default_hf_for_max_bonus")]
        health_factor_for_max_bonus_bps: u64,
        /// Minimum bonus as a fraction of max, bps.
        #[serde(default = "default_bonus_factor")]
        liquidation_bonus_factor_bps: u32,
    },
    /// List an asset on a Spoke with its credit line.
    AddSpokeReserve {
        /// Spoke id.
        spoke: String,
        /// Token id.
        token: u32,
        /// Loan-to-value, bps.
        ltv_bps: u16,
        /// Liquidation threshold, bps.
        liq_threshold_bps: u16,
        /// Credit line in WAD, decimal string.
        credit_line_e18: String,
    },
    /// Supply collateral.
    Supply {
        /// Spoke id.
        spoke: String,
        /// Token id.
        token: u32,
        /// Amount in WAD, decimal string.
        amount: String,
    },
    /// Withdraw collateral.
    Withdraw {
        /// Spoke id.
        spoke: String,
        /// Token id.
        token: u32,
        /// Amount in WAD, decimal string.
        amount: String,
    },
    /// Draw from the Hub.
    Borrow {
        /// Spoke id.
        spoke: String,
        /// Token id.
        token: u32,
        /// Amount in WAD, decimal string.
        amount: String,
    },
    /// Repay debt (premium first).
    Repay {
        /// Spoke id.
        spoke: String,
        /// Token id.
        token: u32,
        /// Amount in WAD, decimal string.
        amount: String,
    },
    /// Liquidate an unhealthy position.
    Liquidate {
        /// Spoke id.
        spoke: String,
        /// Borrower.
        user: u64,
        /// Debt token to repay.
        debt_token: u32,
        /// Collateral to seize.
        collateral_token: u32,
        /// Cap on repayment, WAD decimal string.
        max_repay: String,
    },
    /// Update an asset price.
    SetPrice {
        /// Token id.
        token: u32,
        /// New price in WAD, decimal string.
        price_e18: String,
    },
    /// Update an asset's collateral risk.
    SetCollateralRisk {
        /// Token id.
        token: u32,
        /// New risk in bps.
        collateral_risk_bps: u32,
    },
}

fn default_target_hf() -> u64 {
    11_000
}
fn default_max_bonus() -> u32 {
    11_000
}
fn default_hf_for_max_bonus() -> u64 {
    9_500
}
fn default_bonus_factor() -> u32 {
    5_000
}

fn parse_e18(s: &str) -> Result<u128> {
    s.replace('_', "")
        .parse::<u128>()
        .map_err(|e| anyhow!("invalid amount {s:?}: {e}"))
}

impl Protocol for AaveV4 {
    fn id(&self) -> &'static str {
        "aave-v4"
    }

    fn execute(&mut self, _ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome> {
        let v = match action {
            Action::Custom(v) => v,
            Action::Noop => return Ok(ExecOutcome::default()),
        };
        let msg: V4Msg = serde_json::from_value(v)?;

        let (delta, gas, note) = match msg {
            V4Msg::AddHubAsset {
                token,
                price_e18,
                base_rate_ray_per_tick,
                collateral_risk_bps,
            } => {
                self.add_hub_asset(
                    TokenId(token),
                    HubAssetConfig {
                        price_e18: parse_e18(&price_e18)?,
                        base_rate_ray_per_tick: parse_e18(&base_rate_ray_per_tick)?,
                        collateral_risk_bps,
                    },
                )?;
                (BalancesDelta::default(), 0, format!("listed token {token}"))
            }
            V4Msg::AddSpoke {
                spoke,
                target_health_factor_bps,
                max_liquidation_bonus_bps,
                health_factor_for_max_bonus_bps,
                liquidation_bonus_factor_bps,
            } => {
                self.add_spoke(
                    spoke.clone(),
                    LiquidationConfig {
                        target_health_factor_bps,
                        max_liquidation_bonus_bps,
                        health_factor_for_max_bonus_bps,
                        liquidation_bonus_factor_bps,
                    },
                );
                (BalancesDelta::default(), 0, format!("added spoke {spoke}"))
            }
            V4Msg::AddSpokeReserve {
                spoke,
                token,
                ltv_bps,
                liq_threshold_bps,
                credit_line_e18,
            } => {
                self.add_spoke_reserve(
                    &spoke,
                    TokenId(token),
                    SpokeReserveConfig {
                        ltv_bps,
                        liq_threshold_bps,
                        credit_line_e18: parse_e18(&credit_line_e18)?,
                    },
                )?;
                (
                    BalancesDelta::default(),
                    0,
                    format!("listed token {token} on {spoke}"),
                )
            }
            V4Msg::Supply {
                spoke,
                token,
                amount,
            } => {
                let d = self.supply(&spoke, user, TokenId(token), parse_e18(&amount)?)?;
                (d, 90_000, "supply".to_string())
            }
            V4Msg::Withdraw {
                spoke,
                token,
                amount,
            } => {
                let d = self.withdraw(&spoke, user, TokenId(token), parse_e18(&amount)?)?;
                (d, 110_000, "withdraw".to_string())
            }
            V4Msg::Borrow {
                spoke,
                token,
                amount,
            } => {
                let d = self.borrow(&spoke, user, TokenId(token), parse_e18(&amount)?)?;
                (d, 140_000, "borrow".to_string())
            }
            V4Msg::Repay {
                spoke,
                token,
                amount,
            } => {
                let d = self.repay(&spoke, user, TokenId(token), parse_e18(&amount)?)?;
                (d, 100_000, "repay".to_string())
            }
            V4Msg::Liquidate {
                spoke,
                user: target,
                debt_token,
                collateral_token,
                max_repay,
            } => {
                let (d, repaid, seized) = self.liquidate(
                    &spoke,
                    user,
                    target,
                    TokenId(debt_token),
                    TokenId(collateral_token),
                    parse_e18(&max_repay)?,
                )?;
                (
                    d,
                    200_000,
                    format!("liquidated {target}: repaid {repaid}, seized {seized}"),
                )
            }
            V4Msg::SetPrice { token, price_e18 } => {
                self.set_price(TokenId(token), parse_e18(&price_e18)?)?;
                (BalancesDelta::default(), 0, "set_price".to_string())
            }
            V4Msg::SetCollateralRisk {
                token,
                collateral_risk_bps,
            } => {
                if collateral_risk_bps > MAX_COLLATERAL_RISK_BPS {
                    bail!("collateral_risk_bps exceeds max");
                }
                self.hub
                    .get_mut(&TokenId(token))
                    .ok_or_else(|| anyhow!("token {token} is not listed on the hub"))?
                    .cfg
                    .collateral_risk_bps = collateral_risk_bps;
                (
                    BalancesDelta::default(),
                    0,
                    "set_collateral_risk".to_string(),
                )
            }
        };

        Ok(ExecOutcome {
            delta,
            gas_used: (gas as u64).into(),
            events: vec![Event::Info(note)],
        })
    }

    fn on_tick(&mut self, ts: Timestamp) -> Result<()> {
        self.accrue(ts);
        self.last_update_ts = ts;
        Ok(())
    }

    fn view_user(&self, user: UserId) -> serde_json::Value {
        // e18 amounts routinely exceed u64, which JSON numbers cannot hold, so
        // every amount crosses the boundary as a decimal string.
        fn amounts(m: &BTreeMap<u32, u128>) -> serde_json::Map<String, serde_json::Value> {
            m.iter()
                .map(|(k, v)| (k.to_string(), json!(v.to_string())))
                .collect()
        }

        let spokes: serde_json::Map<String, serde_json::Value> = self
            .spokes
            .keys()
            .map(|id| {
                let pos = self.with_position(id, user, |p| p.clone());
                (
                    id.clone(),
                    json!({
                        "collateral": amounts(&pos.collateral),
                        "base_debt": amounts(&pos.base_debt),
                        "premium_debt": amounts(&pos.premium_debt),
                        "risk_premium_bps": pos.risk_premium_bps,
                        "collateral_value_e18": self.collateral_value_e18(id, user).to_string(),
                        "debt_value_e18": self.debt_value_e18(id, user).to_string(),
                        "hf_bps": self.health_factor_bps(id, user),
                        "has_debt": pos.has_debt(),
                    }),
                )
            })
            .collect();
        json!({ "spokes": spokes })
    }

    fn view_market(&self) -> serde_json::Value {
        let hub: serde_json::Map<String, serde_json::Value> = self
            .hub
            .iter()
            .map(|(t, a)| {
                (
                    t.0.to_string(),
                    json!({
                        "price_e18": a.cfg.price_e18.to_string(),
                        "base_rate_ray_per_tick": a.cfg.base_rate_ray_per_tick.to_string(),
                        "collateral_risk_bps": a.cfg.collateral_risk_bps,
                        "total_supplied_e18": a.total_supplied_e18.to_string(),
                        "total_drawn_e18": a.total_drawn_e18.to_string(),
                        "available_e18": a.available_e18().to_string(),
                        "drawn_index_ray": a.drawn_index_ray.to_string(),
                        "utilization_bps": if a.total_supplied_e18 == 0 { 0 } else {
                            mul_div_small(a.total_drawn_e18, 10_000, a.total_supplied_e18) as u64
                        },
                    }),
                )
            })
            .collect();

        let spokes: serde_json::Map<String, serde_json::Value> = self
            .spokes
            .iter()
            .map(|(id, s)| {
                let reserves: serde_json::Map<String, serde_json::Value> = s
                    .reserves
                    .iter()
                    .map(|(t, r)| {
                        let drawn = self
                            .hub
                            .get(t)
                            .and_then(|a| a.drawn_by_spoke.get(id).copied())
                            .unwrap_or(0);
                        (
                            t.0.to_string(),
                            json!({
                                "ltv_bps": r.ltv_bps,
                                "liq_threshold_bps": r.liq_threshold_bps,
                                "credit_line_e18": r.credit_line_e18.to_string(),
                                "drawn_e18": drawn.to_string(),
                                "credit_remaining_e18":
                                    r.credit_line_e18.saturating_sub(drawn).to_string(),
                            }),
                        )
                    })
                    .collect();
                (
                    id.clone(),
                    json!({
                        "reserves": reserves,
                        "users": s.users.len(),
                        "avg_risk_premium_bps": self.spoke_risk_premium_bps(id),
                        "target_health_factor_bps": s.liquidation.target_health_factor_bps,
                    }),
                )
            })
            .collect();

        json!({ "hub": hub, "spokes": spokes })
    }

    fn apply_historical(
        &mut self,
        ts: Timestamp,
        _hint: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        let ops = match payload {
            serde_json::Value::Array(v) => v,
            other => vec![other],
        };
        for op in ops {
            self.execute(ts, 0, Action::Custom(op))?;
        }
        Ok(())
    }
}
