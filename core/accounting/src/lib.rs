use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

pub type Timestamp = u64;
pub type UserId = u64;
pub type Amount = u128;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TokenId(pub u32);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Balances(pub IndexMap<TokenId, Amount>);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BalancesDelta(pub IndexMap<TokenId, i128>);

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
