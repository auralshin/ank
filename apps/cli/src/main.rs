use anyhow::Result;
use clap::Parser;
use indexmap::IndexMap;
use serde::Deserialize;
use std::cell::Cell;
use std::fs;
use std::rc::Rc;
use tracing::{info, Level};
use tracing_subscriber::EnvFilter;

use std::cell::RefCell;

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_engine::Engine;
use ank_exec::{Tx, TxBundle};
use ank_math::{RAY, WAD};
use ank_protocol::Action;
use ank_risk::{compute_aave_values_from_views, RiskAccumulatorUsd};
use serde_json::json;

// --- Planner safety knobs (units are raw token units unless noted) ---
const MIN_ADJUST_USD_E18: u128 = 50_000 * WAD; // skip tiny rebalances
const MAX_ADJUST_USDT_PER_TICK: u128 = 2_000_000; // cap borrow/repay per tick (USDT units)
const STEP_USDT: u128 = 50_000; // quantize USDT ops
const MIN_WALLET_ETH_DEPOSIT: u128 = 1; // deposit only if >= 1 unit
const MAX_DEPOSIT_ETH_PER_TICK: u128 = 200; // cap auto-sweep per tick (ETH units)
const COOLDOWN_STEPS: u64 = 60; // rebalance no more than once per 60 ticks

#[derive(Debug, Clone, Deserialize)]
struct LeverageCfg {
    /// Collateral: ETH(1), Borrow: USDT(6)
    initial_deposit_eth_units: u128, // deposit at step 0
    target_ltv_bps: u64, // e.g. 7000
    band_bps: u64,       // e.g. 250 (± band around target)
}

#[derive(Debug, Deserialize)]
struct Config {
    steps: u64,
    start_ts: Timestamp,
    user: UserId,
    #[serde(default = "default_log")]
    log_level: String,
    #[serde(default)]
    events_csv: Option<String>,
    #[serde(default)]
    prices_json_eth: Option<String>, // <- ETH candles JSON
    #[serde(default)]
    leverage: Option<LeverageCfg>,
    #[serde(default)]
    risk_out_csv: Option<String>,
    #[serde(default)]
    risk_summary_csv: Option<String>,
}

fn default_log() -> String {
    "INFO".to_string()
}

#[derive(Parser, Debug)]
#[command(name = "ank-cli")]
struct Args {
    #[arg(short, long)]
    config: String,
}

// ------------- JSON price loader (ETH) -------------

#[derive(Deserialize)]
struct Candle {
    time: String,  // ms since epoch as string
    close: String, // price as string
}

/// Load ETH candles from JSON: returns Vec<(ts_seconds, price_e18)>
fn load_eth_prices_json(path: &str) -> Result<Vec<(u64, u128)>> {
    let s = fs::read_to_string(path)?;
    let rows: Vec<Candle> = serde_json::from_str(&s)?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let ts_ms: u64 = r.time.parse().unwrap_or(0);
        let ts = ts_ms / 1000;
        let px_f: f64 = r.close.parse().unwrap_or(0.0);
        let px_e18: u128 = (px_f * 1e18).round() as u128;
        out.push((ts, px_e18));
    }
    out.sort_by_key(|(t, _)| *t);
    Ok(out)
}

/// Binary search latest (<= ts). Assumes vec sorted by ts asc.
fn latest_price_at(series: &[(u64, u128)], ts: u64) -> Option<(u64, u128)> {
    if series.is_empty() {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = series.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if series[mid].0 <= ts {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        None
    } else {
        Some(series[lo - 1])
    }
}

// ------------- APY → per-second ray -------------

const SECS_PER_YEAR: f64 = 31_536_000.0; // 365d

/// Convert APY% → per-second additive rate in ray (≈ r_sec * 1e27).
fn apy_percent_to_ray_per_sec(apy_percent: f64) -> u128 {
    if apy_percent <= 0.0 {
        return 0;
    }
    let apy = apy_percent / 100.0;
    let r_sec = (1.0 + apy).ln() / SECS_PER_YEAR;
    if r_sec <= 0.0 {
        0
    } else {
        (r_sec * (RAY as f64)) as u128
    }
}

fn parse_units(v: &serde_json::Value) -> u128 {
    match v {
        serde_json::Value::String(s) => s.parse::<u128>().unwrap_or(0),
        serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
        _ => 0,
    }
}

fn aave_totals_e18(aave_user: &serde_json::Value, aave_mkt: &serde_json::Value) -> (u128, u128) {
    let mut dep_val_e18 = 0u128;
    let mut debt_val_e18 = 0u128;
    let reserves = aave_mkt.get("reserves").and_then(|v| v.as_object());

    if let (Some(deps), Some(res)) = (
        aave_user.get("deposits").and_then(|v| v.as_object()),
        reserves,
    ) {
        for (k, v) in deps {
            let units = parse_units(v);
            if let Some(r) = res.get(k) {
                if let Some(px) = r
                    .get("price_e18")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<u128>().ok())
                {
                    // value_e18 = units * price_e18
                    dep_val_e18 = dep_val_e18.saturating_add(units.saturating_mul(px));
                }
            }
        }
    }

    if let (Some(debts), Some(res)) = (aave_user.get("debts").and_then(|v| v.as_object()), reserves)
    {
        for (k, v) in debts {
            let units = parse_units(v);
            if let Some(r) = res.get(k) {
                if let Some(px) = r
                    .get("price_e18")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<u128>().ok())
                {
                    debt_val_e18 = debt_val_e18.saturating_add(units.saturating_mul(px));
                }
            }
        }
    }

    (dep_val_e18, debt_val_e18)
}

// --------- simple swap plan (executed after tick at oracle mid) ---------
#[derive(Clone, Copy, Debug)]
struct SwapPlan {
    token_in: TokenId,
    amount_in: u128,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let cfg: Config = serde_yaml::from_str(&std::fs::read_to_string(&args.config)?)?;

    // logging
    let level = match cfg.log_level.as_str() {
        "TRACE" => Level::TRACE,
        "DEBUG" => Level::DEBUG,
        "INFO" => Level::INFO,
        "WARN" => Level::WARN,
        "ERROR" => Level::ERROR,
        _ => Level::INFO,
    };
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive(level.into()))
        .with_target(false)
        .init();

    // --------- Load ETH prices.json (optional) ----------
    let eth_prices: Option<Vec<(u64, u128)>> = if let Some(p) = cfg.prices_json_eth.as_ref() {
        Some(load_eth_prices_json(p)?)
    } else {
        None
    };
    // ---- price cursors (one-candle-per-tick) ----
    let mut px_idx: usize = 0;

    // ---- align engine start to first candle (prevents "no price" at early ticks) ----
    let (engine_start_ts, steps_to_run) = if let Some(series) = eth_prices.as_ref() {
        let first_ts = series.first().map(|(ts, _)| *ts).unwrap_or(cfg.start_ts);
        // run exactly one tick per candle row
        (core::cmp::max(cfg.start_ts, first_ts), series.len() as u64)
    } else {
        (cfg.start_ts, cfg.steps)
    };
    let last_px_ts: Rc<Cell<u64>> = Rc::new(Cell::new(engine_start_ts));
    // USDT pegged ~1.0
    let usdt_px_e18_const = WAD;

    // ------------- Protocols -------------
    let mut protocols: IndexMap<String, Box<dyn ank_protocol::Protocol>> = IndexMap::new();

    // Rates from your snapshot
    let borrow_apy_usdt = 2.69_f64;
    let borrow_rate_ray_per_sec_usdt = apy_percent_to_ray_per_sec(borrow_apy_usdt);

    let borrow_apy_eth = 2.69_f64;
    let borrow_rate_ray_per_sec_eth = apy_percent_to_ray_per_sec(borrow_apy_eth);

    // Aave V3: ETH(1) collateral, USDT(6) debt asset
    let mut aave = ank_protocol_aave_v3::AaveV3::with_token(
        TokenId(1), // ETH
        ank_protocol_aave_v3::ReserveConfig {
            ltv_bps: 8000,
            liq_threshold_bps: 8250,
            price_e18: 3_500u128 * WAD, // fallback; we overwrite from JSON each tick
            variable_rate_ray_per_tick: borrow_rate_ray_per_sec_eth,
            liq_fraction_bps: 5000,
            liq_close_factor_bps: 5000, // 50%
            liq_bonus_bps: 500,         // 5%
            protocol_fee_bps: 0,
        },
        engine_start_ts,
    );
    aave.add_token(
        TokenId(6), // USDT
        ank_protocol_aave_v3::ReserveConfig {
            ltv_bps: 9000,
            liq_threshold_bps: 9300,
            price_e18: usdt_px_e18_const,
            variable_rate_ray_per_tick: borrow_rate_ray_per_sec_usdt,
            liq_fraction_bps: 5000,
            liq_close_factor_bps: 5000,
            liq_bonus_bps: 500,
            protocol_fee_bps: 0,
        },
        engine_start_ts,
    );
    protocols.insert("aave-v3".into(), Box::new(aave));

    // Engine
    let mut engine = Engine::new(protocols, engine_start_ts);

    // Seed wallet balances
    engine.balances_mut(cfg.user).set(TokenId(1), 20_000); // ETH units
    engine
        .balances_mut(cfg.user)
        .set(TokenId(6), 50_000_000u128); // USDT units

    // Optional replay
    if let Some(path) = cfg.events_csv.as_ref() {
        let evs = ank_replay::load_routed_csv(path)?;
        ank_replay::apply_to_registry(&mut engine.protocols, &evs)?;
        info!("applied {} replay events from {}", evs.len(), path);
    }

    // -------- per-tick CSV --------
    let mut risk_csv = if let Some(path) = cfg.risk_out_csv.as_ref() {
        let mut w = csv::Writer::from_path(path)?;
        w.write_record([
            "ts",
            "step",
            // prices (e18)
            "eth_px_e18",
            "usdt_px_e18",
            // wallet units
            "wallet_eth_units",
            "wallet_usdt_units",
            // aave position units
            "dep_eth_units",
            "dep_usdt_units",
            "debt_eth_units",
            "debt_usdt_units",
            // USD values
            "wallet_usd",
            "deposit_usd",
            "debt_usd",
            "net_usd",
            // risk
            "ltv_bps",
            "hf_bps",
            "drawdown_usd",
            "ret",
            "cum_pnl_usd",
            // aave indices / treasury
            "idx_eth_ray",
            "idx_usdt_ray",
            "treasury_eth_units",
            "treasury_usdt_units",
            // engine counters
            "engine_txs_total",
            // aave recent events (joined)
            "aave_events",
        ])?;
        Some(w)
    } else {
        None
    };

    // -------- summary CSV (3 columns) --------
    let mut risk_summary_csv = if let Some(path) = cfg.risk_summary_csv.as_ref() {
        let mut w = csv::Writer::from_path(path)?;
        w.write_record(["section", "metric", "value"])?; // fixed schema
        Some(w)
    } else {
        None
    };

    // -------- swap queue shared with planner --------
    let pending_swaps: Rc<RefCell<Vec<SwapPlan>>> = Rc::new(RefCell::new(Vec::new()));
    let pending_swaps_planner = pending_swaps.clone();

    // Planner (leverage loop ETH↔USDT using oracle swaps)
    let lev = cfg.leverage.clone();
    let user_id = cfg.user;

    let last_px_ts_for_planner = last_px_ts.clone();
    let last_adjust_step: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    let last_adjust_step_planner = last_adjust_step.clone();

    let mut planner = move |ctx: ank_engine::EngineCtx,
                            prots: &IndexMap<String, Box<dyn ank_protocol::Protocol>>,
                            portfolios: &IndexMap<UserId, ank_accounting::Balances>|
          -> Vec<TxBundle> {
        let mut txs: Vec<Tx> = Vec::new();

        // 1) Drive prices from JSON: one candle per tick (also remember candle ts)
        if let Some(series) = eth_prices.as_ref() {
            if !series.is_empty() {
                let i = core::cmp::min(px_idx, series.len() - 1);
                let (ts_px, px_e18) = series[i];
                last_px_ts_for_planner.set(ts_px);
                px_idx = core::cmp::min(px_idx + 1, series.len() - 1);

                txs.push(Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(json!({
                        "kind":"set_price",
                        "token": 1,
                        "price_e18": px_e18.to_string()
                    })),
                });
            }
        }
        txs.push(Tx {
            to: "aave-v3".into(),
            action: Action::Custom(json!({
                "kind":"set_price","token": 6,"price_e18": WAD.to_string()
            })),
        });

        if let Some(lev) = lev.as_ref() {
            // 2) Initial ETH deposit at step 0
            if ctx.step_idx == 0 && lev.initial_deposit_eth_units > 0 {
                txs.push(Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(json!({"kind":"deposit","token":1,"amount": lev.initial_deposit_eth_units.to_string()})),
                });
            }

            // 3) Auto-sweep: deposit any idle wallet ETH
            // @auralshin - consider min threshold
            let wallet_eth = portfolios
                .get(&user_id)
                .map(|b| b.get(TokenId(1)))
                .unwrap_or(0);
            if wallet_eth >= MIN_WALLET_ETH_DEPOSIT {
                let amount = core::cmp::min(wallet_eth, MAX_DEPOSIT_ETH_PER_TICK);
                if amount > 0 {
                    txs.push(Tx {
                        to: "aave-v3".into(),
                        action: Action::Custom(
                            json!({"kind":"deposit","token":1,"amount": amount.to_string()}),
                        ),
                    });
                }
            }

            // 4) LTV band control
            let aave_user = prots["aave-v3"].view_user(user_id);
            let aave_mkt = prots["aave-v3"].view_market();

            let (dep_val, debt_val) = aave_totals_e18(&aave_user, &aave_mkt);
            let ltv_now = if dep_val == 0 {
                0
            } else {
                (debt_val.saturating_mul(10_000) / dep_val) as u64
            };

            if dep_val > 0 {
                let band_extra: u64 = 50;
                let low = lev.target_ltv_bps.saturating_sub(lev.band_bps + band_extra);
                let high = lev.target_ltv_bps.saturating_add(lev.band_bps + band_extra);
                let mid_debt_e18 = dep_val.saturating_mul(lev.target_ltv_bps as u128) / 10_000u128;

                // prices
                let eth_px = aave_mkt["reserves"]["1"]["price_e18"]
                    .as_str()
                    .and_then(|s| s.parse::<u128>().ok())
                    .unwrap_or(3_500u128 * WAD);
                let usdt_px = aave_mkt["reserves"]["6"]["price_e18"]
                    .as_str()
                    .and_then(|s| s.parse::<u128>().ok())
                    .unwrap_or(WAD);

                // cooldown
                let time_ok =
                    ctx.step_idx.saturating_sub(last_adjust_step_planner.get()) >= COOLDOWN_STEPS;

                if ltv_now < low && time_ok {
                    // need to increase debt up to target
                    let need_val = mid_debt_e18.saturating_sub(debt_val); // USD e18
                    if need_val >= MIN_ADJUST_USD_E18 && usdt_px > 0 {
                        let mut units = need_val / usdt_px; // USDT units
                        units = core::cmp::min(units, MAX_ADJUST_USDT_PER_TICK);
                        units = (units / STEP_USDT) * STEP_USDT; // quantize
                        if units > 0 {
                            txs.push(Tx {
                                to: "aave-v3".into(),
                                action: Action::Custom(
                                    json!({"kind":"borrow","token":6,"amount": units.to_string()}),
                                ),
                            });
                            // queue swap USDT -> ETH (post-tick)
                            pending_swaps_planner.borrow_mut().push(SwapPlan {
                                token_in: TokenId(6),
                                amount_in: units,
                            });
                            last_adjust_step_planner.set(ctx.step_idx);
                        }
                    }
                } else if ltv_now > high && time_ok {
                    // need to reduce debt towards target
                    let repay_need_val = debt_val.saturating_sub(mid_debt_e18);
                    let mut repay_need_usdt = if usdt_px > 0 {
                        repay_need_val / usdt_px
                    } else {
                        0
                    };

                    // repay from wallet USDT (cap per tick)
                    let wallet_usdt = portfolios
                        .get(&user_id)
                        .map(|b| b.get(TokenId(6)))
                        .unwrap_or(0);
                    let mut planned_repay = core::cmp::min(
                        wallet_usdt,
                        core::cmp::min(repay_need_usdt, MAX_ADJUST_USDT_PER_TICK),
                    );
                    planned_repay = (planned_repay / STEP_USDT) * STEP_USDT;

                    if planned_repay > 0 {
                        txs.push(Tx {
                to: "aave-v3".into(),
                action: Action::Custom(json!({"kind":"repay","token":6,"amount": planned_repay.to_string()})),
            });
                        repay_need_usdt = repay_need_usdt.saturating_sub(planned_repay);
                    }

                    // if still short USDT for repay, withdraw some ETH (capped) and swap ETH->USDT post-tick
                    if repay_need_usdt > 0 && eth_px > 0 {
                        // translate a USDT cap into ETH units using oracle mid
                        let usdt_cap = core::cmp::min(repay_need_usdt, MAX_ADJUST_USDT_PER_TICK);
                        let need_eth_units = usdt_cap.saturating_mul(usdt_px) / eth_px;
                        if need_eth_units > 0 {
                            txs.push(Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(json!({"kind":"withdraw","token":1,"amount": need_eth_units.to_string()})),
                });
                            pending_swaps_planner.borrow_mut().push(SwapPlan {
                                token_in: TokenId(1),
                                amount_in: need_eth_units,
                            });
                            last_adjust_step_planner.set(ctx.step_idx);
                        }
                    }
                }
            }
        }

        vec![TxBundle { txs }]
    };

    // ---------- Risk accumulation ----------
    let mut risk_acc = RiskAccumulatorUsd::default();

    // -------- Run --------
    let mut initial_net_e18: Option<u128> = None;
    let mut prev_net_e18: Option<u128> = None;

    for _ in 0..steps_to_run {
        let _ = engine.tick(cfg.user, &mut planner)?;

        // ---------- execute queued oracle swaps right after tick ----------
        {
            // drain queue
            let mut q = pending_swaps.borrow_mut();
            let swaps_this_tick = std::mem::take(&mut *q);
            drop(q);

            if !swaps_this_tick.is_empty() {
                // read current oracle prices from Aave (you can also plug an oracle protocol)
                let aave_mkt_now = engine.protocols["aave-v3"].view_market();
                let eth_px_e18: u128 = aave_mkt_now["reserves"]["1"]["price_e18"]
                    .as_str()
                    .and_then(|s| s.parse::<u128>().ok())
                    .unwrap_or(0);
                let usdt_px_e18: u128 = aave_mkt_now["reserves"]["6"]["price_e18"]
                    .as_str()
                    .and_then(|s| s.parse::<u128>().ok())
                    .unwrap_or(0);

                for sp in swaps_this_tick {
                    // Decide direction + conversion prices
                    let (token_out, p_in, p_out) = if sp.token_in.0 == 6 {
                        (TokenId(1), usdt_px_e18, eth_px_e18) // USDT -> ETH
                    } else if sp.token_in.0 == 1 {
                        (TokenId(6), eth_px_e18, usdt_px_e18) // ETH -> USDT
                    } else {
                        continue;
                    };
                    if p_in == 0 || p_out == 0 {
                        continue;
                    }

                    // Spend what we actually have
                    let bals = engine.balances_mut(cfg.user);
                    let cur_in = bals.get(sp.token_in) as u128;
                    let spend_cap = if sp.token_in.0 == 6 {
                        // USDT cap
                        MAX_ADJUST_USDT_PER_TICK
                    } else {
                        // ETH cap ~ convert USDT cap to ETH units at oracle mid
                        if eth_px_e18 > 0 {
                            MAX_ADJUST_USDT_PER_TICK.saturating_mul(usdt_px_e18) / eth_px_e18
                        } else {
                            0
                        }
                    };
                    let spend = core::cmp::min(cur_in, core::cmp::min(sp.amount_in, spend_cap));
                    if spend == 0 {
                        continue;
                    }

                    // amount_out = spend * price_in / price_out (oracle mid)
                    let amount_out = spend.saturating_mul(p_in) / p_out;

                    // minus in main: debit input, credit output
                    let cur_out = bals.get(token_out) as u128;
                    bals.set(sp.token_in, cur_in.saturating_sub(spend));
                    bals.set(token_out, cur_out.saturating_add(amount_out));

                    info!(
                        "oracle-swap: in={} amt_in={} -> out={} amt_out={} @ p_in={} p_out={}",
                        sp.token_in.0, spend, token_out.0, amount_out, p_in, p_out
                    );
                }
            }
        }

        // Views (after swaps so CSV reflects post-swap wallet)
        let aave_user = engine.protocols["aave-v3"].view_user(cfg.user);
        let aave_mkt = engine.protocols["aave-v3"].view_market();

        // Values from views (robust, e18)
        let (dep_val_e18, debt_val_e18) = aave_totals_e18(&aave_user, &aave_mkt);

        // Prices
        let eth_px_e18: u128 = aave_mkt["reserves"]["1"]["price_e18"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or(0);
        let usdt_px_e18: u128 = aave_mkt["reserves"]["6"]["price_e18"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or(0);

        // Wallet valuation (sum over tokens with prices) → e18
        let mut wallet_value_e18: u128 = 0;
        if let Some(reserves) = aave_mkt.get("reserves").and_then(|v| v.as_object()) {
            if let Some(bals) = engine.portfolios.get(&cfg.user) {
                for (k, r) in reserves {
                    if let Ok(tok) = k.parse::<u32>() {
                        let px = r
                            .get("price_e18")
                            .and_then(|x| x.as_str())
                            .and_then(|s| s.parse::<u128>().ok())
                            .unwrap_or(0);
                        let units = bals.get(TokenId(tok)) as u128;
                        wallet_value_e18 =
                            wallet_value_e18.saturating_add(units.saturating_mul(px));
                    }
                }
            }
        }

        // Net
        let net_value_e18 = wallet_value_e18
            .saturating_add(dep_val_e18)
            .saturating_sub(debt_val_e18);

        // LTV/HF
        let ltv_bps = if dep_val_e18 == 0 {
            0
        } else {
            (debt_val_e18.saturating_mul(10_000) / dep_val_e18) as u64
        };
        let ts_for_metrics = {
            let t = last_px_ts.get();
            if t > 0 {
                t
            } else {
                engine.ts.saturating_sub(1)
            }
        };
        let (_dv, _lv, _ltv_bps2, hf_bps_calc) =
            compute_aave_values_from_views(&aave_user, &aave_mkt);
        let hf_bps = hf_bps_calc.min(1_000_000); // optional cap
        let dd_usd = risk_acc.update(ts_for_metrics, net_value_e18, hf_bps);

        // prefer candle ts if we set a price this tick; fall back to engine ts
        let hf_bps_capped = hf_bps.min(1_000_000);
        let dd_usd = risk_acc.update(ts_for_metrics, net_value_e18, hf_bps_capped);

        // Extra per-tick metrics
        let wallet_eth_units: u128 = engine
            .portfolios
            .get(&cfg.user)
            .map(|b| b.get(TokenId(1)) as u128)
            .unwrap_or(0);
        let wallet_usdt_units: u128 = engine
            .portfolios
            .get(&cfg.user)
            .map(|b| b.get(TokenId(6)) as u128)
            .unwrap_or(0);

        let dep_eth_units = parse_units(&aave_user["deposits"]["1"]);
        let dep_usdt_units = parse_units(&aave_user["deposits"]["6"]);
        let debt_eth_units = parse_units(&aave_user["debts"]["1"]);
        let debt_usdt_units = parse_units(&aave_user["debts"]["6"]);

        let idx_eth_ray = aave_mkt["reserves"]["1"]["var_borrow_index_ray"]
            .as_str()
            .unwrap_or("0")
            .to_string();
        let idx_usdt_ray = aave_mkt["reserves"]["6"]["var_borrow_index_ray"]
            .as_str()
            .unwrap_or("0")
            .to_string();

        let treasury_eth_units = aave_mkt["treasury_collateral"]["1"]
            .as_str()
            .unwrap_or("0")
            .to_string();
        let treasury_usdt_units = aave_mkt["treasury_collateral"]["6"]
            .as_str()
            .unwrap_or("0")
            .to_string();

        let aave_events = aave_mkt["last_events"]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default();

        // Returns / PnL
        if initial_net_e18.is_none() {
            initial_net_e18 = Some(net_value_e18);
        }
        let usd = |e18: u128| (e18 as f64) / 1e18;
        let ret: f64 = if let Some(prev) = prev_net_e18 {
            if prev > 0 {
                (usd(net_value_e18) / usd(prev)) - 1.0
            } else {
                0.0
            }
        } else {
            0.0
        };
        let cum_pnl_usd: f64 = usd(net_value_e18) - usd(initial_net_e18.unwrap());

        // engine counters
        let step_idx = engine.metrics.steps - 1;
        let txs_total = engine.metrics.txs_executed;

        if let Some(w) = risk_csv.as_mut() {
            w.write_record(&[
                ts_for_metrics.to_string(),           // ts
                step_idx.to_string(),                 // step
                eth_px_e18.to_string(),               // eth_px_e18
                usdt_px_e18.to_string(),              // usdt_px_e18
                wallet_eth_units.to_string(),         // wallet_eth_units
                wallet_usdt_units.to_string(),        // wallet_usdt_units
                dep_eth_units.to_string(),            // dep_eth_units
                dep_usdt_units.to_string(),           // dep_usdt_units
                debt_eth_units.to_string(),           // debt_eth_units
                debt_usdt_units.to_string(),          // debt_usdt_units
                format!("{}", usd(wallet_value_e18)), // wallet_usd
                format!("{}", usd(dep_val_e18)),      // deposit_usd
                format!("{}", usd(debt_val_e18)),     // debt_usd
                format!("{}", usd(net_value_e18)),    // net_usd
                ltv_bps.to_string(),                  // ltv_bps
                hf_bps.to_string(),                   // hf_bps
                format!("{}", dd_usd),                // drawdown_usd
                format!("{}", ret),                   // ret (per-tick)
                format!("{}", cum_pnl_usd),           // cum_pnl_usd
                idx_eth_ray,                          // idx_eth_ray
                idx_usdt_ray,                         // idx_usdt_ray
                treasury_eth_units,                   // treasury_eth_units
                treasury_usdt_units,                  // treasury_usdt_units
                txs_total.to_string(),                // engine_txs_total
                aave_events,                          // aave_events
            ])?;
        }

        // Carry for next tick
        prev_net_e18 = Some(net_value_e18);

        info!(
            "tick step={} ts={} LTV={}bp dep={}e18 debt={}e18 pxETH={}",
            engine.metrics.steps - 1,
            ts_for_metrics,
            ltv_bps,
            dep_val_e18,
            debt_val_e18,
            aave_mkt["reserves"]["1"]["price_e18"]
                .as_str()
                .unwrap_or("?")
        );
    }

    // ---------- Summary (USD/day) ----------
    let s = risk_acc.finalize();
    info!(
        "SUMMARY (USD): days={} ticks={} minHF={}bp maxHF={}bp \
         maxDD=${:.2} vol_annual={:.6} sharpe={:.6} sortino={:.6} \
         init=${:.2} term=${:.2} pnl=${:.2} total_ret={:.6} APR={:.6} APY={:.6} \
         wins={} losses={} win_rate={:.4}",
        s.days,
        s.ticks,
        s.min_hf_bps,
        s.max_hf_bps,
        s.max_drawdown_usd,
        s.vol_annual,
        s.sharpe,
        s.sortino,
        s.initial_net_usd,
        s.terminal_net_usd,
        s.total_pnl_usd,
        s.total_return,
        s.apr,
        s.apy,
        s.wins,
        s.losses,
        s.win_rate
    );

    // ---- write summary to risk_summary_csv (3 columns) ----
    if let Some(w) = risk_summary_csv.as_mut() {
        let rows = [
            ("RISK", "days", s.days.to_string()),
            ("RISK", "ticks", s.ticks.to_string()),
            ("RISK", "minHF_bps", s.min_hf_bps.to_string()),
            ("RISK", "maxHF_bps", s.max_hf_bps.to_string()),
            ("RISK", "maxDD_usd", format!("{}", s.max_drawdown_usd)),
            ("RISK", "vol_annual", format!("{}", s.vol_annual)),
            ("RISK", "sharpe", format!("{}", s.sharpe)),
            ("RISK", "sortino", format!("{}", s.sortino)),
            ("RISK", "initial_usd", format!("{}", s.initial_net_usd)),
            ("RISK", "terminal_usd", format!("{}", s.terminal_net_usd)),
            ("RISK", "total_pnl_usd", format!("{}", s.total_pnl_usd)),
            ("RISK", "total_return", format!("{}", s.total_return)),
            ("RISK", "APR", format!("{}", s.apr)),
            ("RISK", "APY", format!("{}", s.apy)),
            ("RISK", "wins", s.wins.to_string()),
            ("RISK", "losses", s.losses.to_string()),
            ("RISK", "win_rate", format!("{}", s.win_rate)),
        ];
        for (section, metric, value) in rows {
            w.write_record(&[section, metric, &value])?;
        }
        // ENGINE summary
        w.write_record(&["ENGINE", "steps", &engine.metrics.steps.to_string()])?;
        w.write_record(&[
            "ENGINE",
            "txs_executed",
            &engine.metrics.txs_executed.to_string(),
        ])?;
        w.flush()?;
    }

    // Ensure per-tick CSV is flushed too
    if let Some(w) = risk_csv.as_mut() {
        w.flush()?;
    }

    info!(
        "done. steps={} txs_executed={}",
        engine.metrics.steps, engine.metrics.txs_executed
    );
    Ok(())
}
