//! Behavioural tests for the engine tick loop and fee accounting.

use ank_accounting::{Balances, BalancesDelta, Timestamp, TokenId, UserId};
use ank_engine::{Engine, EngineCtx};
use ank_exec::{Tx, TxBundle};
use ank_protocol::{Action, ExecOutcome, Protocol};
use anyhow::Result;
use indexmap::IndexMap;

const GAS_TOKEN: TokenId = TokenId(0);
const PAYOUT_TOKEN: TokenId = TokenId(1);
const USER: UserId = 1;

/// Credits `payout` of token 1 per call, burns a fixed `gas`, and can be told to
/// fail so best-effort behaviour is observable.
struct MockProtocol {
    payout: i128,
    gas: u64,
    fail: bool,
    ticks: u64,
    calls: u64,
}

impl MockProtocol {
    fn new(payout: i128, gas: u64) -> Self {
        Self {
            payout,
            gas,
            fail: false,
            ticks: 0,
            calls: 0,
        }
    }
    fn failing() -> Self {
        Self {
            payout: 0,
            gas: 0,
            fail: true,
            ticks: 0,
            calls: 0,
        }
    }
}

impl Protocol for MockProtocol {
    fn id(&self) -> &'static str {
        "mock"
    }

    fn execute(&mut self, _ts: Timestamp, _user: UserId, _action: Action) -> Result<ExecOutcome> {
        self.calls += 1;
        if self.fail {
            anyhow::bail!("mock protocol rejected the action");
        }
        let mut delta = BalancesDelta::default();
        delta.0.insert(PAYOUT_TOKEN, self.payout);
        Ok(ExecOutcome {
            delta,
            gas_used: self.gas.into(),
            events: vec![],
        })
    }

    fn on_tick(&mut self, _ts: Timestamp) -> Result<()> {
        self.ticks += 1;
        Ok(())
    }

    fn view_market(&self) -> serde_json::Value {
        serde_json::json!({ "ticks": self.ticks })
    }
}

fn engine_with(p: MockProtocol, start_ts: Timestamp) -> Engine {
    let mut protocols: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    protocols.insert("mock".into(), Box::new(p));
    Engine::new(protocols, start_ts)
}

fn tx(gas_limit: Option<u64>) -> Tx {
    Tx {
        to: "mock".into(),
        action: Action::Noop,
        gas_limit,
    }
}

fn bundle(n: usize, gas_limit: Option<u64>) -> TxBundle {
    TxBundle {
        txs: (0..n).map(|_| tx(gas_limit)).collect(),
    }
}

// ------------------------------------------------------------- tick lifecycle

#[test]
fn tick_advances_timestamp_and_step() {
    let mut e = engine_with(MockProtocol::new(0, 0), 1_000);
    assert_eq!(e.ts, 1_000);
    assert_eq!(e.step_idx, 0);

    e.tick(USER, |_, _, _| vec![]).unwrap();
    assert_eq!(e.ts, 1_001);
    assert_eq!(e.step_idx, 1);

    e.tick(USER, |_, _, _| vec![]).unwrap();
    assert_eq!(e.ts, 1_002);
    assert_eq!(e.step_idx, 2);
    assert_eq!(e.metrics.steps, 2);
}

#[test]
fn planner_sees_the_current_context() {
    let mut e = engine_with(MockProtocol::new(0, 0), 500);
    let mut seen: Vec<EngineCtx> = vec![];
    for _ in 0..3 {
        e.tick(USER, |ctx, _, _| {
            seen.push(ctx);
            vec![]
        })
        .unwrap();
    }
    assert_eq!(
        seen.iter().map(|c| c.ts).collect::<Vec<_>>(),
        vec![500, 501, 502]
    );
    assert_eq!(
        seen.iter().map(|c| c.step_idx).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
}

#[test]
fn on_tick_runs_once_per_tick_before_planning() {
    let mut e = engine_with(MockProtocol::new(0, 0), 0);
    for _ in 0..4 {
        e.tick(USER, |_, _, _| vec![]).unwrap();
    }
    let view = e.protocols["mock"].view_market();
    assert_eq!(view["ticks"], 4);
}

#[test]
fn outcome_deltas_reach_the_wallet() {
    let mut e = engine_with(MockProtocol::new(7, 0), 0);
    e.tick_with_bundles(USER, vec![bundle(3, None)]).unwrap();
    assert_eq!(e.balances(USER).get(PAYOUT_TOKEN), 21);
    assert_eq!(e.metrics.txs_executed, 3);
    assert_eq!(e.metrics.bundles_submitted, 1);
}

#[test]
fn negative_delta_saturates_at_zero_rather_than_wrapping() {
    let mut e = engine_with(MockProtocol::new(-100, 0), 0);
    e.balances_mut(USER).set(PAYOUT_TOKEN, 10);
    e.tick_with_bundles(USER, vec![bundle(1, None)]).unwrap();
    assert_eq!(e.balances(USER).get(PAYOUT_TOKEN), 0);
}

// ------------------------------------------------------------- best effort

#[test]
fn a_failing_tx_does_not_abort_the_rest_of_the_run() {
    let mut e = engine_with(MockProtocol::failing(), 0);
    // Should not return Err; the bundle is best-effort.
    let outs = e.tick_with_bundles(USER, vec![bundle(3, None)]).unwrap();
    assert_eq!(outs[0].len(), 0, "no tx should have succeeded");
    assert_eq!(e.metrics.txs_executed, 0);
    // A protocol revert is not a gas shortfall and must not be counted as one.
    assert_eq!(e.metrics.txs_rejected_gas, 0);
    assert_eq!(e.metrics.txs_failed, 3);
    // Engine state still advances.
    assert_eq!(e.ts, 1);
}

#[test]
fn multi_user_tick_keeps_balances_separate() {
    let mut e = engine_with(MockProtocol::new(5, 0), 0);
    e.tick_multi(vec![(1, vec![bundle(1, None)]), (2, vec![bundle(2, None)])])
        .unwrap();
    assert_eq!(e.balances(1).get(PAYOUT_TOKEN), 5);
    assert_eq!(e.balances(2).get(PAYOUT_TOKEN), 10);
    assert_eq!(e.ts, 1, "one shared timestamp for the whole tick");
}

// ------------------------------------------------------------------- fees

#[cfg(feature = "fees")]
mod fees {
    use super::*;
    use ank_engine::{FeesConfig, GasPricePolicy, OnShortfall};

    const GWEI: u128 = 1_000_000_000;

    fn fees_cfg(gwei: u64, on_shortfall: OnShortfall) -> FeesConfig {
        FeesConfig {
            gas_token: GAS_TOKEN,
            price: GasPricePolicy::FixedGwei(gwei),
            on_shortfall,
        }
    }

    #[test]
    fn post_charge_deducts_gas_used_when_no_limit_given() {
        let mut e = engine_with(MockProtocol::new(0, 21_000), 0);
        e.set_fees(Some(fees_cfg(10, OnShortfall::ChargeWhatIsAvailable)));
        e.balances_mut(USER).set(GAS_TOKEN, 10u128.pow(18));

        e.tick_with_bundles(USER, vec![bundle(1, None)]).unwrap();

        let expected_fee = 21_000u128 * 10 * GWEI;
        assert_eq!(
            e.balances(USER).get(GAS_TOKEN),
            10u128.pow(18) - expected_fee
        );
    }

    #[test]
    fn precharge_refunds_the_unused_gas() {
        // Limit is 50k but the protocol only uses 21k; the difference comes back.
        let mut e = engine_with(MockProtocol::new(0, 21_000), 0);
        e.set_fees(Some(fees_cfg(10, OnShortfall::ChargeWhatIsAvailable)));
        e.balances_mut(USER).set(GAS_TOKEN, 10u128.pow(18));

        e.tick_with_bundles(USER, vec![bundle(1, Some(50_000))])
            .unwrap();

        let expected_fee = 21_000u128 * 10 * GWEI;
        assert_eq!(
            e.balances(USER).get(GAS_TOKEN),
            10u128.pow(18) - expected_fee,
            "only gas actually used should be charged"
        );
    }

    #[test]
    fn precharge_rejects_when_the_wallet_cannot_cover_the_limit() {
        let mut e = engine_with(MockProtocol::new(9, 21_000), 0);
        e.set_fees(Some(fees_cfg(10, OnShortfall::RejectTx)));
        e.balances_mut(USER).set(GAS_TOKEN, 1); // nowhere near enough

        let outs = e
            .tick_with_bundles(USER, vec![bundle(1, Some(50_000))])
            .unwrap();

        assert_eq!(outs[0].len(), 0, "tx must not execute");
        assert_eq!(e.metrics.txs_rejected_gas, 1);
        assert_eq!(
            e.balances(USER).get(PAYOUT_TOKEN),
            0,
            "rejected tx must not credit the payout"
        );
    }

    #[test]
    fn zero_gas_price_costs_nothing() {
        let mut e = engine_with(MockProtocol::new(0, 21_000), 0);
        e.set_fees(Some(fees_cfg(0, OnShortfall::RejectTx)));
        e.balances_mut(USER).set(GAS_TOKEN, 1_000);

        e.tick_with_bundles(USER, vec![bundle(1, Some(50_000))])
            .unwrap();
        assert_eq!(e.balances(USER).get(GAS_TOKEN), 1_000);
    }

    #[test]
    fn gas_price_callback_is_evaluated_per_timestamp() {
        use std::sync::Arc;
        let mut e = engine_with(MockProtocol::new(0, 1_000), 100);
        e.set_fees(Some(FeesConfig {
            gas_token: GAS_TOKEN,
            // Price rises with time, so a later tick costs strictly more.
            price: GasPricePolicy::Callback(Arc::new(|ts: Timestamp| ts)),
            on_shortfall: OnShortfall::ChargeWhatIsAvailable,
        }));
        e.balances_mut(USER).set(GAS_TOKEN, 10u128.pow(18));

        let start = e.balances(USER).get(GAS_TOKEN);
        e.tick_with_bundles(USER, vec![bundle(1, None)]).unwrap();
        let after_first = e.balances(USER).get(GAS_TOKEN);
        e.tick_with_bundles(USER, vec![bundle(1, None)]).unwrap();
        let after_second = e.balances(USER).get(GAS_TOKEN);

        let first_cost = start - after_first;
        let second_cost = after_first - after_second;
        assert_eq!(first_cost, 1_000 * 100 * GWEI);
        assert_eq!(second_cost, 1_000 * 101 * GWEI);
    }

    #[test]
    fn an_uncovered_charge_stops_at_zero_and_is_recorded() {
        // Balances are unsigned, so the charge cannot go negative. The
        // shortfall is reported rather than silently absorbed.
        let mut e = engine_with(MockProtocol::new(0, 21_000), 0);
        e.set_fees(Some(fees_cfg(
            1_000_000,
            OnShortfall::ChargeWhatIsAvailable,
        )));
        e.balances_mut(USER).set(GAS_TOKEN, 5);

        e.tick_with_bundles(USER, vec![bundle(1, None)]).unwrap();
        assert_eq!(e.balances(USER).get(GAS_TOKEN), 0);
        assert!(
            e.metrics.unpaid_gas_e18 > 0,
            "the uncovered gas should be recorded, not lost"
        );
    }

    #[test]
    fn a_fully_covered_charge_records_no_shortfall() {
        let mut e = engine_with(MockProtocol::new(0, 21_000), 0);
        e.set_fees(Some(fees_cfg(10, OnShortfall::ChargeWhatIsAvailable)));
        e.balances_mut(USER).set(GAS_TOKEN, 10u128.pow(18));

        e.tick_with_bundles(USER, vec![bundle(1, None)]).unwrap();
        assert_eq!(e.metrics.unpaid_gas_e18, 0);
    }
}

// --------------------------------------------------------------- balances

#[test]
fn balances_helpers_agree() {
    let mut e = engine_with(MockProtocol::new(0, 0), 0);
    assert!(e.balances_ref(USER).is_none());
    e.balances_mut(USER).set(PAYOUT_TOKEN, 42);
    assert_eq!(e.balances(USER).get(PAYOUT_TOKEN), 42);
    assert_eq!(e.balances_ref(USER).unwrap().get(PAYOUT_TOKEN), 42);
    // Unknown users read as an empty wallet rather than panicking.
    let empty: Balances = e.balances(999);
    assert_eq!(empty.get(PAYOUT_TOKEN), 0);
}
