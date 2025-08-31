use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

pub type Timestamp = u64;
pub type UserId = u64;
pub type Amount = u128;

#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct __TsProbe {
    pub ok: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/TokenId.d.ts")
)]
#[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
pub struct TokenId(pub u32);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/Balances.d.ts")
)]
pub struct Balances(
    // Map<TokenId, u128> → Record<number, string> in TS
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<number, string>"))]
    pub  IndexMap<TokenId, Amount>,
);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/BalancesDelta.d.ts")
)]
pub struct BalancesDelta(
    // Map<TokenId, i128> → Record<number, string> in TS
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<number, string>"))]
    pub  IndexMap<TokenId, i128>,
);

impl Balances {
    pub fn get(&self, t: TokenId) -> Amount {
        *self.0.get(&t).unwrap_or(&0)
    }
    pub fn set(&mut self, t: TokenId, v: Amount) {
        self.0.insert(t, v);
    }
    pub fn apply_delta(&mut self, delta: &BalancesDelta) -> Result<()> {
        for (tok, d) in delta.0.iter() {
            let cur = self.get(*tok);
            if *d >= 0 {
                let add = *d as u128;
                let newv = cur.saturating_add(add);
                self.set(*tok, newv);
            } else {
                let sub = (-*d) as u128;
                let newv = cur.saturating_sub(sub);
                self.set(*tok, newv);
            }
        }
        Ok(())
    }
}
