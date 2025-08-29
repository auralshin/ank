// apps/cli/src/strategy_bridge.rs
use ank_accounting::{Balances, TokenId, UserId};
use ank_protocol::Protocol;
use ank_strategy_sdk::StrategyView;
use indexmap::IndexMap;

pub struct EngineView<'a> {
    pub protocols: &'a IndexMap<String, Box<dyn Protocol>>,
    pub portfolios: &'a IndexMap<UserId, Balances>,
    pub user: UserId,
}

impl<'a> StrategyView for EngineView<'a> {
    fn view_market(&self, protocol_id: &str) -> serde_json::Value {
        self.protocols[protocol_id].view_market()
    }
    fn view_user(&self, protocol_id: &str, user: UserId) -> serde_json::Value {
        self.protocols[protocol_id].view_user(user)
    }
    fn wallet_units(&self, token: TokenId) -> u128 {
        self.portfolios
            .get(&self.user)
            .map(|b| b.get(token))
            .unwrap_or(0) as u128
    }
}
