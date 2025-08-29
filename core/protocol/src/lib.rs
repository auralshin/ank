use anyhow::Result;
use serde::{Deserialize, Serialize};

use ank_accounting::{BalancesDelta, Timestamp, UserId};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Noop,
    Custom(serde_json::Value),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    Info(String),
    Custom(serde_json::Value),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExecOutcome {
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
