#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Fee-aware engine orchestration with callback-based execution.
//!
//! This engine coordinates protocol execution, per-user portfolios,
//! optional gas/fee policies, and per-tick lifecycle.

use std::sync::Arc;

use ank_accounting::{Balances, Timestamp, TokenId, UserId};
use ank_exec::{self, ExecStage, Tx, TxBundle};
use ank_protocol::{ExecOutcome, Protocol};
use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use tracing::info;
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[cfg(feature = "fees")]
pub use crate::fees_cfg::{FeesConfig, GasPricePolicy, OnShortfall};

/// Fee policy definitions (enabled when the `fees` feature is set).
#[cfg(feature = "fees")]
mod fees_cfg {
    use super::*;
    use std::fmt;

    /// How the engine obtains gas price (in **gwei**).
    #[derive(Clone)]
    pub enum GasPricePolicy {
        /// Fixed gas price in gwei (1e9 wei).
        FixedGwei(u64),
        /// Callback: compute gas price (in gwei) for the given timestamp.
        Callback(Arc<dyn Fn(Timestamp) -> u64 + Send + Sync>),
    }
    // Manual Debug (callbacks aren't Debug)
    impl fmt::Debug for GasPricePolicy {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                GasPricePolicy::FixedGwei(g) => f.debug_tuple("FixedGwei").field(g).finish(),
                GasPricePolicy::Callback(_) => f.write_str("Callback(..)"),
            }
        }
    }

    /// What to do if the user cannot pay fees.
    #[derive(Clone, Debug)]
    pub enum OnShortfall {
        /// Reject the tx **before** execution (only in precharge path).
        RejectTx,
        /// Allow negative balance on the gas token.
        AllowDebt,
    }

    /// Full fee configuration.
    #[derive(Clone, Debug)]
    pub struct FeesConfig {
        /// The token used to pay gas (e.g., native coin).
        pub gas_token: TokenId,
        /// Gas price policy (gwei).
        pub price: GasPricePolicy,
        /// Behavior when funds are insufficient.
        pub on_shortfall: OnShortfall,
    }
}

/// Execution context passed to planners (tick index + timestamp).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct EngineCtx {
    /// Simulation timestamp (e.g., block index).
    pub ts: Timestamp,
    /// Monotonic tick counter.
    pub step_idx: u64,
}

/// High-level counters for observability.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct EngineMetrics {
    /// Number of ticks processed.
    pub steps: u64,
    /// Total bundles submitted.
    pub bundles_submitted: u64,
    /// Total txs executed successfully.
    pub txs_executed: u64,
    /// Txs rejected at **precharge** (fees shortfall).
    pub txs_rejected_gas: u64,
}
impl EngineMetrics {
    /// Increment gas-rejected tx counter.
    pub fn inc_tx_rejected_gas(&mut self) {
        self.txs_rejected_gas = self.txs_rejected_gas.saturating_add(1);
    }
}

/// Orchestrates protocols, user portfolios, and optional fee policy.
pub struct Engine {
    /// Registered protocol instances (by id).
    pub protocols: IndexMap<String, Box<dyn Protocol>>,
    /// User wallets (token → amount e18).
    pub portfolios: IndexMap<UserId, Balances>,
    /// Current timestamp.
    pub ts: Timestamp,
    /// Current tick index.
    pub step_idx: u64,
    /// Metrics counters.
    pub metrics: EngineMetrics,
    /// Optional fee configuration (requires the `fees` feature).
    #[cfg(feature = "fees")]
    fees: Option<FeesConfig>,
}

impl Engine {
    /// Create a new engine starting at `start_ts`.
    pub fn new(protocols: IndexMap<String, Box<dyn Protocol>>, start_ts: Timestamp) -> Self {
        Self {
            protocols,
            portfolios: IndexMap::new(),
            ts: start_ts,
            step_idx: 0,
            metrics: EngineMetrics::default(),
            #[cfg(feature = "fees")]
            fees: None,
        }
    }

    /// Set or clear the fee configuration.
    #[cfg(feature = "fees")]
    pub fn set_fees(&mut self, f: Option<FeesConfig>) {
        self.fees = f;
    }

    /// Resolve gas price (gwei) for a given timestamp.
    #[cfg(feature = "fees")]
    #[inline]
    fn gas_price_gwei_at(&self, ts: Timestamp) -> u64 {
        match self.fees.as_ref().map(|c| &c.price) {
            Some(GasPricePolicy::FixedGwei(g)) => *g,
            Some(GasPricePolicy::Callback(cb)) => (cb)(ts),
            None => 0,
        }
    }

    /// Mutable access to a user's balances (creates an empty wallet if missing).
    #[inline]
    pub fn balances_mut(&mut self, user: UserId) -> &mut Balances {
        self.portfolios.entry(user).or_default()
    }
    /// **Cloned** snapshot of a user's balances.
    #[inline]
    pub fn balances(&self, user: UserId) -> Balances {
        self.portfolios.get(&user).cloned().unwrap_or_default()
    }
    /// Immutable reference to a user's balances.
    #[inline]
    pub fn balances_ref(&self, user: UserId) -> Option<&Balances> {
        self.portfolios.get(&user)
    }

    /// Compute fee in **1e18** units from `gas` at `ts`.
    #[cfg(feature = "fees")]
    fn fee_from_gas(&self, ts: Timestamp, gas: u64) -> u128 {
        let price_gwei = self.gas_price_gwei_at(ts) as u128; // gwei
        (gas as u128)
            .saturating_mul(price_gwei)
            .saturating_mul(1_000_000_000u128) // gwei → wei (1e9)
    }

    /// Execute a bundle in **best-effort** mode using the `exec` callback API.
    pub fn apply_bundle_with_cb_best_effort(
        &mut self,
        ts: Timestamp,
        user: UserId,
        bundle: &TxBundle,
    ) -> Result<Vec<ExecOutcome>> {
        let mut outs = Vec::with_capacity(bundle.txs.len());

        for tx in &bundle.txs {
            #[cfg(feature = "fees")]
            let mut precharged_e18: Option<u128> = None;

            let protocols = &mut self.protocols;
            let portfolios = &mut self.portfolios;
            #[cfg(feature = "fees")]
            let fees = &self.fees;
            let metrics = &mut self.metrics;

            let mut cb =
                |stage: ExecStage, _tx: &Tx, out: Option<&ExecOutcome>| -> anyhow::Result<()> {
                    #[cfg(feature = "fees")]
                    let cfg = fees.as_ref();

                    match stage {
                        ExecStage::PreTx => {
                            // Optional precharge if gas_limit is provided.
                            #[cfg(feature = "fees")]
                            if let (Some(cfg), Some(limit)) = (cfg, tx.gas_limit) {
                                let price_gwei = match &cfg.price {
                                    GasPricePolicy::FixedGwei(g) => *g,
                                    GasPricePolicy::Callback(cb) => (cb)(ts),
                                } as u128;
                                let pre = (limit as u128)
                                    .saturating_mul(price_gwei)
                                    .saturating_mul(1_000_000_000u128);

                                // Reject (if configured) before executing the protocol.
                                let w = portfolios.entry(user).or_default();
                                let have = w.get(cfg.gas_token);
                                if matches!(cfg.on_shortfall, OnShortfall::RejectTx) && have < pre {
                                    return Err(anyhow::anyhow!(
                                        "gas precharge shortfall: need {}, have {}",
                                        pre,
                                        have
                                    ));
                                }
                                // Deduct precharge (debt allowed if policy says so).
                                w.set(cfg.gas_token, have.saturating_sub(pre));
                                precharged_e18 = Some(pre);
                            }
                            Ok(())
                        }
                        ExecStage::PostTx => {
                            // Apply protocol deltas first, then adjust fees.
                            if let Some(outcome) = out {
                                portfolios
                                    .entry(user)
                                    .or_default()
                                    .apply_delta(&outcome.delta)?;

                                #[cfg(feature = "fees")]
                                if let Some(cfg) = cfg {
                                    let price_gwei = match &cfg.price {
                                        GasPricePolicy::FixedGwei(g) => *g,
                                        GasPricePolicy::Callback(cb) => (cb)(ts),
                                    } as u128;

                                    let gas_used: u128 = u64::from(outcome.gas_used) as u128;
                                    let fee_e18 = gas_used
                                        .saturating_mul(price_gwei)
                                        .saturating_mul(1_000_000_000u128);

                                    let w = portfolios.entry(user).or_default();
                                    let cur = w.get(cfg.gas_token);

                                    match precharged_e18.take() {
                                        Some(pre) => {
                                            if pre > fee_e18 {
                                                let refund = pre - fee_e18;
                                                w.set(cfg.gas_token, cur.saturating_add(refund));
                                            } else if fee_e18 > pre {
                                                let extra = fee_e18 - pre;
                                                w.set(cfg.gas_token, cur.saturating_sub(extra));
                                            }
                                        }
                                        None => {
                                            // Post-charge exact used fee.
                                            w.set(cfg.gas_token, cur.saturating_sub(fee_e18));
                                        }
                                    }
                                }
                            }
                            Ok(())
                        }
                    }
                };

            match ank_exec::execute_tx_with_cb(protocols, ts, user, tx, &mut cb) {
                Ok(out) => outs.push(out),
                Err(_e) => {
                    metrics.inc_tx_rejected_gas();
                    continue;
                }
            }
        }
        Ok(outs)
    }

    /// Execute one planning pass: call `plan`, then execute the produced bundles for `user`.
    pub fn tick<F>(&mut self, user: UserId, mut plan: F) -> Result<Vec<Vec<ExecOutcome>>>
    where
        F: FnMut(
            EngineCtx,
            &IndexMap<String, Box<dyn Protocol>>,
            &IndexMap<UserId, Balances>,
        ) -> Vec<TxBundle>,
    {
        for (_k, p) in self.protocols.iter_mut() {
            p.on_tick(self.ts)?;
        }
        let ctx = EngineCtx {
            ts: self.ts,
            step_idx: self.step_idx,
        };
        let bundles = plan(ctx, &self.protocols, &self.portfolios);

        self.metrics.steps = self.metrics.steps.saturating_add(1);
        self.metrics.bundles_submitted = self
            .metrics
            .bundles_submitted
            .saturating_add(bundles.len() as u64);

        let mut all_outcomes = Vec::with_capacity(bundles.len());
        for b in bundles.iter() {
            let outs = self.apply_bundle_with_cb_best_effort(self.ts, user, b)?;
            self.metrics.txs_executed = self.metrics.txs_executed.saturating_add(outs.len() as u64);
            all_outcomes.push(outs);
        }

        info!(
            "tick step={} ts={} bundles={} txs_ok={} txs_rej_gas={}",
            self.step_idx,
            self.ts,
            bundles.len(),
            self.metrics.txs_executed,
            self.metrics.txs_rejected_gas
        );

        self.step_idx = self.step_idx.saturating_add(1);
        self.ts = self.ts.saturating_add(1);
        Ok(all_outcomes)
    }

    /// Convenience: run exactly the provided bundles for one user this tick.
    pub fn tick_with_bundles(
        &mut self,
        user: UserId,
        bundles: Vec<TxBundle>,
    ) -> Result<Vec<Vec<ExecOutcome>>> {
        let mut once = Some(bundles);
        self.tick(user, move |_, _, _| once.take().unwrap_or_default())
    }

    /// Execute bundles for multiple users in one global tick (shared timestamp).
    pub fn tick_multi(
        &mut self,
        plans: Vec<(UserId, Vec<TxBundle>)>,
    ) -> Result<Vec<Vec<ExecOutcome>>> {
        for (_k, p) in self.protocols.iter_mut() {
            p.on_tick(self.ts)?;
        }
        let ctx = EngineCtx {
            ts: self.ts,
            step_idx: self.step_idx,
        };
        self.metrics.steps = self.metrics.steps.saturating_add(1);

        let mut all = Vec::new();
        for (user, bundles) in plans.into_iter() {
            self.metrics.bundles_submitted = self
                .metrics
                .bundles_submitted
                .saturating_add(bundles.len() as u64);
            for b in bundles.iter() {
                let outs = self.apply_bundle_with_cb_best_effort(ctx.ts, user, b)?;
                self.metrics.txs_executed =
                    self.metrics.txs_executed.saturating_add(outs.len() as u64);
                all.push(outs);
            }
        }

        info!(
            "tick(step={}, ts={}) multi-users, txs_ok={} txs_rej_gas={}",
            self.step_idx, self.ts, self.metrics.txs_executed, self.metrics.txs_rejected_gas
        );

        self.step_idx = self.step_idx.saturating_add(1);
        self.ts = self.ts.saturating_add(1);
        Ok(all)
    }
}
