//! Behavioural tests for the agent-based-modelling layer.
//!
//! The property that matters most here is determinism: two identical runs must
//! order transactions identically, because a backtest whose results depend on
//! iteration order cannot be compared against itself.

use ank_accounting::{BalancesDelta, Timestamp, TokenId, UserId};
use ank_agents::*;
use ank_engine::{Engine, EngineCtx};
use ank_exec::{Tx, TxBundle};
use ank_protocol::{Action, ExecOutcome, Protocol};
use anyhow::Result;
use indexmap::IndexMap;
use std::sync::{Arc, Mutex};

/// Accepts everything and credits token 1, so execution never masks an
/// ordering bug behind a rejection.
struct Sink;

impl Protocol for Sink {
    fn id(&self) -> &'static str {
        "dex"
    }
    fn execute(&mut self, _t: Timestamp, _u: UserId, _a: Action) -> Result<ExecOutcome> {
        let mut delta = BalancesDelta::default();
        delta.0.insert(TokenId(1), 1);
        Ok(ExecOutcome {
            delta,
            gas_used: 1u64.into(),
            events: vec![],
        })
    }
    fn view_market(&self) -> serde_json::Value {
        serde_json::json!({ "pool": "live" })
    }
}

fn engine() -> Engine {
    let mut protocols: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    protocols.insert("dex".into(), Box::new(Sink));
    let mut e = Engine::new(protocols, 1_000);
    e.balances_mut(1).set(TokenId(1), 1_000);
    e
}

fn tx() -> Tx {
    Tx {
        to: "dex".into(),
        action: Action::Noop,
        gas_limit: None,
    }
}

type Stamps = Arc<Mutex<Vec<(UserId, i64, u64, u32, u32)>>>;

/// Emits a fixed set of plans on the ticks its stride allows.
struct Scripted {
    user: UserId,
    plans: Vec<(i64, u64)>,
    stride: u64,
    steps_seen: Arc<Mutex<Vec<u64>>>,
}

impl Scripted {
    fn new(user: UserId, plans: Vec<(i64, u64)>) -> Self {
        Self {
            user,
            plans,
            stride: 1,
            steps_seen: Default::default(),
        }
    }
    fn every(mut self, n: u64) -> Self {
        self.stride = n;
        self
    }
}

impl Agent for Scripted {
    fn name(&self) -> &'static str {
        "scripted"
    }
    fn stride(&self) -> u64 {
        self.stride
    }
    fn step(&mut self, ctx: EngineCtx, _w: &WorldView) -> Vec<PlannedTx> {
        self.steps_seen.lock().unwrap().push(ctx.step_idx);
        self.plans
            .iter()
            .map(|(p, g)| PlannedTx::new(self.user, tx(), *p, *g))
            .collect()
    }
}

/// Captures what the builder was handed, then defers to the real one.
struct Recorder {
    seen: Stamps,
}

impl BlockBuilder for Recorder {
    fn build(&mut self, ctx: EngineCtx, plans: Vec<PlannedTx>) -> Vec<(UserId, TxBundle)> {
        self.seen.lock().unwrap().extend(
            plans
                .iter()
                .map(|p| (p.user, p.priority, p.gas_bid, p.agent_idx, p.seq)),
        );
        MevBlockBuilder.build(ctx, plans)
    }
}

// ------------------------------------------------------------------ world view

#[test]
fn the_world_view_snapshots_markets_and_portfolios() {
    let e = engine();
    let w = WorldView::from_engine(&e);
    assert_eq!(w.markets["dex"], serde_json::json!({ "pool": "live" }));
    assert_eq!(w.portfolios[&1].get(TokenId(1)), 1_000);
}

#[test]
fn every_agent_sees_the_same_world_within_a_tick() {
    // Agents must not observe each other's effects mid-tick, or the outcome
    // depends on registration order.
    struct Observer(Arc<Mutex<Vec<u128>>>);
    impl Agent for Observer {
        fn name(&self) -> &'static str {
            "observer"
        }
        fn step(&mut self, _c: EngineCtx, w: &WorldView) -> Vec<PlannedTx> {
            self.0
                .lock()
                .unwrap()
                .push(w.portfolios.get(&1).map(|b| b.get(TokenId(1))).unwrap_or(0));
            vec![PlannedTx::new(1, tx(), 0, 0)]
        }
    }

    let mut e = engine();
    let seen: Arc<Mutex<Vec<u128>>> = Default::default();
    let mut r = AbmRunner::new();
    r.register(Box::new(Observer(seen.clone())));
    r.register(Box::new(Observer(seen.clone())));
    r.tick(&mut e).unwrap();

    let s = seen.lock().unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(s[0], s[1], "agents disagreed about the same tick");
}

// ------------------------------------------------------------------- ordering

#[test]
fn plans_order_by_gas_bid_then_priority_then_agent_then_seq() {
    let seen: Stamps = Default::default();
    let mut e = engine();

    let mut r = AbmRunner::new().with_builder(Box::new(Recorder { seen: seen.clone() }));
    r.register(Box::new(Scripted::new(1, vec![(5, 10), (9, 10)])));
    r.register(Box::new(Scripted::new(2, vec![(9, 10), (1, 99)])));
    r.tick(&mut e).unwrap();

    let mut plans = seen.lock().unwrap().clone();
    plans.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then(b.1.cmp(&a.1))
            .then(a.3.cmp(&b.3))
            .then(a.4.cmp(&b.4))
    });

    assert_eq!(
        plans[0].2, 99,
        "highest gas bid wins regardless of priority"
    );
    assert_eq!(
        (plans[1].1, plans[1].3),
        (9, 0),
        "tie broken by agent index"
    );
    assert_eq!((plans[2].1, plans[2].3), (9, 1));
    assert_eq!(plans[3].1, 5, "lowest priority last");
}

#[test]
fn the_stamped_indices_identify_agent_and_submission_order() {
    let seen: Stamps = Default::default();
    let mut e = engine();
    let mut r = AbmRunner::new().with_builder(Box::new(Recorder { seen: seen.clone() }));
    r.register(Box::new(Scripted::new(1, vec![(0, 0), (0, 0), (0, 0)])));
    r.register(Box::new(Scripted::new(2, vec![(0, 0)])));
    r.tick(&mut e).unwrap();

    let plans = seen.lock().unwrap().clone();
    let first: Vec<(u32, u32)> = plans
        .iter()
        .filter(|p| p.0 == 1)
        .map(|p| (p.3, p.4))
        .collect();
    assert_eq!(
        first,
        vec![(0, 0), (0, 1), (0, 2)],
        "seq counts within an agent"
    );
    let second: Vec<(u32, u32)> = plans
        .iter()
        .filter(|p| p.0 == 2)
        .map(|p| (p.3, p.4))
        .collect();
    assert_eq!(second, vec![(1, 0)], "the second agent gets index 1");
}

#[test]
fn identical_runs_produce_identical_ordering() {
    let run = || {
        let seen: Stamps = Default::default();
        let mut e = engine();
        let mut r = AbmRunner::new().with_builder(Box::new(Recorder { seen: seen.clone() }));
        r.register(Box::new(Scripted::new(1, vec![(3, 7), (8, 7)])));
        r.register(Box::new(Scripted::new(2, vec![(8, 7), (2, 50)])));
        for _ in 0..5 {
            r.tick(&mut e).unwrap();
        }
        let out = seen.lock().unwrap().clone();
        out
    };
    assert_eq!(run(), run(), "two identical runs diverged");
}

#[test]
fn one_bundle_is_produced_per_user() {
    let ctx = EngineCtx { ts: 0, step_idx: 0 };
    let mut b = MevBlockBuilder;
    let bundles = b.build(
        ctx,
        vec![
            PlannedTx::new(1, tx(), 0, 1),
            PlannedTx::new(1, tx(), 0, 9),
            PlannedTx::new(2, tx(), 0, 5),
        ],
    );
    assert_eq!(bundles.len(), 2);
    let user_1 = bundles.iter().find(|(u, _)| *u == 1).unwrap();
    assert_eq!(user_1.1.txs.len(), 2, "a user's txs share one bundle");
}

// --------------------------------------------------------------------- stride

#[test]
fn stride_controls_how_often_an_agent_acts() {
    let mut e = engine();
    let a = Scripted::new(1, vec![(0, 0)]).every(3);
    let seen = a.steps_seen.clone();

    let mut r = AbmRunner::new();
    r.register(Box::new(a));
    for _ in 0..7 {
        r.tick(&mut e).unwrap();
    }
    assert_eq!(
        *seen.lock().unwrap(),
        vec![0, 3, 6],
        "a stride-3 agent acts on ticks 0, 3, 6"
    );
}

#[test]
fn a_zero_stride_is_treated_as_every_tick() {
    // Worth pinning: an unguarded modulo by zero would panic mid-run.
    let mut e = engine();
    let a = Scripted::new(1, vec![(0, 0)]).every(0);
    let seen = a.steps_seen.clone();
    let mut r = AbmRunner::new();
    r.register(Box::new(a));
    for _ in 0..3 {
        r.tick(&mut e).unwrap();
    }
    assert_eq!(*seen.lock().unwrap(), vec![0, 1, 2]);
}

// ----------------------------------------------------------------- flood cap

#[test]
fn one_agent_cannot_flood_a_tick() {
    let seen: Stamps = Default::default();
    let mut e = engine();
    let mut r = AbmRunner::new().with_builder(Box::new(Recorder { seen: seen.clone() }));
    r.register(Box::new(Scripted::new(1, vec![(0, 0); 500])));
    r.tick(&mut e).unwrap();

    let n = seen.lock().unwrap().len();
    assert_eq!(n, 64, "the per-agent cap bounds a tick");
}

// -------------------------------------------------------------------- runner

#[test]
fn a_tick_advances_the_engine_once_for_all_agents() {
    let mut e = engine();
    let mut r = AbmRunner::new();
    r.register(Box::new(Scripted::new(1, vec![(0, 0)])));
    r.register(Box::new(Scripted::new(2, vec![(0, 0)])));

    r.tick(&mut e).unwrap();
    assert_eq!(e.ts, 1_001, "one shared timestamp per ABM tick");
    assert_eq!(e.step_idx, 1);
    assert_eq!(e.balances(1).get(TokenId(1)), 1_001);
    assert_eq!(e.balances(2).get(TokenId(1)), 1);
}

#[test]
fn init_runs_once_per_agent_and_not_per_tick() {
    struct Counting(Arc<Mutex<u32>>);
    impl Agent for Counting {
        fn name(&self) -> &'static str {
            "counting"
        }
        fn init(&mut self, _e: &Engine) -> Result<()> {
            *self.0.lock().unwrap() += 1;
            Ok(())
        }
        fn step(&mut self, _c: EngineCtx, _w: &WorldView) -> Vec<PlannedTx> {
            vec![]
        }
    }
    let n: Arc<Mutex<u32>> = Default::default();
    let mut e = engine();
    let mut r = AbmRunner::new();
    r.register(Box::new(Counting(n.clone())));
    r.register(Box::new(Counting(n.clone())));
    r.init(&e).unwrap();
    r.tick(&mut e).unwrap();
    assert_eq!(*n.lock().unwrap(), 2);
}

#[test]
fn an_empty_runner_still_advances_time() {
    let mut e = engine();
    let mut r = AbmRunner::new();
    r.tick(&mut e).unwrap();
    assert_eq!(e.ts, 1_001);
}

// --------------------------------------------------------------- dex actions

#[test]
fn the_swap_helper_emits_the_expected_payload() {
    match dex_actions::swap_exact_in(true, 5, 4) {
        Action::Custom(v) => {
            assert_eq!(v["kind"], "swap_exact_in");
            assert_eq!(v["zero_for_one"], true);
            // Amounts cross as strings; e18 values overflow a JSON number.
            assert_eq!(v["amount_in_e18"], "5");
            assert_eq!(v["min_out"], "4");
        }
        other => panic!("expected a custom action, got {other:?}"),
    }
}

#[test]
fn the_noise_trader_alternates_direction_each_tick() {
    let mut a = NoiseTraderAgent {
        user: 1,
        target: "dex".into(),
        mean_notional_e18: 10,
    };
    let w = WorldView::default();
    let mut dir = |step: u64| {
        let plans = a.step(
            EngineCtx {
                ts: 0,
                step_idx: step,
            },
            &w,
        );
        match &plans[0].tx.action {
            Action::Custom(v) => v["zero_for_one"].as_bool().unwrap(),
            other => panic!("expected a custom action, got {other:?}"),
        }
    };
    assert!(dir(0));
    assert!(!dir(1));
    assert!(dir(2));
}
