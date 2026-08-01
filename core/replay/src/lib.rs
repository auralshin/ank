#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Chain event ingestion and routing helpers.
//!
//! This module provides utilities to feed protocol implementations with
//! historical or exogenous events (e.g., chain logs, price updates).
//!
//! - [`ChainEvent`] — a single event payload at a timestamp
//! - [`EventIngestor`] — tiny helper to apply an event to a protocol
//! - [`RoutedCsvRow`] — CSV row format including a protocol `target`
//! - [`load_routed_csv`] / [`dump_routed_csv`] — I/O helpers
//! - [`apply_to_registry`] / [`apply_rows_at_ts`] — route events to a registry
//!
//! ## CSV format
//! The routed CSV uses **headers**: `ts,target,market_hint,payload_json`
//! - `ts: u64` (timestamp)
//! - `target: String` (protocol id; must exist in the registry)
//! - `market_hint: Option<String>` (optional, may be empty)
//! - `payload_json: String` (JSON-encoded payload, e.g. `{"kind":"swap_exact_in",...}`)
//!
//! ## Example
//! ```no_run
//! use indexmap::IndexMap;
//! use ank_protocol::Protocol;
//! use ank_replay::{load_routed_csv, apply_to_registry}; // adjust path
//!
//! let mut registry: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
//! // ... populate registry with protocol instances ...
//!
//! let events = load_routed_csv("events.csv")?; // Vec<(target, ChainEvent)>
//! apply_to_registry(&mut registry, &events)?;
//! # Ok::<(), anyhow::Error>(())
//! ```

use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

use ank_accounting::Timestamp;
use ank_protocol::Protocol;

/// A single chain/exogenous event delivered to a protocol.
///
/// The `payload` schema is protocol-specific and typically decoded inside
/// the protocol's [`Protocol::apply_historical`] implementation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct ChainEvent {
    /// Event timestamp.
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub ts: Timestamp,
    /// Optional market-routing hint (e.g., "WETH/USDC:500").
    pub market_hint: Option<String>,
    /// Opaque JSON payload (protocol-defined).
    #[cfg_attr(feature = "ts-bindings", ts(type = "any"))]
    pub payload: serde_json::Value,
}

/// Minimal helper to apply a [`ChainEvent`] to a protocol.
pub struct EventIngestor;

impl EventIngestor {
    /// Calls [`Protocol::apply_historical`] with the event fields.
    #[inline]
    pub fn apply<P: Protocol>(p: &mut P, ev: ChainEvent) -> Result<()> {
        p.apply_historical(ev.ts, ev.market_hint, ev.payload)
    }
}

/// Routed event row for CSV I/O, including the protocol `target`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct RoutedCsvRow {
    /// Timestamp.
    pub ts: u64,
    /// Destination protocol id (must match `Protocol::id()` of a registered instance).
    pub target: String,
    /// Optional market hint for the protocol.
    #[serde(default)]
    pub market_hint: Option<String>,
    /// JSON string payload (e.g., `{"kind":"swap_exact_in", ...}`).
    pub payload_json: String,
}

/// Load a routed CSV into a vector of `(target, ChainEvent)` pairs.
///
/// See module-level docs for the expected CSV headers and field types.
pub fn load_routed_csv(path: &str) -> Result<Vec<(String, ChainEvent)>> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_path(path)?;
    let mut out = Vec::new();
    for rec in rdr.deserialize::<RoutedCsvRow>() {
        let row = rec?;
        let payload: serde_json::Value = serde_json::from_str(&row.payload_json)?;
        out.push((
            row.target,
            ChainEvent {
                ts: row.ts,
                market_hint: row.market_hint,
                payload,
            },
        ));
    }
    Ok(out)
}

/// Apply a batch of routed events to a protocol registry.
///
/// Each `(target, ChainEvent)` is looked up by `target` in `registry` and
/// dispatched to [`Protocol::apply_historical`].
pub fn apply_to_registry(
    registry: &mut IndexMap<String, Box<dyn Protocol>>,
    events: &[(String, ChainEvent)],
) -> Result<()> {
    for (target, ev) in events.iter() {
        let p = registry
            .get_mut(target)
            .ok_or_else(|| anyhow::anyhow!("unknown protocol target {}", target))?;
        p.apply_historical(ev.ts, ev.market_hint.clone(), ev.payload.clone())?;
    }
    Ok(())
}

/// Apply only those events whose `ts` equals `at_ts`.
///
/// Useful for stepwise replays where you feed the registry per-tick/per-block.
pub fn apply_rows_at_ts(
    registry: &mut IndexMap<String, Box<dyn Protocol>>,
    events: &[(String, ChainEvent)],
    at_ts: u64,
) -> Result<()> {
    let frame: Vec<_> = events
        .iter()
        .filter(|&(_, ev)| ev.ts == at_ts)
        .cloned()
        .collect();
    if frame.is_empty() {
        return Ok(());
    }
    apply_to_registry(registry, &frame)
}

/// Write routed CSV rows to a file (with headers).
pub fn dump_routed_csv(path: &str, rows: &[RoutedCsvRow]) -> Result<()> {
    let mut w = csv::WriterBuilder::new()
        .has_headers(true)
        .from_path(path)?;
    for r in rows {
        w.serialize(r)?;
    }
    w.flush()?;
    Ok(())
}

/// Convert `(target, ChainEvent)` pairs to CSV rows (stringifying payloads).
pub fn to_routed_csv_rows(events: &[(String, ChainEvent)]) -> Vec<RoutedCsvRow> {
    events
        .iter()
        .map(|(target, ev)| RoutedCsvRow {
            ts: ev.ts,
            target: target.clone(),
            market_hint: ev.market_hint.clone(),
            payload_json: ev.payload.to_string(),
        })
        .collect()
}
