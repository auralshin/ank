#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Agent-based market (ABM) scaffolding for ank.
//!
//! This module provides:
//! - [`WorldView`] — a read-only snapshot of the world for agents,
//! - [`Agent`] — trait for building strategy/keeper/MEV agents,
//! - [`BlockBuilder`] — pluggable ordering/packing policy,
//! - [`MevBlockBuilder`] — simple “gas_bid/priority” sorter,
//! - [`AbmRunner`] — coordinates agents → bundles → engine execution,
//! - `dex_actions` — helpers to construct strongly-typed DEX actions.
//!
//! # Design
//! - **Pure planning**: Agents only *propose* transactions. State changes happen
//!   when the engine executes the produced bundles.
//! - **Determinism**: Plans are stamped with `(agent_idx, seq)` for consistent
//!   tie-breaking across runs.
//! - **Safety**: A per-agent cap (`MAX_PLANS_PER_AGENT`) prevents flooding a tick.
//!
//! # Example
//! ```rust,no_run
//! use ank_agents::*; // assuming this file is your crate root; adjust as needed
//! # use ank_engine::Engine;
//! # fn build_engine() -> Engine { unimplemented!() }
//! let mut engine = build_engine();
//!
//! let mut runner = AbmRunner::new();
//! runner.register(Box::new(NoiseTraderAgent {
//!     user: 1,
//!     target: "uniswap-v3".into(),
//!     mean_notional_e18: 1_000_000_000_000_000_000u128,
//! }));
//!
//! runner.init(&engine).unwrap();
//! // One global ABM tick (all agents observe → plan → engine executes):
//! runner.tick(&mut engine).unwrap();
//! ```

use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use tracing::info;

use ank_accounting::{Balances, UserId};
use ank_engine::{Engine, EngineCtx};
use ank_exec::{Tx, TxBundle};
use ank_protocol::Action;

#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

/// Per-agent defensive cap: maximum number of planned txs accepted from a single
/// agent in one ABM tick. Prevents flooding/starvation.
const MAX_PLANS_PER_AGENT: usize = 64;

/// A read-only snapshot of the world for agents to reason over.
///
/// - `markets`: protocol id → free-shape JSON returned by `Protocol::view_market()`.
/// - `portfolios`: `UserId` → on-engine wallet balances (e18).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct WorldView {
    /// Protocol id → protocol-level market view (free shape JSON).
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<string, any>"))]
    pub markets: IndexMap<String, serde_json::Value>,
    /// `UserId` → balances (token → amount e18 as decimal strings in TS).
    #[cfg_attr(
        feature = "ts-bindings",
        ts(type = "Record<number, Record<number, string>>")
    )]
    pub portfolios: IndexMap<UserId, Balances>,
}

impl WorldView {
    /// Build a [`WorldView`] from the current engine state (cheap clone of views and portfolios).
    pub fn from_engine(e: &Engine) -> Self {
        let mut markets = IndexMap::new();
        for (id, p) in e.protocols.iter() {
            markets.insert(id.clone(), p.view_market());
        }
        Self {
            markets,
            portfolios: e.portfolios.clone(),
        }
    }
}

/// A planned transaction with scheduling metadata used by block builders.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct PlannedTx {
    /// The user on whose behalf this tx will execute.
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub user: UserId,
    /// The concrete tx (target protocol + action).
    pub tx: Tx,
    /// Higher `priority` executes earlier (after gas bid).
    pub priority: i64,
    /// Simple stand-in for a “gas bid” used by builders to sort.
    pub gas_bid: u64,

    /// Internal deterministic tie-breakers (not exported / not serialized).
    #[serde(skip_serializing, skip_deserializing)]
    #[cfg_attr(feature = "ts-bindings", ts(skip))]
    pub agent_idx: u32,
    /// Sequence number within the agent’s batch (0-based).
    #[serde(skip_serializing, skip_deserializing)]
    #[cfg_attr(feature = "ts-bindings", ts(skip))]
    pub seq: u32,
}

impl PlannedTx {
    /// Construct a new planned transaction.
    pub fn new(user: UserId, tx: Tx, priority: i64, gas_bid: u64) -> Self {
        Self {
            user,
            tx,
            priority,
            gas_bid,
            agent_idx: 0,
            seq: 0,
        }
    }
}

/// Strongly-typed helpers for building common DEX actions (avoid free-form JSON typos).
pub mod dex_actions {
    use super::*;

    /// Create a `swap_exact_in` action.
    ///
    /// - `zero_for_one`: trade direction flag
    /// - `amount_in_e18`: input amount (1e18 scale)
    /// - `min_out_e18`: minimum acceptable output amount (slippage guard)
    pub fn swap_exact_in(zero_for_one: bool, amount_in_e18: u128, min_out_e18: u128) -> Action {
        Action::Custom(serde_json::json!({
            "kind": "swap_exact_in",
            "zero_for_one": zero_for_one,
            "amount_in_e18": amount_in_e18.to_string(),
            "min_out": min_out_e18.to_string(),
        }))
    }
}

/// Trait implemented by any agent that can observe the world and produce
/// a set of planned transactions each ABM tick.
pub trait Agent: Send + Sync {
    /// A short, stable name for logging/metrics.
    fn name(&self) -> &'static str;

    /// One-time initialization hook (e.g., pre-compute handles).
    fn init(&mut self, _engine: &Engine) -> Result<()> {
        Ok(())
    }

    /// Run once every N ticks (default `1` = every tick).
    fn stride(&self) -> u64 {
        1
    }

    /// Plan transactions for the current tick. The engine executes the returned
    /// txs if they pass fees/risk policies.
    fn step(&mut self, ctx: EngineCtx, world: &WorldView) -> Vec<PlannedTx>;
}

/// Block builder abstraction: takes a pool of planned txs and returns per-user bundles.
///
/// Builders decide ordering (e.g., by gas bid / priority) and how to group txs
/// into bundles submitted to the engine.
pub trait BlockBuilder: Send + Sync {
    /// Build bundles for this tick from a set of planned transactions.
    fn build(&mut self, ctx: EngineCtx, plans: Vec<PlannedTx>) -> Vec<(UserId, TxBundle)>;
}

/// A simple builder that sorts by:
/// `(gas_bid DESC, priority DESC, agent_idx ASC, seq ASC)`,
/// then preserves per-user order when forming bundles.
pub struct MevBlockBuilder;

impl BlockBuilder for MevBlockBuilder {
    fn build(&mut self, _ctx: EngineCtx, mut plans: Vec<PlannedTx>) -> Vec<(UserId, TxBundle)> {
        plans.sort_by(|a, b| {
            b.gas_bid
                .cmp(&a.gas_bid)
                .then(b.priority.cmp(&a.priority))
                .then(a.agent_idx.cmp(&b.agent_idx))
                .then(a.seq.cmp(&b.seq))
        });

        let mut grouped: IndexMap<UserId, Vec<Tx>> = IndexMap::new();
        for p in plans {
            grouped.entry(p.user).or_default().push(p.tx);
        }
        grouped
            .into_iter()
            .map(|(u, txs)| (u, TxBundle { txs }))
            .collect()
    }
}

/// Coordinates all agents with the engine. One “global tick”:
/// 1) all agents observe the same [`WorldView`],
/// 2) produce planned txs,
/// 3) builder assembles per-user bundles,
/// 4) engine executes all bundles at the same timestamp.
pub struct AbmRunner {
    /// Registered agents participating in the market.
    pub agents: Vec<Box<dyn Agent>>,
    /// Current block builder implementation (MEV policy).
    pub builder: Box<dyn BlockBuilder>,
}

impl AbmRunner {
    /// Create an empty runner with [`MevBlockBuilder`] as default builder.
    pub fn new() -> Self {
        Self {
            agents: Vec::new(),
            builder: Box::new(MevBlockBuilder),
        }
    }

    /// Replace the block builder.
    pub fn with_builder(mut self, builder: Box<dyn BlockBuilder>) -> Self {
        self.builder = builder;
        self
    }

    /// Register an agent.
    pub fn register(&mut self, a: Box<dyn Agent>) {
        self.agents.push(a)
    }

    /// Initialize all agents once (called before the first tick).
    pub fn init(&mut self, engine: &Engine) -> Result<()> {
        for a in self.agents.iter_mut() {
            a.init(engine)?;
        }
        Ok(())
    }

    /// Run one ABM tick: all agents act at the same timestamp.
    pub fn tick(&mut self, engine: &mut Engine) -> Result<()> {
        // Build a read-only world snapshot
        let world = WorldView::from_engine(engine);
        let ctx = EngineCtx {
            ts: engine.ts,
            step_idx: engine.step_idx,
        };

        // Let every agent plan
        let mut planned: Vec<PlannedTx> = Vec::with_capacity(self.agents.len().saturating_mul(4));

        for (idx, a) in self.agents.iter_mut().enumerate() {
            let stride = a.stride().max(1);
            if (ctx.step_idx % stride) != 0 {
                continue;
            }

            let mut v = a.step(ctx, &world);
            if v.len() > MAX_PLANS_PER_AGENT {
                v.truncate(MAX_PLANS_PER_AGENT);
            }
            if !v.is_empty() {
                info!("agent '{}' planned {} tx(s)", a.name(), v.len());
            }

            // Stamp deterministic tie-breakers
            for (seq, mut p) in v.into_iter().enumerate() {
                p.agent_idx = idx as u32;
                p.seq = seq as u32;
                planned.push(p);
            }
        }

        // Assemble bundles via block builder
        let bundles_by_user = self.builder.build(ctx, planned);

        // Execute all bundles at the SAME tick
        let plans: Vec<(UserId, Vec<TxBundle>)> = bundles_by_user
            .into_iter()
            .map(|(u, b)| (u, vec![b]))
            .collect();

        engine.tick_multi(plans).map(|_| ())
    }
}

/// A lightweight “noise trader” agent that submits periodic swaps to a DEX.
pub struct NoiseTraderAgent {
    /// User on whose behalf the trades are executed.
    pub user: UserId,
    /// Target DEX protocol id (e.g., `"uniswap-v3"`).
    pub target: String,
    /// Mean notional (1e18) for each swap.
    pub mean_notional_e18: u128,
}

impl Agent for NoiseTraderAgent {
    fn name(&self) -> &'static str {
        "noise_trader"
    }
    fn step(&mut self, ctx: EngineCtx, _world: &WorldView) -> Vec<PlannedTx> {
        // Minimal deterministic “noise”: alternate directions each tick
        let zero_for_one = (ctx.step_idx % 2) == 0;
        let tx = Tx {
            to: self.target.clone(),
            action: dex_actions::swap_exact_in(zero_for_one, self.mean_notional_e18, 0),
            gas_limit: Some(200_000),
        };
        vec![PlannedTx::new(self.user, tx, 0, 1)]
    }
}

/// Try to close price gaps across two DEX markets (very simplified).
pub struct DexArbAgent {
    /// User executing the arbitrage.
    pub user: UserId,
    /// First DEX id (e.g., `"uniswap-v3"`).
    pub dex_a: String,
    /// Second DEX id.
    pub dex_b: String,
    /// If `abs(rel_gap)` exceeds this threshold in **bps**, attempt a two-leg trade.
    pub threshold_bps: u32,
}

impl Agent for DexArbAgent {
    fn name(&self) -> &'static str {
        "dex_arb"
    }
    fn step(&mut self, _ctx: EngineCtx, world: &WorldView) -> Vec<PlannedTx> {
        let (Some(a), Some(b)) = (
            world.markets.get(&self.dex_a),
            world.markets.get(&self.dex_b),
        ) else {
            return vec![];
        };

        let (Some(px_a), Some(px_b)) = (read_mid_e18(a), read_mid_e18(b)) else {
            return vec![];
        };
        if px_a == 0 || px_b == 0 {
            return vec![];
        }

        // rel_gap_bps ≈ (px_a - px_b)/px_b * 10_000
        let rel_gap_bps: i64 = (((px_a as i128 - px_b as i128) * 10_000) / (px_b as i128)) as i64;
        let t = self.threshold_bps as i64;
        if rel_gap_bps.abs() <= t {
            return vec![];
        }

        // If A > B, buy on B, sell on A — represent as two swaps.
        let buy_on = if rel_gap_bps > 0 {
            &self.dex_b
        } else {
            &self.dex_a
        };
        let sell_on = if rel_gap_bps > 0 {
            &self.dex_a
        } else {
            &self.dex_b
        };

        let amount_in = 1_000_000_000_000_000_000u128; // 1e18 (tunable)
        let buy_tx = Tx {
            to: buy_on.clone(),
            action: dex_actions::swap_exact_in(true, amount_in, 0),
            gas_limit: Some(200_000),
        };
        let sell_tx = Tx {
            to: sell_on.clone(),
            action: dex_actions::swap_exact_in(false, amount_in, 0),
            gas_limit: Some(200_000),
        };

        vec![
            PlannedTx::new(self.user, buy_tx, 5, 5),
            PlannedTx::new(self.user, sell_tx, 5, 5),
        ]
    }
}

/// A super-light “sandwich bot” stub: front-run + back-run with higher gas.
pub struct SandwichBot {
    /// User on whose behalf the sandwich is executed.
    pub user: UserId,
    /// Target DEX protocol id.
    pub target: String,
}

impl Agent for SandwichBot {
    fn name(&self) -> &'static str {
        "sandwich_bot"
    }
    fn step(&mut self, _ctx: EngineCtx, _world: &WorldView) -> Vec<PlannedTx> {
        let half = 500_000_000_000_000_000u128; // 0.5e18
        let pre = Tx {
            to: self.target.clone(),
            action: dex_actions::swap_exact_in(true, half, 0),
            gas_limit: Some(200_000),
        };
        let post = Tx {
            to: self.target.clone(),
            action: dex_actions::swap_exact_in(false, half, 0),
            gas_limit: Some(200_000),
        };

        vec![
            PlannedTx::new(self.user, pre, 10, 100),   // front-run
            PlannedTx::new(self.user, post, -10, 100), // back-run
        ]
    }
}

/// Read a `mid_e18` price (as string or number) from a protocol market view JSON.
fn read_mid_e18(m: &serde_json::Value) -> Option<u128> {
    if let Some(s) = m.get("mid_e18").and_then(|v| v.as_str()) {
        return s.parse::<u128>().ok();
    }
    if let Some(n) = m.get("mid_e18").and_then(|v| v.as_u64()) {
        return Some(n as u128);
    }
    None
}
