// strategy/sdk/src/lib.rs
use ank_accounting::{Timestamp, TokenId, UserId};
use ank_exec::TxBundle;

pub trait Strategy {
    fn on_step<'a>(&mut self, ctx: StrategyCtx<'a>) -> Vec<TxBundle>;
}

/// Read-only interface exposed to strategies.
/// Implemented by the engine-side bridge.
pub trait StrategyView {
    fn view_market(&self, protocol_id: &str) -> serde_json::Value;
    fn view_user(&self, protocol_id: &str, user: UserId) -> serde_json::Value;
    /// Wallet balance for the CURRENT user (units, not value) for a token
    fn wallet_units(&self, token: TokenId) -> u128;
}

pub struct StrategyCtx<'a> {
    pub ts: Timestamp,
    pub step_idx: u64,
    pub user: UserId,
    pub view: &'a dyn StrategyView,
}

impl<'a> StrategyCtx<'a> {
    pub fn new(ts: Timestamp, step_idx: u64, user: UserId, view: &'a dyn StrategyView) -> Self {
        Self {
            ts,
            step_idx,
            user,
            view,
        }
    }
    #[inline]
    pub fn view_market(&self, protocol_id: &str) -> serde_json::Value {
        self.view.view_market(protocol_id)
    }
    #[inline]
    pub fn view_user(&self, protocol_id: &str, user: UserId) -> serde_json::Value {
        self.view.view_user(protocol_id, user)
    }
    #[inline]
    pub fn wallet_units(&self, token: TokenId) -> u128 {
        self.view.wallet_units(token)
    }
}
