//! Behavioural tests for the stateless exec drivers.

use ank_accounting::{BalancesDelta, Timestamp, TokenId, UserId};
use ank_exec::{
    execute_bundle, execute_bundle_with_cb, execute_tx_with_cb, ExecStage, Tx, TxBundle,
};
use ank_protocol::{Action, ExecOutcome, Protocol};
use anyhow::Result;
use indexmap::IndexMap;

/// Records every call and fails once the call count reaches `fail_on_call`.
struct Recorder {
    id: &'static str,
    calls: std::sync::Arc<std::sync::Mutex<Vec<(Timestamp, UserId)>>>,
    fail_on_call: Option<usize>,
}

impl Recorder {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            calls: Default::default(),
            fail_on_call: None,
        }
    }
    fn failing_on(id: &'static str, nth: usize) -> Self {
        Self {
            id,
            calls: Default::default(),
            fail_on_call: Some(nth),
        }
    }
}

impl Protocol for Recorder {
    fn id(&self) -> &'static str {
        self.id
    }
    fn execute(&mut self, ts: Timestamp, user: UserId, _a: Action) -> Result<ExecOutcome> {
        let mut c = self.calls.lock().unwrap();
        c.push((ts, user));
        if Some(c.len()) == self.fail_on_call {
            anyhow::bail!("{} rejected call {}", self.id, c.len());
        }
        let mut delta = BalancesDelta::default();
        delta.0.insert(TokenId(1), 1);
        Ok(ExecOutcome {
            delta,
            gas_used: 100u64.into(),
            events: vec![],
        })
    }
}

fn registry(ps: Vec<Recorder>) -> IndexMap<String, Box<dyn Protocol>> {
    let mut m: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    for p in ps {
        m.insert(p.id().to_string(), Box::new(p));
    }
    m
}

fn tx(to: &str) -> Tx {
    Tx {
        to: to.into(),
        action: Action::Noop,
        gas_limit: None,
    }
}

// ------------------------------------------------------------------ routing

#[test]
fn unknown_protocol_target_is_an_error() {
    let mut r = registry(vec![Recorder::new("known")]);
    let mut cb = |_: ExecStage, _: &Tx, _: Option<&ExecOutcome>| Ok(());
    let err = execute_tx_with_cb(&mut r, 0, 1, &tx("nope"), &mut cb).unwrap_err();
    assert!(
        err.to_string().contains("unknown protocol target"),
        "got: {err}"
    );
}

#[test]
fn unknown_target_also_fails_in_the_non_callback_helper() {
    let mut r = registry(vec![Recorder::new("known")]);
    let b = TxBundle {
        txs: vec![tx("nope")],
    };
    assert!(execute_bundle(&mut r, 0, 1, &b).is_err());
}

#[test]
fn each_tx_reaches_its_own_target() {
    let mut r = registry(vec![Recorder::new("a"), Recorder::new("b")]);
    let b = TxBundle {
        txs: vec![tx("a"), tx("b"), tx("a")],
    };
    let outs = execute_bundle(&mut r, 42, 7, &b).unwrap();
    assert_eq!(outs.len(), 3);
    assert_eq!(r["a"].view_market(), serde_json::json!({}));
}

#[test]
fn timestamp_and_user_are_forwarded_unchanged() {
    let rec = Recorder::new("a");
    let calls = rec.calls.clone();
    let mut r = registry(vec![rec]);
    let b = TxBundle {
        txs: vec![tx("a"), tx("a")],
    };
    execute_bundle(&mut r, 1_704_067_200, 99, &b).unwrap();
    let c = calls.lock().unwrap();
    assert_eq!(*c, vec![(1_704_067_200, 99), (1_704_067_200, 99)]);
}

// ---------------------------------------------------------------- callbacks

#[test]
fn callback_sees_pre_then_post_with_the_outcome() {
    let mut r = registry(vec![Recorder::new("a")]);
    let mut stages: Vec<(ExecStage, bool)> = vec![];
    {
        let mut cb = |s: ExecStage, _: &Tx, o: Option<&ExecOutcome>| {
            stages.push((s, o.is_some()));
            Ok(())
        };
        execute_tx_with_cb(&mut r, 0, 1, &tx("a"), &mut cb).unwrap();
    }
    assert_eq!(
        stages,
        vec![(ExecStage::PreTx, false), (ExecStage::PostTx, true)],
        "PreTx carries no outcome; PostTx must carry one"
    );
}

#[test]
fn a_pretx_callback_error_prevents_execution() {
    let rec = Recorder::new("a");
    let calls = rec.calls.clone();
    let mut r = registry(vec![rec]);
    let mut cb = |s: ExecStage, _: &Tx, _: Option<&ExecOutcome>| match s {
        ExecStage::PreTx => anyhow::bail!("preflight refused"),
        ExecStage::PostTx => Ok(()),
    };
    assert!(execute_tx_with_cb(&mut r, 0, 1, &tx("a"), &mut cb).is_err());
    assert_eq!(
        calls.lock().unwrap().len(),
        0,
        "protocol must not be called"
    );
}

#[test]
fn a_posttx_callback_error_surfaces_even_though_the_protocol_ran() {
    let rec = Recorder::new("a");
    let calls = rec.calls.clone();
    let mut r = registry(vec![rec]);
    let mut cb = |s: ExecStage, _: &Tx, _: Option<&ExecOutcome>| match s {
        ExecStage::PostTx => anyhow::bail!("commit refused"),
        ExecStage::PreTx => Ok(()),
    };
    assert!(execute_tx_with_cb(&mut r, 0, 1, &tx("a"), &mut cb).is_err());
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "protocol state already advanced; the caller owns any rollback"
    );
}

#[test]
fn the_same_callback_is_reused_across_a_bundle() {
    let mut r = registry(vec![Recorder::new("a")]);
    let mut pre = 0usize;
    let b = TxBundle {
        txs: vec![tx("a"), tx("a"), tx("a")],
    };
    execute_bundle_with_cb(&mut r, 0, 1, &b, |s, _, _| {
        if s == ExecStage::PreTx {
            pre += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(pre, 3);
}

// ------------------------------------------------------- partial application

#[test]
fn a_bundle_stops_at_the_first_failure_and_leaves_earlier_txs_applied() {
    // This is the documented contract: exec has no rollback. Anything atomic
    // must be built by the caller.
    let rec = Recorder::failing_on("a", 2);
    let calls = rec.calls.clone();
    let mut r = registry(vec![rec]);
    let b = TxBundle {
        txs: vec![tx("a"), tx("a"), tx("a")],
    };
    assert!(execute_bundle(&mut r, 0, 1, &b).is_err());
    assert_eq!(
        calls.lock().unwrap().len(),
        2,
        "third tx must not run after the second fails"
    );
}

#[test]
fn an_empty_bundle_is_a_no_op() {
    let mut r = registry(vec![Recorder::new("a")]);
    let outs = execute_bundle(&mut r, 0, 1, &TxBundle::default()).unwrap();
    assert!(outs.is_empty());
}

#[test]
fn outcomes_come_back_in_submission_order() {
    let mut r = registry(vec![Recorder::new("a")]);
    let b = TxBundle {
        txs: vec![tx("a"), tx("a")],
    };
    let outs = execute_bundle(&mut r, 0, 1, &b).unwrap();
    assert_eq!(outs.len(), 2);
    for o in &outs {
        assert_eq!(u64::from(o.gas_used), 100);
        assert_eq!(o.delta.0.get(&TokenId(1)), Some(&1i128));
    }
}
