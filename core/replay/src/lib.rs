use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

use ank_accounting::Timestamp;
use ank_protocol::Protocol;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct ChainEvent {
    pub ts: Timestamp,
    pub market_hint: Option<String>,
    #[cfg_attr(feature = "ts-bindings", ts(type = "any"))]
    pub payload: serde_json::Value,
}

pub struct EventIngestor;
impl EventIngestor {
    pub fn apply<P: Protocol>(p: &mut P, ev: ChainEvent) -> Result<()> {
        p.apply_historical(ev.ts, ev.market_hint, ev.payload)
    }
}

/// Routed event (includes protocol target for registry routing)
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct RoutedCsvRow {
    pub ts: u64,
    pub target: String,
    #[serde(default)]
    pub market_hint: Option<String>,
    /// JSON string for payload, e.g. {"kind":"swap_exact_in", ...}
    pub payload_json: String,
}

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

pub fn apply_rows_at_ts(
    registry: &mut IndexMap<String, Box<dyn Protocol>>,
    events: &[(String, ChainEvent)],
    at_ts: u64,
) -> Result<()> {
    let frame: Vec<_> = events
        .iter()
        .cloned()
        .filter(|(_, ev)| ev.ts == at_ts)
        .collect();
    if frame.is_empty() {
        return Ok(());
    }
    apply_to_registry(registry, &frame)
}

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
