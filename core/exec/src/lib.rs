use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_protocol::{Action, ExecOutcome, Protocol};
use ank_accounting::{Timestamp, UserId};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tx {
    pub to: String,       // protocol id (e.g., "aave-v3", "uniswap-v4")
    pub action: Action,   // protocol-specific action payload
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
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
        let p = protocols.get_mut(&tx.to)
            .ok_or_else(|| anyhow::anyhow!("unknown protocol target {}", tx.to))?;
        let out = p.execute(ts, user, tx.action.clone())?;
        outcomes.push(out);
    }
    Ok(outcomes)
}
