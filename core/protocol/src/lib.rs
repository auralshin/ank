use anyhow::Result;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

use ank_accounting::{BalancesDelta, Timestamp, UserId};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/Action.d.ts")
)]
pub enum Action {
    Noop,
    // serde_json::Value → TS any
    Custom(#[cfg_attr(feature = "ts-bindings", ts(type = "any"))] serde_json::Value),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/Event.d.ts")
)]
pub enum Event {
    Info(String),
    Custom(#[cfg_attr(feature = "ts-bindings", ts(type = "any"))] serde_json::Value),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/ExecOutcome.d.ts")
)]
pub struct ExecOutcome {
    // BalancesDelta (map<TokenId, i128>) → Record<number, string>
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<number, string>"))]
    pub delta: BalancesDelta,
    pub gas_used: u64,
    pub events: Vec<Event>,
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
