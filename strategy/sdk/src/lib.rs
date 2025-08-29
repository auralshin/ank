use serde::{Deserialize, Serialize};
use ank_exec::TxBundle;
use ank_accounting::Timestamp;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct StrategyCtx {
    pub ts: Timestamp,
    pub step_idx: u64,
}

pub trait Strategy {
    fn on_step(&mut self, ctx: StrategyCtx) -> Vec<TxBundle>;
}

#[derive(Default)]
pub struct NoopStrategy;
impl Strategy for NoopStrategy {
    fn on_step(&mut self, _ctx: StrategyCtx) -> Vec<TxBundle> {
        vec![]
    }
}
