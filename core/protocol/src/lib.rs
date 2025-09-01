use anyhow::Result;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

use ank_accounting::{BalancesDelta, Timestamp, UserId};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum Action {
    Noop,
    // serde_json::Value → TS any
    Custom(#[cfg_attr(feature = "ts-bindings", ts(type = "any"))] serde_json::Value),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum Event {
    Info(String),
    Custom(#[cfg_attr(feature = "ts-bindings", ts(type = "any"))] serde_json::Value),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct ExecOutcome {
    // BalancesDelta (map<TokenId, i128>) → Record<number, string>
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<number, string>"))]
    pub delta: BalancesDelta,

    // serialize u64 as string for TS/JS
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    #[serde(serialize_with = "u64_to_string")]
    pub gas_used: u64,

    pub events: Vec<Event>,
}

fn u64_to_string<S>(x: &u64, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    s.serialize_str(&x.to_string())
}
pub trait Protocol: Send {
    fn id(&self) -> &'static str;
    fn execute(&mut self, ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome>;
    fn view_user(&self, _user: UserId) -> serde_json::Value {
        serde_json::json!({})
    }
    fn view_market(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    fn apply_historical(
        &mut self,
        _ts: Timestamp,
        _market_hint: Option<String>,
        _payload: serde_json::Value,
    ) -> Result<()> {
        Ok(())
    }
    fn on_tick(&mut self, _ts: Timestamp) -> Result<()> {
        Ok(())
    }
}
