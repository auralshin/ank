use ank_accounting::TokenId;
use ank_exec::{Tx, TxBundle};
use ank_protocol::Action;
use ank_strategy_sdk::{Strategy, StrategyCtx};
use serde_json::json;

pub struct PingPong;
impl Strategy for PingPong {
    fn on_step(&mut self, ctx: StrategyCtx) -> Vec<TxBundle> {
        if ctx.step_idx % 3 == 0 {
            vec![TxBundle {
                txs: vec![
                    Tx {
                        to: "aave-v3".to_string(),
                        action: Action::Noop,
                    },
                    Tx {
                        to: "uniswap-v4".to_string(),
                        action: Action::Noop,
                    },
                ],
            }]
        } else {
            vec![]
        }
    }
}

pub struct AaveLoopOnce {
    token: TokenId,
    dep: u128,
    borrow: u128,
}
impl AaveLoopOnce {
    pub fn new(token: TokenId, dep: u128, borrow: u128) -> Self {
        Self { token, dep, borrow }
    }
}
impl Strategy for AaveLoopOnce {
    fn on_step(&mut self, ctx: StrategyCtx) -> Vec<TxBundle> {
        if ctx.step_idx == 0 {
            vec![TxBundle {
                txs: vec![Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(
                        json!({"kind":"deposit","token": self.token.0, "amount": self.dep.to_string()}),
                    ),
                }],
            }]
        } else if ctx.step_idx == 1 {
            vec![TxBundle {
                txs: vec![Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(
                        json!({"kind":"borrow","token": self.token.0, "amount": self.borrow.to_string()}),
                    ),
                }],
            }]
        } else {
            vec![]
        }
    }
}

pub struct UniOnce {
    t0: TokenId,
    t1: TokenId,
    add0: u128,
    add1: u128,
    swap_in: u128,
}
impl UniOnce {
    pub fn new(t0: TokenId, t1: TokenId, add0: u128, add1: u128, swap_in: u128) -> Self {
        Self {
            t0,
            t1,
            add0,
            add1,
            swap_in,
        }
    }
}
impl Strategy for UniOnce {
    fn on_step(&mut self, ctx: StrategyCtx) -> Vec<TxBundle> {
        if ctx.step_idx == 0 {
            vec![TxBundle {
                txs: vec![Tx {
                    to: "uniswap-v4".into(),
                    action: Action::Custom(
                        json!({"kind":"add_liquidity","token0": self.t0.0, "token1": self.t1.0,
                                                   "amount0": self.add0.to_string(), "amount1": self.add1.to_string()}),
                    ),
                }],
            }]
        } else if ctx.step_idx == 2 {
            vec![TxBundle {
                txs: vec![Tx {
                    to: "uniswap-v4".into(),
                    action: Action::Custom(json!({"kind":"swap_exact_in","token_in": self.t0.0,
                                                   "amount_in": self.swap_in.to_string(), "min_out": "1"})),
                }],
            }]
        } else {
            vec![]
        }
    }
}
