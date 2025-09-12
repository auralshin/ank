use anyhow::{anyhow, Result};
use indexmap::IndexMap;

use ank_accounting::{Balances, TokenId, UserId};
use ank_engine::Engine;
use ank_risk::{compute_aave_values_from_views, RiskAccumulator};

use crate::aave_strategy::create_strategy;
use crate::aave_utils::{aave_px_e18, div_up, mk_tx, pct_bps, wallet_swap_exact_in};
use crate::prices::PriceFeed;
use crate::registry::{build_fees_config, build_registry};
use crate::types::*;
use ank_exec::{Tx, TxBundle};
use ank_protocol::Action;
use serde_json::json;
use std::collections::HashSet;

fn tokens_needed_for_aave(strategy: &StrategyConfig) -> Vec<u32> {
    use StrategyConfig::*;
    let mut v = match strategy {
        AaveSupplyOnly { token, .. } => vec![*token],
        AaveSupplyBorrowOnce {
            collateral_token,
            borrow_token,
            ..
        } => vec![*collateral_token, *borrow_token],
        LidoStakeWrapSupply { wsteth_token, .. } => vec![*wsteth_token],
        AaveLeverageBand {
            collateral_token,
            debt_token,
            ..
        } => vec![*collateral_token, *debt_token],
    };
    v.sort_unstable();
    v.dedup();
    v
}

fn maybe_price_from_constant_cfg(tok: u32, req: &BacktestRequest) -> Option<u128> {
    if let PriceConfig::Constant { tokens_e18 } = &req.price_config {
        if let Some((_, p)) = req
            .tokens
            .iter()
            .find(|(_sym, tid)| **tid == tok)
            .and_then(|(sym, _)| tokens_e18.get(sym).map(|p| (sym, p)))
        {
            return p.replace('_', "").parse::<u128>().ok();
        }
    }
    None
}

fn maybe_rate_from_config(tok: u32, req: &BacktestRequest) -> Option<u128> {
    if let Some(rates_config) = &req.rates_config {
        if let Some((_, rate_str)) =
            req.tokens
                .iter()
                .find(|(_sym, tid)| **tid == tok)
                .and_then(|(sym, _)| {
                    rates_config
                        .variable_borrow_rates
                        .get(sym)
                        .map(|r| (sym, r))
                })
        {
            return rate_str.replace('_', "").parse::<u128>().ok();
        }
    }
    None
}

fn existing_reserves(engine: &Engine, aave_key: &str) -> std::collections::HashSet<u32> {
    engine
        .protocols
        .get(aave_key)
        .and_then(|p| {
            p.view_market()
                .get("reserves")
                .and_then(|v| v.as_object().cloned())
        })
        .map(|o| o.keys().filter_map(|k| k.parse::<u32>().ok()).collect())
        .unwrap_or_default()
}

fn ensure_aave_reserves_for_strategy(engine: &mut Engine, req: &BacktestRequest) -> Result<()> {
    let aave_key = req.protocol_ids.aave_id.as_deref().unwrap_or("aave-v3");
    if engine.protocols.get(aave_key).is_none() {
        let keys: Vec<_> = engine.protocols.keys().cloned().collect();
        return Err(anyhow!(
            "Aave protocol '{}' not found in registry. Available: {:?}",
            aave_key,
            keys
        ));
    }

    let existing: HashSet<u32> = {
        let aave = engine.protocols.get(aave_key).unwrap();
        let mkt = aave.view_market();
        mkt.get("reserves")
            .and_then(|v| v.as_object())
            .map(|o| {
                o.keys()
                    .filter_map(|k| k.parse::<u32>().ok())
                    .collect::<HashSet<u32>>()
            })
            .unwrap_or_default()
    };

    // Default tiny rate for interest accrual (will be overridden if rates_config provided)
    const DEFAULT_TINY_RATE_RAY_PER_TICK: &str = "1000000000000000"; // 1e15 ~ very small > 0

    let mut adds = Vec::new();
    for tok in tokens_needed_for_aave(&req.strategy) {
        if !existing.contains(&tok) {
            let px =
                maybe_price_from_constant_cfg(tok, req).unwrap_or(1_000_000_000_000_000_000u128);
            let rate = maybe_rate_from_config(tok, req)
                .map(|r| r.to_string())
                .unwrap_or_else(|| DEFAULT_TINY_RATE_RAY_PER_TICK.to_string());

            adds.push(json!({
                "kind": "add_reserve",
                "token": tok,
                "ltv_bps": 8000,
                "liq_threshold_bps": 8250,
                "price_e18": px.to_string(),
                "variable_rate_ray_per_tick": rate,
                "liq_fraction_bps": 5000,
                "liq_close_factor_bps": 5000,
                "liq_bonus_bps": 500,
                "protocol_fee_bps": 0
            }));
        }
    }
    if !adds.is_empty() {
        let aave = engine.protocols.get_mut(aave_key).unwrap();
        aave.apply_historical(engine.ts, None, serde_json::Value::Array(adds))?;
    }
    Ok(())
}

struct Pids {
    aave: String,
    lido: String,
}

fn resolve_pids(req: &BacktestRequest) -> Pids {
    Pids {
        aave: req
            .protocol_ids
            .aave_id
            .clone()
            .unwrap_or_else(|| "aave-v3".to_string()),
        lido: req
            .protocol_ids
            .lido_id
            .clone()
            .unwrap_or_else(|| "lido".to_string()),
    }
}

fn mk_bundle(txs: Vec<Tx>) -> TxBundle {
    TxBundle { txs }
}

pub fn run_backtest(req: BacktestRequest) -> Result<BacktestResponse> {
    // 1) Engine + wallet
    let registry = build_registry();

    let mut portfolios = IndexMap::<UserId, Balances>::new();
    let mut b = Balances::default();
    for (tok, units_e18) in req.initial_wallet.iter() {
        let units = parse_e18(units_e18)?;
        b.set(TokenId(*tok), units);
    }

    // Ensure ETH is available for gas fees
    // Get gas price from simulation config or use default
    let gas_price_gwei = req
        .simulation
        .as_ref()
        .map(|s| s.gas_price_gwei)
        .unwrap_or(20); // Default 20 gwei

    // Calculate minimum ETH needed for gas (estimate 100 transactions * 200k gas each)
    let estimated_gas_total = 100u128 * 200_000u128; // Conservative estimate
    let gas_cost_wei = estimated_gas_total * (gas_price_gwei as u128) * 1_000_000_000u128; // Convert gwei to wei
    let min_eth_for_gas = gas_cost_wei.max(1_000_000_000_000_000_000u128); // At least 1 ETH

    // Ensure user has sufficient ETH for gas fees
    let current_eth = b.get(TokenId(1));
    if current_eth < min_eth_for_gas {
        b.set(TokenId(1), min_eth_for_gas);
        tracing::info!(
            "Added {} ETH for gas fees (gas_price: {} gwei)",
            min_eth_for_gas as f64 / 1e18,
            gas_price_gwei
        );
    }

    portfolios.insert(req.user, b);

    let mut engine = Engine::new(registry, req.start_ts);

    // Configure fees
    #[cfg(feature = "fees")]
    engine.set_fees(Some(build_fees_config()));

    // Set initial portfolios
    engine.portfolios = portfolios;

    // 2) Ensure Aave reserves exist for the strategy tokens
    ensure_aave_reserves_for_strategy(&mut engine, &req)?;

    let pids = resolve_pids(&req);
    anyhow::ensure!(
        engine.protocols.get(&pids.aave).is_some(),
        "Protocol {} not in registry",
        pids.aave
    );

    // 3) If constant prices, push them into Aave now; also apply rates if provided
    if let PriceConfig::Constant { tokens_e18 } = &req.price_config {
        let aave_key = &pids.aave;
        let mut have = existing_reserves(&engine, aave_key);

        if let Some(aave) = engine.protocols.get_mut(aave_key) {
            // add any missing reserves referenced by constant prices
            let mut add_ops = Vec::new();
            for (sym, pstr) in tokens_e18 {
                if let Some(tok_id) = req.tokens.get(sym) {
                    if !have.contains(tok_id) {
                        let rate = maybe_rate_from_config(*tok_id, &req)
                            .map(|r| r.to_string())
                            .unwrap_or_else(|| "1000000000000000".to_string()); // default tiny rate

                        add_ops.push(json!({
                            "kind": "add_reserve",
                            "token": *tok_id,
                            "ltv_bps": 8000,
                            "liq_threshold_bps": 8250,
                            "price_e18": pstr,
                            "variable_rate_ray_per_tick": rate,
                            "liq_fraction_bps": 5000,
                            "liq_close_factor_bps": 5000,
                            "liq_bonus_bps": 500,
                            "protocol_fee_bps": 0
                        }));
                        have.insert(*tok_id);
                    }
                }
            }
            if !add_ops.is_empty() {
                aave.apply_historical(engine.ts, None, serde_json::Value::Array(add_ops))?;
            }

            // set/overwrite prices so Aave is the source of truth
            let mut items = Vec::new();
            for (sym, pstr) in tokens_e18 {
                if let Some(tok_id) = req.tokens.get(sym) {
                    items.push(json!({ "token": *tok_id, "price_e18": pstr }));
                }
            }
            if !items.is_empty() {
                aave.apply_historical(
                    engine.ts,
                    None,
                    json!({ "kind": "set_prices", "items": items }),
                )?;
            }

            // Apply custom rates if provided
            if let Some(rates_config) = &req.rates_config {
                let mut rate_ops = Vec::new();
                for (sym, rate_str) in &rates_config.variable_borrow_rates {
                    if let Some(tok_id) = req.tokens.get(sym) {
                        if have.contains(tok_id) {
                            if let Ok(rate_ray) = rate_str.replace('_', "").parse::<u128>() {
                                rate_ops.push(json!({
                                    "kind": "set_variable_borrow_rate",
                                    "token": *tok_id,
                                    "ray_per_tick": rate_ray.to_string()
                                }));
                            }
                        }
                    }
                }
                if !rate_ops.is_empty() {
                    aave.apply_historical(engine.ts, None, serde_json::Value::Array(rate_ops))?;
                }
            }
        }
    }

    // 4) Price feed for simulated/historical modes (Aave remains the sink)
    let feed = match &req.price_config {
        PriceConfig::Constant { .. } => None,
        PriceConfig::Historical { .. } => {
            println!("Using historical price data from MockPriceAPI");
            Some(PriceFeed::new(&req.price_config)?)
        }
        other => Some(PriceFeed::new(other)?),
    };

    // 5) Timeline
    let steps_budget = req.steps;
    let timeline: Vec<u64> = if let Some(f) = &feed {
        if f.timepoints().is_empty() {
            (0..steps_budget).map(|i| req.start_ts + i).collect()
        } else {
            f.timepoints()
                .iter()
                .cloned()
                .take(steps_budget as usize)
                .collect()
        }
    } else {
        (0..steps_budget).map(|i| req.start_ts + i).collect()
    };

    let mut snapshots: Vec<Snapshot> = Vec::with_capacity(timeline.len());
    let mut last_rebalance_ts: Option<u64> = None;
    let mut risk_accumulator = RiskAccumulator::default();
    let mut total_gas_cost_usd = 0.0;

    // Create strategy instance
    let mut strategy = create_strategy(&req.strategy);

    for (i, ts) in timeline.iter().enumerate() {
        engine.ts = *ts;

        // Apply external prices if any (modules may accrue on tick)
        if let Some(f) = &feed {
            if matches!(&req.price_config, PriceConfig::Historical { .. }) {
                println!("Applying historical prices at timestamp: {}", ts);
            }
            f.apply_at(&mut engine.protocols, *ts)?;
        }

        // Build actions for this step using modular strategy
        let is_first_tick = i == 0;
        let mut txs =
            strategy.execute_tick(&engine, &req, is_first_tick, *ts, &mut last_rebalance_ts)?;

        // Handle special cases that require mutable engine access (like swaps in leverage strategy)
        if let StrategyConfig::AaveLeverageBand {
            aave_id,
            collateral_token,
            debt_token,
            mode,
            target_ltv_bps,
            band_bps,
            cooldown_secs,
            ..
        } = &req.strategy
        {
            let aave = aave_id.as_ref().unwrap_or(&pids.aave);

            // Handle swap for short_via_swap mode
            if matches!(mode, LeverageMode::ShortViaSwap) && !is_first_tick {
                if let Some(debt_balance) = engine
                    .portfolios
                    .get(&req.user)
                    .map(|bals| bals.get(TokenId(*debt_token)))
                    .filter(|&balance| balance > 0)
                {
                    // We have debt tokens in wallet - swap them to collateral and deposit
                    let out_coll = wallet_swap_exact_in(
                        &mut engine,
                        req.user,
                        aave,
                        *debt_token,
                        *collateral_token,
                        debt_balance,
                        30, // 0.30%
                    )?;
                    if out_coll > 0 {
                        txs.push(mk_tx(aave, json!({"kind":"deposit","token": *collateral_token, "amount": out_coll.to_string()})));
                    }
                }

                // Handle withdraw+swap+repay for deleveraging
                if let Some(aave_p) = engine.protocols.get(aave) {
                    let user_v = aave_p.view_user(req.user);
                    let mkt_v = aave_p.view_market();
                    let (dep_val, debt_val, ltv_bps_now, _) =
                        compute_aave_values_from_views(&user_v, &mkt_v);

                    let can_rebalance = last_rebalance_ts
                        .map(|last| *ts >= last + *cooldown_secs)
                        .unwrap_or(true);

                    let hi = target_ltv_bps.saturating_add(*band_bps);

                    if can_rebalance && dep_val > 0 && (ltv_bps_now as u64) > hi {
                        let target_debt_val = pct_bps(dep_val, *target_ltv_bps);
                        let excess_val = debt_val.saturating_sub(target_debt_val);

                        if excess_val > 0 {
                            let coll_px =
                                aave_px_e18(&engine, aave, *collateral_token).unwrap_or(0);
                            let debt_px = aave_px_e18(&engine, aave, *debt_token).unwrap_or(0);

                            if coll_px > 0 && debt_px > 0 {
                                let repay_units_need = div_up(excess_val, debt_px);

                                // Check if we already have debt tokens to repay
                                let have_debt = engine
                                    .portfolios
                                    .get(&req.user)
                                    .map(|bals| bals.get(TokenId(*debt_token)))
                                    .unwrap_or(0);

                                if have_debt < repay_units_need {
                                    // Need to withdraw and swap
                                    let need_more = repay_units_need.saturating_sub(have_debt);
                                    let withdraw_coll_units = div_up(excess_val, coll_px);

                                    if withdraw_coll_units > 0 {
                                        // Check if we have a pending withdraw (look for it in current txs)
                                        let has_withdraw = txs.iter().any(|tx| {
                                            tx.to == *aave
                                                && if let Action::Custom(v) = &tx.action {
                                                    v.get("kind").and_then(|k| k.as_str())
                                                        == Some("withdraw")
                                                } else {
                                                    false
                                                }
                                        });

                                        if has_withdraw {
                                            // There's a withdraw pending, so we can do the swap
                                            let out_debt = wallet_swap_exact_in(
                                                &mut engine,
                                                req.user,
                                                aave,
                                                *collateral_token,
                                                *debt_token,
                                                withdraw_coll_units,
                                                30,
                                            )?;
                                            let repay_units = out_debt.min(need_more);
                                            if repay_units > 0 {
                                                txs.push(mk_tx(aave, json!({"kind":"repay","token": *debt_token, "amount": repay_units.to_string()})));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let bundles = if txs.is_empty() {
            vec![mk_bundle(vec![])]
        } else {
            vec![mk_bundle(txs.clone())] // Clone txs for gas calculation
        };
        let _outs = engine.tick_with_bundles(req.user, bundles)?;

        // Calculate gas costs for executed transactions
        let gas_cost_usd = if !txs.is_empty() {
            let gas_price_gwei = req
                .simulation
                .as_ref()
                .map(|s| s.gas_price_gwei)
                .unwrap_or(20); // Default 20 gwei

            // Get ETH price for gas cost calculation (assume ETH is token 1)
            let eth_price_e18 = maybe_price_from_constant_cfg(1, &req)
                .or_else(|| {
                    // Try to get current ETH price from engine/oracle if available
                    engine.protocols.get(&pids.aave).and_then(|aave| {
                        let market = aave.view_market();
                        market
                            .get("reserves")
                            .and_then(|r| r.as_object())
                            .and_then(|reserves| reserves.get("1"))
                            .and_then(|eth_reserve| eth_reserve.get("price_e18"))
                            .and_then(|p| p.as_str())
                            .and_then(|p| p.parse::<u128>().ok())
                    })
                })
                .unwrap_or(3_000_000_000_000_000_000_000u128); // Default $3000 ETH

            let eth_price_usd = eth_price_e18 as f64 / 1e18;

            // Calculate total gas used (estimate based on transaction types)
            let total_gas_limit: u64 = txs
                .iter()
                .map(|tx| {
                    // Estimate gas usage based on transaction type
                    match tx.action {
                        Action::Custom(ref v) => {
                            match v.get("kind").and_then(|k| k.as_str()) {
                                Some("deposit") => 150_000,
                                Some("withdraw") => 180_000,
                                Some("borrow") => 200_000,
                                Some("repay") => 150_000,
                                Some("swap") => 250_000,
                                _ => 200_000, // Default
                            }
                        }
                        _ => 200_000,
                    }
                })
                .sum();

            // Calculate gas cost: gas_limit * gas_price_gwei * 1e9 (to wei), then convert to USD
            let gas_cost_wei = total_gas_limit as u128 * gas_price_gwei as u128 * 1_000_000_000u128;
            (gas_cost_wei as f64 / 1e18) * eth_price_usd
        } else {
            0.0
        };

        // After t=0, verify deposit actually landed (common source of “zero dep” symptoms)
        if i == 0 {
            if let Some(aave_p) = engine.protocols.get(&pids.aave) {
                let (dep, _debt, _ltv, _hf) = compute_aave_values_from_views(
                    &aave_p.view_user(req.user),
                    &aave_p.view_market(),
                );
                print!("View User: {:?} \n", aave_p.view_user(req.user)); // shows non-zero 'deposits' if deposit landed
                print!("View Market: {:?} \n", aave_p.view_market()); // check "reserves"->"<tokenId>"->"price_e18"

                anyhow::ensure!(
                    dep > 0,
                    "After t=0 deposit, Aave deposit value is still zero"
                );
            }
        }

        // Snapshot
        let mut dep: u128 = 0;
        let mut debt: u128 = 0;
        let mut hf_bps: u64 = 1_000_000;

        if let Some(aave) = engine.protocols.get(&pids.aave) {
            let aave_user = aave.view_user(req.user);
            let aave_mkt = aave.view_market();
            let (d, b, _ltv_bps, hf) = compute_aave_values_from_views(&aave_user, &aave_mkt);
            dep = d;
            debt = b;
            hf_bps = hf as u64;
        }
        let net = dep.saturating_sub(debt);

        // Update risk accumulator
        let _ = risk_accumulator.update(*ts, net, hf_bps);

        // Accumulate total gas costs
        total_gas_cost_usd += gas_cost_usd;

        snapshots.push(Snapshot {
            ts: *ts,
            engine_step: engine.step_idx as u64,
            aave_dep_value_e18: dep,
            aave_debt_value_e18: debt,
            hf_bps,
            net_value_e18: net,
            gas_cost_usd,
        });

        if (i as u64) + 1 >= steps_budget {
            break;
        }
    }

    let summary = create_summary_from_risk_accumulator(risk_accumulator, total_gas_cost_usd);
    Ok(BacktestResponse { snapshots, summary })
}

// ---------- Utils ----------
fn parse_e18(s: &str) -> Result<u128> {
    s.replace('_', "")
        .parse::<u128>()
        .map_err(|_| anyhow!("bad e18 string"))
}

fn create_summary_from_risk_accumulator(
    risk_accumulator: RiskAccumulator,
    total_gas_cost_usd: f64,
) -> Summary {
    let risk_summary = risk_accumulator.finalize();

    Summary {
        ticks: risk_summary.ticks.0,
        min_hf_bps: risk_summary.min_hf_bps.0,
        max_hf_bps: risk_summary.max_hf_bps.0,
        max_drawdown_e18: risk_summary.max_drawdown_e18.0,
        terminal_net_e18: risk_summary.terminal_net_e18.0,
        initial_net_e18: risk_summary.initial_net_e18.0,
        total_pnl_e18: risk_summary.total_pnl_e18.0,
        vol_annual: risk_summary.vol_annual,
        sharpe: risk_summary.sharpe,
        sortino: risk_summary.sortino,
        total_return: risk_summary.total_return,
        apr: risk_summary.apr,
        apy: risk_summary.apy,
        wins: risk_summary.wins.0,
        losses: risk_summary.losses.0,
        win_rate: risk_summary.win_rate,
        total_gas_cost_usd,
    }
}
