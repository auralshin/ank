use ank_accounting::TokenId;
use ank_engine::Engine;
use ank_exec::Tx;
use ank_risk::compute_aave_values_from_views;
use anyhow::Result;
use serde_json::json;

use super::Strategy;
use crate::aave_utils::{aave_px_e18, pct_bps, div_up, mk_tx};
use crate::types::*;

fn resolve_aave_id(aave_id: &Option<String>) -> String {
    aave_id.clone().unwrap_or_else(|| "aave-v3".to_string())
}

fn resolve_lido_id(lido_id: &Option<String>) -> String {
    lido_id.clone().unwrap_or_else(|| "lido".to_string())
}

// Strategy implementations

pub struct AaveSupplyOnlyStrategy {
    config: StrategyConfig,
}

impl AaveSupplyOnlyStrategy {
    pub fn new(config: StrategyConfig) -> Self {
        Self { config }
    }
}

impl Strategy for AaveSupplyOnlyStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        _req: &BacktestRequest,
        is_first_tick: bool,
        _ts: u64,
        _last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let StrategyConfig::AaveSupplyOnly {
            aave_id,
            token,
            deposit_units_e18,
        } = &self.config
        {
            if is_first_tick {
                let aave = resolve_aave_id(aave_id);
                return Ok(vec![mk_tx(
                    aave,
                    json!({"kind":"deposit","token": *token, "amount": deposit_units_e18}),
                )]);
            }
        }
        Ok(vec![])
    }
}

pub struct AaveSupplyBorrowOnceStrategy {
    config: StrategyConfig,
}

impl AaveSupplyBorrowOnceStrategy {
    pub fn new(config: StrategyConfig) -> Self {
        Self { config }
    }
}

impl Strategy for AaveSupplyBorrowOnceStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        _req: &BacktestRequest,
        is_first_tick: bool,
        _ts: u64,
        _last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let StrategyConfig::AaveSupplyBorrowOnce {
            aave_id,
            collateral_token,
            borrow_token,
            deposit_units_e18,
            borrow_units_e18,
        } = &self.config
        {
            if is_first_tick {
                let aave = resolve_aave_id(aave_id);
                return Ok(vec![
                    mk_tx(
                        aave.clone(),
                        json!({"kind":"deposit","token": *collateral_token, "amount": deposit_units_e18}),
                    ),
                    mk_tx(
                        aave,
                        json!({"kind":"borrow","token": *borrow_token, "amount": borrow_units_e18}),
                    ),
                ]);
            }
        }
        Ok(vec![])
    }
}

pub struct LidoStakeWrapSupplyStrategy {
    config: StrategyConfig,
}

impl LidoStakeWrapSupplyStrategy {
    pub fn new(config: StrategyConfig) -> Self {
        Self { config }
    }
}

impl Strategy for LidoStakeWrapSupplyStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        _req: &BacktestRequest,
        is_first_tick: bool,
        _ts: u64,
        _last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let StrategyConfig::LidoStakeWrapSupply {
            lido_id,
            aave_id,
            stake_units_e18,
            wsteth_token,
        } = &self.config
        {
            if is_first_tick {
                let lido = resolve_lido_id(lido_id);
                let aave = resolve_aave_id(aave_id);
                return Ok(vec![
                    mk_tx(
                        lido.clone(),
                        json!({"kind":"stake","amount": stake_units_e18}),
                    ),
                    mk_tx(lido, json!({"kind":"wrap","amount": stake_units_e18})),
                    mk_tx(
                        aave,
                        json!({"kind":"deposit","token": *wsteth_token, "amount": stake_units_e18}),
                    ),
                ]);
            }
        }
        Ok(vec![])
    }
}

pub struct AaveLeverageBandStrategy {
    config: StrategyConfig,
}

impl AaveLeverageBandStrategy {
    pub fn new(config: StrategyConfig) -> Self {
        Self { config }
    }
}

impl Strategy for AaveLeverageBandStrategy {
    fn execute_tick(
        &mut self,
        engine: &Engine,
        req: &BacktestRequest,
        is_first_tick: bool,
        ts: u64,
        last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let StrategyConfig::AaveLeverageBand {
            aave_id,
            uniswap_id: _, // intentionally unused
            collateral_token,
            debt_token,
            target_ltv_bps,
            band_bps,
            cooldown_secs,
            mode,
        } = &self.config
        {
            let aave = resolve_aave_id(aave_id);
            let mut txs: Vec<Tx> = Vec::new();

            if is_first_tick {
                // Deposit *actual* wallet balance of collateral (robust to missing field in req)
                let wallet_coll = engine
                    .portfolios
                    .get(&req.user)
                    .map(|b| b.get(TokenId(*collateral_token)))
                    .unwrap_or(0);
                print!("{wallet_coll}");
                anyhow::ensure!(
                    wallet_coll > 0,
                    "No collateral (token {}) found in wallet at t=0",
                    collateral_token
                );
                txs.push(mk_tx(aave, json!({"kind":"deposit","token": *collateral_token, "amount": wallet_coll.to_string()})));
                let balance = engine
                    .portfolios
                    .get(&req.user)
                    .map(|b| b.get(TokenId(*collateral_token)))
                    .unwrap_or(0);
                println!(" after deposit, balance: {balance}");
            } else if let Some(aave_p) = engine.protocols.get(&aave) {
                let user_v = aave_p.view_user(req.user);
                print!("{:?}", user_v);
                let mkt_v = aave_p.view_market();
                print!("{:?}", mkt_v);
                let (dep_val, debt_val, ltv_bps_now, _hf) =
                    compute_aave_values_from_views(&user_v, &mkt_v);
                print!("dep_val: {dep_val}, debt_val: {debt_val}, ltv_bps_now: {ltv_bps_now}");

                if dep_val > 0 {
                    let can_rebalance = last_rebalance_ts
                        .map(|last| ts >= last + *cooldown_secs)
                        .unwrap_or(true);

                    let lo = target_ltv_bps.saturating_sub(*band_bps);
                    let hi = target_ltv_bps.saturating_add(*band_bps);

                    let coll_px = aave_px_e18(&engine, &aave, *collateral_token).unwrap_or(0);
                    let debt_px = aave_px_e18(&engine, &aave, *debt_token).unwrap_or(0);

                    if can_rebalance && coll_px > 0 && debt_px > 0 {
                        let target_debt_val = pct_bps(dep_val, *target_ltv_bps);

                        if (ltv_bps_now as u64) < lo {
                            // Need to lever up: borrow debt token, then swap to collateral and deposit
                            let need_val = target_debt_val.saturating_sub(debt_val);
                            if need_val > 0 {
                                let borrow_units = div_up(need_val, debt_px);
                                if borrow_units > 0 {
                                    // Execute borrow first
                                    txs.push(mk_tx(aave.clone(), json!({"kind":"borrow","token": *debt_token, "amount": borrow_units.to_string()})));

                                    // For short_via_swap, we'll handle the swap after borrow executes
                                    // For same_asset_long, deposit the borrowed amount directly
                                    match mode {
                                        LeverageMode::LoopSameAssetLong => {
                                            txs.push(mk_tx(aave, json!({"kind":"deposit","token": *collateral_token, "amount": borrow_units.to_string()})));
                                        }
                                        LeverageMode::ShortViaSwap => {
                                            // Don't do the swap here - it will be handled in the main backtest loop
                                            // because we need the borrow to execute first and swap requires mutable engine access
                                        }
                                    }
                                    *last_rebalance_ts = Some(ts);
                                }
                            }
                        } else if (ltv_bps_now as u64) > hi {
                            // Need to de-lever: repay using wallet and/or withdraw+swap+repay
                            let excess_val = debt_val.saturating_sub(target_debt_val);
                            if excess_val > 0 {
                                let mut repay_units_need = div_up(excess_val, debt_px);

                                // Repay from wallet if already holding debt token
                                if let Some(have_debt) = engine
                                    .portfolios
                                    .get(&req.user)
                                    .map(|bals| bals.get(TokenId(*debt_token)))
                                    .filter(|&a| a > 0)
                                {
                                    let use_units = have_debt.min(repay_units_need);
                                    if use_units > 0 {
                                        txs.push(mk_tx(aave.clone(), json!({"kind":"repay","token": *debt_token, "amount": use_units.to_string()})));
                                        repay_units_need =
                                            repay_units_need.saturating_sub(use_units);
                                    }
                                }

                                if repay_units_need > 0 {
                                    match mode {
                                        LeverageMode::LoopSameAssetLong => {
                                            txs.push(mk_tx(aave.clone(), json!({"kind":"withdraw","token": *collateral_token, "amount": repay_units_need.to_string()})));
                                            txs.push(mk_tx(aave, json!({"kind":"repay","token": *debt_token, "amount": repay_units_need.to_string()})));
                                        }
                                        LeverageMode::ShortViaSwap => {
                                            // Withdraw collateral worth ~excess_val
                                            let withdraw_coll_units = div_up(excess_val, coll_px);
                                            if withdraw_coll_units > 0 {
                                                txs.push(mk_tx(aave.clone(), json!({"kind":"withdraw","token": *collateral_token, "amount": withdraw_coll_units.to_string()})));
                                                // The swap+repay operation will be handled in the main backtest loop
                                                // because it requires mutable engine access for wallet_swap_exact_in
                                            }
                                        }
                                    }
                                }

                                *last_rebalance_ts = Some(ts);
                            }
                        }
                    }
                }
            }

            return Ok(txs);
        }
        Ok(vec![])
    }
}
