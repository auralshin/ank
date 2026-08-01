#![warn(missing_docs)]
//! Pluggable ingestion of real Aave protocol state.
//!
//! The protocol models are configured through JSON ops applied via
//! [`ank_protocol::Protocol::apply_historical`], and [`ank_replay`] already
//! routes those to a registry. This crate supplies the missing piece: a
//! provider-agnostic description of a real Aave deployment, and the translation
//! from it into ops the V3 and V4 models accept.
//!
//! ```text
//!   your source  ->  AaveSnapshot  ->  ChainEvents  ->  apply_to_registry
//!   (subgraph,        (normalised       (ank-replay)      (model hydrated)
//!    RPC, JSON)        state)
//! ```
//!
//! # Plugging in a source
//!
//! Implement [`SnapshotSource`]. Anything that can produce an [`AaveSnapshot`]
//! works — a subgraph query, a batch of RPC reads, or a file someone exported.
//! No network code lives here, which keeps the crate testable and leaves the
//! transport choice to the caller.
//!
//! # Units
//!
//! [`AaveSnapshot`] is stated in the units Aave itself publishes: prices and
//! amounts 1e18-scaled, rates in RAY, everything else in basis points. The
//! conversions the models need happen in [`AaveSnapshot::to_events`], so a
//! source implementation never has to know model internals.

pub mod subgraph;

use ank_replay::ChainEvent;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Which model the emitted ops should target.
///
/// The two models take different configuration ops, so the same snapshot
/// produces different events depending on the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetModel {
    /// `ank-protocol-aave-v3`: one pool, per-reserve configuration.
    V3,
    /// `ank-protocol-aave-v4`: Liquidity Hub plus Spokes.
    V4,
}

/// One reserve as published by a live Aave deployment.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReserveState {
    /// Engine token id to map this reserve onto.
    pub token: u32,
    /// Human symbol, carried for diagnostics and for naming Spokes.
    pub symbol: String,
    /// Price in 1e18.
    pub price_e18: u128,
    /// Loan-to-value, bps.
    pub ltv_bps: u16,
    /// Liquidation threshold, bps.
    pub liq_threshold_bps: u16,
    /// Liquidation bonus in Aave's own encoding: `10_000 + bonus`, so `10_500`
    /// is a 5% bonus. Converted per model on the way out, because V3 takes the
    /// excess alone while V4 takes the full factor.
    pub liq_bonus_bps: u16,
    /// Variable borrow rate as a per-tick RAY fraction.
    ///
    /// Aave publishes an annualised rate; convert with [`apr_ray_to_per_tick`]
    /// before constructing this.
    pub variable_rate_ray_per_tick: u128,
    /// V4 collateral risk in bps. Ignored when targeting V3, which has no
    /// equivalent concept.
    #[serde(default)]
    pub collateral_risk_bps: u32,
    /// V4 credit line for this asset, 1e18. Ignored when targeting V3.
    #[serde(default)]
    pub credit_line_e18: u128,
}

/// A normalised view of a live Aave deployment at one instant.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AaveSnapshot {
    /// Timestamp the snapshot describes.
    pub ts: u64,
    /// Reserves listed by the deployment.
    pub reserves: Vec<ReserveState>,
    /// Spoke name to create when targeting V4. Unused for V3.
    #[serde(default)]
    pub spoke: Option<String>,
}

/// Convert an annualised RAY rate, as Aave publishes it, into the per-tick RAY
/// fraction both models expect.
///
/// Aave reports e.g. `50000000000000000000000000` for 5% APR. The models take
/// the growth added per tick, so this divides rather than compounding —
/// matching how the models apply it.
#[must_use]
pub fn apr_ray_to_per_tick(apr_ray: u128, ticks_per_year: u64) -> u128 {
    if ticks_per_year == 0 {
        return 0;
    }
    apr_ray / ticks_per_year as u128
}

/// Anything that can produce an [`AaveSnapshot`].
///
/// Implement this to plug in a subgraph client, an RPC batch reader, or a file
/// loader. Kept synchronous and transport-free so implementations stay testable.
pub trait SnapshotSource {
    /// Produce the deployment state as of `at_ts`.
    fn snapshot(&self, at_ts: u64) -> Result<AaveSnapshot>;
}

/// A [`SnapshotSource`] backed by an in-memory snapshot.
///
/// Useful for tests and for replaying a snapshot someone exported to JSON.
pub struct StaticSource(pub AaveSnapshot);

impl SnapshotSource for StaticSource {
    fn snapshot(&self, _at_ts: u64) -> Result<AaveSnapshot> {
        Ok(self.0.clone())
    }
}

impl AaveSnapshot {
    /// Parse a snapshot from JSON, as exported from a subgraph query.
    pub fn from_json(raw: &str) -> Result<Self> {
        Ok(serde_json::from_str(raw)?)
    }

    /// Validate the snapshot before it is turned into ops.
    ///
    /// Catching this here gives a message naming the offending reserve, rather
    /// than a model-level error about an op the caller never wrote.
    pub fn validate(&self, target: TargetModel) -> Result<()> {
        if self.reserves.is_empty() {
            bail!("snapshot has no reserves");
        }
        let mut seen = std::collections::BTreeSet::new();
        for r in &self.reserves {
            if !seen.insert(r.token) {
                bail!("duplicate token id {} ({})", r.token, r.symbol);
            }
            if r.price_e18 == 0 {
                bail!("reserve {} has a zero price", r.symbol);
            }
            if r.liq_threshold_bps < r.ltv_bps {
                bail!(
                    "reserve {}: liquidation threshold {} is below LTV {}",
                    r.symbol,
                    r.liq_threshold_bps,
                    r.ltv_bps
                );
            }
        }
        if target == TargetModel::V4 && self.spoke.is_none() {
            bail!("targeting V4 requires a spoke name in the snapshot");
        }
        Ok(())
    }

    /// Translate into routed events for `target_protocol`.
    ///
    /// The result feeds straight into [`ank_replay::apply_to_registry`].
    pub fn to_events(
        &self,
        target_protocol: &str,
        target: TargetModel,
    ) -> Result<Vec<(String, ChainEvent)>> {
        self.validate(target)?;
        let ops = match target {
            TargetModel::V3 => self.v3_ops(),
            TargetModel::V4 => self.v4_ops(),
        };
        Ok(ops
            .into_iter()
            .map(|payload| {
                (
                    target_protocol.to_string(),
                    ChainEvent {
                        ts: self.ts,
                        market_hint: None,
                        payload,
                    },
                )
            })
            .collect())
    }

    fn v3_ops(&self) -> Vec<serde_json::Value> {
        self.reserves
            .iter()
            .map(|r| {
                json!({
                    "kind": "add_reserve",
                    "token": r.token,
                    "ltv_bps": r.ltv_bps,
                    "liq_threshold_bps": r.liq_threshold_bps,
                    "price_e18": r.price_e18.to_string(),
                    "variable_rate_ray_per_tick": r.variable_rate_ray_per_tick.to_string(),
                    "liq_fraction_bps": 5_000,
                    "liq_close_factor_bps": 5_000,
                    // V3 stores the excess over 100%, not the full factor.
                    "liq_bonus_bps": r.liq_bonus_bps.saturating_sub(10_000),
                    "protocol_fee_bps": 0
                })
            })
            .collect()
    }

    fn v4_ops(&self) -> Vec<serde_json::Value> {
        // `validate` guarantees the spoke is present when targeting V4.
        let spoke = self.spoke.clone().unwrap_or_default();
        let mut ops = Vec::with_capacity(self.reserves.len() * 2 + 1);

        // Hub assets must exist before the spoke can list them.
        for r in &self.reserves {
            ops.push(json!({
                "kind": "add_hub_asset",
                "token": r.token,
                "price_e18": r.price_e18.to_string(),
                "base_rate_ray_per_tick": r.variable_rate_ray_per_tick.to_string(),
                "collateral_risk_bps": r.collateral_risk_bps
            }));
        }
        ops.push(json!({ "kind": "add_spoke", "spoke": spoke }));
        for r in &self.reserves {
            ops.push(json!({
                "kind": "add_spoke_reserve",
                "spoke": spoke,
                "token": r.token,
                "ltv_bps": r.ltv_bps,
                "liq_threshold_bps": r.liq_threshold_bps,
                "credit_line_e18": r.credit_line_e18.to_string()
            }));
        }
        ops
    }
}
