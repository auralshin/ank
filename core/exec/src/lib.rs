use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

use ank_accounting::{Timestamp, UserId};
use ank_protocol::{Action, ExecOutcome, Protocol};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/Tx.d.ts")
)]
pub struct Tx {
    pub to: String, // protocol id (e.g., "aave-v3", "uniswap-v3")
    // Leave as `any` for TS; protocols parse it from JSON
    #[cfg_attr(feature = "ts-bindings", ts(type = "any"))]
    pub action: Action,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/TxBundle.d.ts")
)]
pub struct TxBundle {
    pub txs: Vec<Tx>,
}

pub fn execute_bundle(
    protocols: &mut IndexMap<String, Box<dyn Protocol>>,
    ts: Timestamp,
    user: UserId,
    bundle: &TxBundle,
) -> Result<Vec<ExecOutcome>> {
    let mut outcomes = Vec::with_capacity(bundle.txs.len());
    for tx in &bundle.txs {
        let p = protocols
            .get_mut(&tx.to)
            .ok_or_else(|| anyhow::anyhow!("unknown protocol target {}", tx.to))?;
        let out = p.execute(ts, user, tx.action.clone())?;
        outcomes.push(out);
    }
    Ok(outcomes)
}
