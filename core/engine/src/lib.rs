use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use tracing::info;
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

use ank_accounting::{Balances, Timestamp, UserId};
use ank_exec::{execute_bundle, TxBundle};
use ank_protocol::{ExecOutcome, Protocol};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/EngineCtx.d.ts")
)]
pub struct EngineCtx {
    pub ts: Timestamp,
    pub step_idx: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/EngineMetrics.d.ts")
)]
pub struct EngineMetrics {
    pub steps: u64,
    pub bundles_submitted: u64,
    pub txs_executed: u64,
}

pub struct Engine {
    pub protocols: IndexMap<String, Box<dyn Protocol>>,
    pub portfolios: IndexMap<UserId, Balances>,
    pub ts: Timestamp,
    pub step_idx: u64,
    pub metrics: EngineMetrics,
}

impl Engine {
    pub fn new(protocols: IndexMap<String, Box<dyn Protocol>>, start_ts: Timestamp) -> Self {
        Self {
            protocols,
            portfolios: IndexMap::new(),
            ts: start_ts,
            step_idx: 0,
            metrics: EngineMetrics::default(),
        }
    }

    pub fn balances_mut(&mut self, user: UserId) -> &mut Balances {
        self.portfolios.entry(user).or_default()
    }

    pub fn tick<F>(&mut self, user: UserId, mut plan: F) -> Result<Vec<Vec<ExecOutcome>>>
    where
        F: FnMut(
            EngineCtx,
            &indexmap::IndexMap<String, Box<dyn Protocol>>,
            &indexmap::IndexMap<UserId, ank_accounting::Balances>,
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
        self.metrics.steps += 1;
        self.metrics.bundles_submitted += bundles.len() as u64;

        let mut all_outcomes = Vec::with_capacity(bundles.len());
        for b in bundles.iter() {
            let outs = execute_bundle(&mut self.protocols, self.ts, user, b)?;
            let bal = self.balances_mut(user);
            for out in &outs {
                bal.apply_delta(&out.delta)?;
            }
            self.metrics.txs_executed += b.txs.len() as u64;
            all_outcomes.push(outs);
        }

        info!(
            "tick step={} ts={} bundles={} txs_executed={}",
            self.step_idx,
            self.ts,
            bundles.len(),
            self.metrics.txs_executed
        );

        self.step_idx += 1;
        self.ts += 1;
        Ok(all_outcomes)
    }

    pub fn tick_with_bundles(
        &mut self,
        user: UserId,
        bundles: Vec<TxBundle>,
    ) -> Result<Vec<Vec<ExecOutcome>>> {
        let mut once = Some(bundles);
        self.tick(user, move |_, _, _| once.take().unwrap_or_default())
    }
}
