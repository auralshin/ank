// strategy/examples/src/strategies.rs
use ank_accounting::{TokenId, UserId};
use ank_exec::{Tx, TxBundle};
use ank_protocol::Action;
use ank_strategy_sdk::{Strategy, StrategyCtx};
use serde_json::json;

/// ------------------- simple examples (yours) -------------------

pub struct PingPong;
impl Strategy for PingPong {
    fn on_step<'a>(&mut self, ctx: StrategyCtx<'a>) -> Vec<TxBundle> {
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
    fn on_step<'a>(&mut self, ctx: StrategyCtx<'a>) -> Vec<TxBundle> {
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
    fn on_step<'a>(&mut self, ctx: StrategyCtx<'a>) -> Vec<TxBundle> {
        if ctx.step_idx == 0 {
            vec![TxBundle {
                txs: vec![Tx {
                    to: "uniswap-v4".into(),
                    action: Action::Custom(json!({
                        "kind":"add_liquidity","token0": self.t0.0, "token1": self.t1.0,
                        "amount0": self.add0.to_string(), "amount1": self.add1.to_string()
                    })),
                }],
            }]
        } else if ctx.step_idx == 2 {
            vec![TxBundle {
                txs: vec![Tx {
                    to: "uniswap-v4".into(),
                    action: Action::Custom(json!({
                        "kind":"swap_exact_in","token_in": self.t0.0,
                        "amount_in": self.swap_in.to_string(), "min_out": "1"
                    })),
                }],
            }]
        } else {
            vec![]
        }
    }
}

/// ------------------- helpers for complex strategies -------------------

const WAD: u128 = 1_000_000_000_000_000_000u128;
const RAY: u128 = 1_000_000_000_000_000_000_000_000_000u128;

fn wad_mul(a: u128, b: u128) -> u128 {
    if a == 0 || b == 0 {
        0
    } else {
        a.saturating_mul(b) / WAD
    }
}
fn wad_div(a: u128, b: u128) -> u128 {
    if b == 0 {
        0
    } else {
        a.saturating_mul(WAD) / b
    }
}

fn j_u128(v: &serde_json::Value) -> u128 {
    match v {
        serde_json::Value::String(s) => s.parse::<u128>().unwrap_or(0),
        serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
        _ => 0,
    }
}

fn aave_price(mkt: &serde_json::Value, token: TokenId) -> u128 {
    mkt.get("reserves")
        .and_then(|r| r.get(&token.0.to_string()))
        .and_then(|rr| rr.get("price_e18"))
        .map(|v| j_u128(v))
        .unwrap_or(0)
}

fn aave_values(
    user: &serde_json::Value,
    mkt: &serde_json::Value,
) -> (
    u128, /*dep*/
    u128, /*debt*/
    u64,  /*ltv bp*/
    u64,  /*hf bp*/
) {
    let mut dep_val = 0u128;
    let mut debt_val = 0u128;
    let mut min_lt = 10_000u64;

    if let Some(res) = mkt.get("reserves").and_then(|v| v.as_object()) {
        for (k, r) in res {
            if let Some(lt) = r.get("liq_threshold_bps").and_then(|x| x.as_u64()) {
                if lt < min_lt {
                    min_lt = lt;
                }
            }
            let px = r.get("price_e18").map(|v| j_u128(v)).unwrap_or(0);
            if let Some(deps) = user.get("deposits").and_then(|v| v.as_object()) {
                if let Some(u) = deps.get(k) {
                    dep_val = dep_val.saturating_add(wad_mul(j_u128(u), px));
                }
            }
            if let Some(db) = user.get("debts").and_then(|v| v.as_object()) {
                if let Some(u) = db.get(k) {
                    debt_val = debt_val.saturating_add(wad_mul(j_u128(u), px));
                }
            }
        }
    }
    let ltv = if dep_val == 0 {
        0
    } else {
        (debt_val.saturating_mul(10_000) / dep_val) as u64
    };
    let hf = if debt_val == 0 || min_lt == 0 {
        u64::MAX
    } else {
        ((dep_val.saturating_mul(min_lt as u128) / 10_000).saturating_mul(10_000) / debt_val) as u64
    };
    (dep_val, debt_val, ltv, hf)
}

fn aave_allowed_withdraw_val(
    user: &serde_json::Value,
    mkt: &serde_json::Value,
    token: TokenId,
) -> u128 {
    let reserves = match mkt.get("reserves").and_then(|v| v.as_object()) {
        Some(r) => r,
        None => return 0,
    };
    let mut coll_adj = 0u128;
    let mut debt_val = 0u128;
    let mut lt_tok = 10_000u64;

    if let Some(deps) = user.get("deposits").and_then(|v| v.as_object()) {
        for (k, v) in deps {
            let u = j_u128(v);
            if let Some(r) = reserves.get(k) {
                let px = r.get("price_e18").map(|v| j_u128(v)).unwrap_or(0);
                let lt = r
                    .get("liq_threshold_bps")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(10_000);
                let val = wad_mul(u, px);
                coll_adj = coll_adj.saturating_add(val.saturating_mul(lt as u128) / 10_000);
            }
        }
    }
    if let Some(db) = user.get("debts").and_then(|v| v.as_object()) {
        for (k, v) in db {
            let u = j_u128(v);
            if let Some(r) = reserves.get(k) {
                let px = r.get("price_e18").map(|v| j_u128(v)).unwrap_or(0);
                let val = wad_mul(u, px);
                debt_val = debt_val.saturating_add(val);
            }
        }
    }
    if let Some(r) = reserves.get(&token.0.to_string()) {
        lt_tok = r
            .get("liq_threshold_bps")
            .and_then(|x| x.as_u64())
            .unwrap_or(10_000);
    }
    let allowed_adj = coll_adj.saturating_sub(debt_val);
    if allowed_adj == 0 || lt_tok == 0 {
        return 0;
    }
    allowed_adj.saturating_mul(10_000u128) / (lt_tok as u128)
}

/// ------------------- complex strategies -------------------

/// Aave + Lido leverage band controller with **mandatory unwind**
pub struct AaveLidoLeverageBand {
    pub token_eth: TokenId,    // 1
    pub token_wsteth: TokenId, // 3
    pub aave_id: &'static str, // "aave-v3"
    pub lido_id: &'static str, // "lido"
    pub initial_deposit_eth: u128,
    pub target_ltv_bps: u64,
    pub band_bps: u64,
}
impl AaveLidoLeverageBand {
    pub fn new(
        token_eth: TokenId,
        token_wsteth: TokenId,
        aave_id: &'static str,
        lido_id: &'static str,
        initial_deposit_eth: u128,
        target_ltv_bps: u64,
        band_bps: u64,
    ) -> Self {
        Self {
            token_eth,
            token_wsteth,
            aave_id,
            lido_id,
            initial_deposit_eth,
            target_ltv_bps,
            band_bps,
        }
    }
}
impl Strategy for AaveLidoLeverageBand {
    fn on_step<'a>(&mut self, ctx: StrategyCtx<'a>) -> Vec<TxBundle> {
        let mut txs = vec![];

        // Sync Aave wstETH price from Lido ER * ETH price
        let aave_mkt = ctx.view_market(self.aave_id);
        let lido_mkt = ctx.view_market(self.lido_id);
        let eth_px_e18 = aave_price(&aave_mkt, self.token_eth);
        let eray = j_u128(&lido_mkt["exchange_rate_ray"]).max(RAY);
        let exch_wad = eray / 1_000_000_000u128;
        let wst_px_e18 = wad_mul(eth_px_e18, exch_wad);
        if wst_px_e18 > 0 {
            txs.push(Tx { to: self.aave_id.into(),
                action: Action::Custom(json!({"kind":"set_price","token": self.token_wsteth.0, "price_e18": wst_px_e18.to_string()})) });
        }

        // Bootstrap stake
        if ctx.step_idx == 0 && self.initial_deposit_eth > 0 {
            txs.push(Tx {
                to: self.lido_id.into(),
                action: Action::Custom(
                    json!({"kind":"stake","amount": self.initial_deposit_eth.to_string()}),
                ),
            });
        }

        // Sweep wallet wstETH into Aave
        let wallet_wst = ctx.wallet_units(self.token_wsteth);
        if wallet_wst > 0 {
            txs.push(Tx { to: self.aave_id.into(),
                action: Action::Custom(json!({"kind":"deposit","token": self.token_wsteth.0, "amount": wallet_wst.to_string()})) });
        }

        // LTV control
        let aave_user = ctx.view_user(self.aave_id, ctx.user);
        let (dep_val, debt_val, ltv_bps, _hf) = aave_values(&aave_user, &aave_mkt);

        if dep_val > 0 {
            let low = self.target_ltv_bps.saturating_sub(self.band_bps);
            let high = self.target_ltv_bps.saturating_add(self.band_bps);
            let mid_debt_val = dep_val.saturating_mul(self.target_ltv_bps as u128) / 10_000;

            if ltv_bps < low {
                let need_val = mid_debt_val.saturating_sub(debt_val);
                if need_val > 0 && eth_px_e18 > 0 {
                    let need_eth = wad_div(need_val, eth_px_e18);
                    if need_eth > 0 {
                        txs.push(Tx { to: self.aave_id.into(),
                            action: Action::Custom(json!({"kind":"borrow","token": self.token_eth.0, "amount": need_eth.to_string()})) });
                        txs.push(Tx {
                            to: self.lido_id.into(),
                            action: Action::Custom(
                                json!({"kind":"stake","amount": need_eth.to_string()}),
                            ),
                        });
                    }
                }
            } else if ltv_bps > high {
                let repay_need_val = debt_val.saturating_sub(mid_debt_val);
                if repay_need_val > 0 && eth_px_e18 > 0 {
                    let repay_need_eth = wad_div(repay_need_val, eth_px_e18);

                    // repay with wallet ETH
                    let wallet_eth = ctx.wallet_units(self.token_eth);
                    let mut rep = wallet_eth.min(repay_need_eth);
                    if rep > 0 {
                        txs.push(Tx { to: self.aave_id.into(),
                            action: Action::Custom(json!({"kind":"repay","token": self.token_eth.0, "amount": rep.to_string()})) });
                    }

                    // if short: withdraw wstETH (HF-safe) -> unstake -> repay
                    if rep < repay_need_eth && wst_px_e18 > 0 {
                        let short_eth = repay_need_eth - rep;
                        let short_val = wad_mul(short_eth, eth_px_e18);

                        let allowed_val =
                            aave_allowed_withdraw_val(&aave_user, &aave_mkt, self.token_wsteth);
                        let withdraw_val = short_val.min(allowed_val);
                        if withdraw_val > 0 {
                            let mut shares = wad_div(withdraw_val, wst_px_e18);
                            let dep_wst = aave_user["deposits"][&self.token_wsteth.0.to_string()]
                                .as_str()
                                .and_then(|s| s.parse::<u128>().ok())
                                .unwrap_or(0);
                            if shares > dep_wst {
                                shares = dep_wst;
                            }

                            if shares > 0 {
                                txs.push(Tx { to: self.aave_id.into(),
                                    action: Action::Custom(json!({"kind":"withdraw","token": self.token_wsteth.0, "amount": shares.to_string()})) });
                                txs.push(Tx {
                                    to: self.lido_id.into(),
                                    action: Action::Custom(
                                        json!({"kind":"unstake","shares": shares.to_string()}),
                                    ),
                                });

                                let eth_from_unstake = shares.saturating_mul(eray) / RAY;
                                let more = (repay_need_eth - rep).min(eth_from_unstake);
                                if more > 0 {
                                    txs.push(Tx { to: self.aave_id.into(),
                                        action: Action::Custom(json!({"kind":"repay","token": self.token_eth.0, "amount": more.to_string()})) });
                                    rep += more;
                                }
                            }
                        }
                    }
                }
            }
        }

        vec![TxBundle { txs }]
    }
}

/// Supply Aave as collateral, borrow ETH, then **buy PT** on Pendle (wrap ETH→SY then swap SY→PT)
pub struct AaveSupplyBorrowBuyPt {
    pub aave_id: &'static str,
    pub pendle_id: &'static str,
    pub collateral_token: TokenId, // e.g., wstETH (3) or ETH (1)
    pub borrow_token: TokenId,     // e.g., ETH (1)
    pub initial_deposit_units: u128,
    pub initial_borrow_units: u128,
}
impl AaveSupplyBorrowBuyPt {
    pub fn new(
        aave_id: &'static str,
        pendle_id: &'static str,
        collateral_token: TokenId,
        borrow_token: TokenId,
        initial_deposit_units: u128,
        initial_borrow_units: u128,
    ) -> Self {
        Self {
            aave_id,
            pendle_id,
            collateral_token,
            borrow_token,
            initial_deposit_units,
            initial_borrow_units,
        }
    }
}
impl Strategy for AaveSupplyBorrowBuyPt {
    fn on_step<'a>(&mut self, ctx: StrategyCtx<'a>) -> Vec<TxBundle> {
        if ctx.step_idx == 0 {
            return vec![TxBundle {
                txs: vec![
                    Tx {
                        to: self.aave_id.into(),
                        action: Action::Custom(
                            json!({"kind":"deposit","token": self.collateral_token.0, "amount": self.initial_deposit_units.to_string()}),
                        ),
                    },
                    Tx {
                        to: self.aave_id.into(),
                        action: Action::Custom(
                            json!({"kind":"borrow","token": self.borrow_token.0, "amount": self.initial_borrow_units.to_string()}),
                        ),
                    },
                    Tx {
                        to: self.pendle_id.into(),
                        action: Action::Custom(
                            json!({"kind":"wrap_sy","amount_underlying": self.initial_borrow_units.to_string()}),
                        ),
                    },
                    Tx {
                        to: self.pendle_id.into(),
                        action: Action::Custom(
                            json!({"kind":"swap_exact_sy_for_pt","amount_in": self.initial_borrow_units.to_string(), "min_out":"1"}),
                        ),
                    },
                ],
            }];
        }
        vec![]
    }
}
