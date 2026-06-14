//! Behavioural tests for chain-event routing and routed-CSV I/O.

use ank_accounting::{Timestamp, UserId};
use ank_protocol::{Action, ExecOutcome, Protocol};
use ank_replay::{
    apply_rows_at_ts, apply_to_registry, dump_routed_csv, load_routed_csv, to_routed_csv_rows,
    ChainEvent, EventIngestor, RoutedCsvRow,
};
use anyhow::Result;
use indexmap::IndexMap;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

type Seen = Arc<Mutex<Vec<(Timestamp, Option<String>, serde_json::Value)>>>;

/// Records every `apply_historical` call so routing can be asserted.
struct Sink {
    id: &'static str,
    seen: Seen,
}

impl Sink {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            seen: Default::default(),
        }
    }
}

impl Protocol for Sink {
    fn id(&self) -> &'static str {
        self.id
    }
    fn execute(&mut self, _t: Timestamp, _u: UserId, _a: Action) -> Result<ExecOutcome> {
        Ok(ExecOutcome::default())
    }
    fn apply_historical(
        &mut self,
        ts: Timestamp,
        hint: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        self.seen.lock().unwrap().push((ts, hint, payload));
        Ok(())
    }
}

fn ev(ts: u64, hint: Option<&str>, payload: serde_json::Value) -> ChainEvent {
    ChainEvent {
        ts,
        market_hint: hint.map(str::to_string),
        payload,
    }
}

fn registry(sinks: Vec<&Sink>) -> IndexMap<String, Box<dyn Protocol>> {
    let mut m: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    for s in sinks {
        m.insert(
            s.id.to_string(),
            Box::new(Sink {
                id: s.id,
                seen: s.seen.clone(),
            }),
        );
    }
    m
}

// ------------------------------------------------------------------ routing

#[test]
fn events_reach_the_protocol_named_by_their_target() {
    let a = Sink::new("aave-v3");
    let b = Sink::new("lido");
    let mut reg = registry(vec![&a, &b]);

    let events = vec![
        (
            "aave-v3".to_string(),
            ev(1, None, serde_json::json!({"n": 1})),
        ),
        ("lido".to_string(), ev(2, None, serde_json::json!({"n": 2}))),
        (
            "aave-v3".to_string(),
            ev(3, None, serde_json::json!({"n": 3})),
        ),
    ];
    apply_to_registry(&mut reg, &events).unwrap();

    assert_eq!(a.seen.lock().unwrap().len(), 2);
    assert_eq!(b.seen.lock().unwrap().len(), 1);
    assert_eq!(b.seen.lock().unwrap()[0].0, 2);
}

#[test]
fn an_unknown_target_is_an_error() {
    let a = Sink::new("aave-v3");
    let mut reg = registry(vec![&a]);
    let events = vec![("ghost".to_string(), ev(1, None, serde_json::json!({})))];
    let err = apply_to_registry(&mut reg, &events).unwrap_err();
    assert!(
        err.to_string().contains("unknown protocol target"),
        "got: {err}"
    );
}

#[test]
fn market_hint_and_payload_are_passed_through_untouched() {
    let a = Sink::new("uni");
    let mut reg = registry(vec![&a]);
    let payload = serde_json::json!({"kind": "swap", "amount": "123"});
    let events = vec![(
        "uni".to_string(),
        ev(7, Some("WETH/USDC:500"), payload.clone()),
    )];
    apply_to_registry(&mut reg, &events).unwrap();

    let seen = a.seen.lock().unwrap();
    assert_eq!(seen[0].0, 7);
    assert_eq!(seen[0].1.as_deref(), Some("WETH/USDC:500"));
    assert_eq!(seen[0].2, payload);
}

#[test]
fn the_ingestor_forwards_a_single_event() {
    let mut s = Sink::new("solo");
    EventIngestor::apply(&mut s, ev(11, Some("hint"), serde_json::json!({"x": 1}))).unwrap();
    let seen = s.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, 11);
}

// ------------------------------------------------------- per-timestamp frames

#[test]
fn apply_rows_at_ts_selects_only_exact_matches() {
    let a = Sink::new("p");
    let mut reg = registry(vec![&a]);
    let events = vec![
        ("p".to_string(), ev(100, None, serde_json::json!({"n": 1}))),
        ("p".to_string(), ev(200, None, serde_json::json!({"n": 2}))),
        ("p".to_string(), ev(100, None, serde_json::json!({"n": 3}))),
    ];

    apply_rows_at_ts(&mut reg, &events, 100).unwrap();
    let seen = a.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "both ts=100 rows apply");
    assert!(seen.iter().all(|(t, _, _)| *t == 100));
}

#[test]
fn a_timestamp_with_no_events_is_a_silent_no_op() {
    // Matching is exact, so a tick clock that never lands on an event timestamp
    // will replay nothing at all — worth knowing when driving the engine.
    let a = Sink::new("p");
    let mut reg = registry(vec![&a]);
    let events = vec![("p".to_string(), ev(100, None, serde_json::json!({})))];

    apply_rows_at_ts(&mut reg, &events, 101).unwrap();
    assert_eq!(a.seen.lock().unwrap().len(), 0);
}

#[test]
fn an_unknown_target_in_a_matching_frame_still_errors() {
    let a = Sink::new("p");
    let mut reg = registry(vec![&a]);
    let events = vec![("ghost".to_string(), ev(100, None, serde_json::json!({})))];
    assert!(apply_rows_at_ts(&mut reg, &events, 100).is_err());
    // ...but a non-matching frame is never inspected.
    assert!(apply_rows_at_ts(&mut reg, &events, 999).is_ok());
}

// ------------------------------------------------------------------- csv i/o

#[test]
fn routed_csv_round_trips() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("events.csv");
    let path = path.to_str().unwrap();

    let events = vec![
        (
            "aave-v3".to_string(),
            ev(
                100,
                Some("WETH"),
                serde_json::json!({"kind": "set_price", "p": "1"}),
            ),
        ),
        (
            "lido".to_string(),
            ev(200, None, serde_json::json!({"kind": "rebase"})),
        ),
    ];

    dump_routed_csv(path, &to_routed_csv_rows(&events)).unwrap();
    let back = load_routed_csv(path).unwrap();

    assert_eq!(back.len(), 2);
    assert_eq!(back[0].0, "aave-v3");
    assert_eq!(back[0].1.ts, 100);
    assert_eq!(back[0].1.market_hint.as_deref(), Some("WETH"));
    assert_eq!(back[0].1.payload, events[0].1.payload);
    assert_eq!(back[1].0, "lido");
    assert_eq!(back[1].1.payload, events[1].1.payload);
}

#[test]
fn a_missing_hint_survives_the_round_trip_as_none() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("e.csv");
    let path = path.to_str().unwrap();

    let rows = vec![RoutedCsvRow {
        ts: 5,
        target: "p".into(),
        market_hint: None,
        payload_json: "{}".into(),
    }];
    dump_routed_csv(path, &rows).unwrap();
    let back = load_routed_csv(path).unwrap();
    assert_eq!(back[0].1.market_hint, None);
}

#[test]
fn malformed_payload_json_is_rejected() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("bad.csv");
    std::fs::write(&path, "ts,target,market_hint,payload_json\n1,p,,not-json\n").unwrap();
    assert!(load_routed_csv(path.to_str().unwrap()).is_err());
}

#[test]
fn a_missing_file_is_an_error_not_an_empty_list() {
    assert!(load_routed_csv("/nonexistent/path/to/events.csv").is_err());
}
