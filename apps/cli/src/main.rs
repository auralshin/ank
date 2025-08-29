use anyhow::Result;
use clap::Parser;
use indexmap::IndexMap;
use serde::Deserialize;
use std::fs;
use tracing::{info, Level};
use tracing_subscriber::EnvFilter;

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_engine::Engine;
use ank_exec::{Tx, TxBundle};
use ank_math::{RAY, WAD};
use ank_protocol::Action;
use ank_risk::{compute_aave_values_from_views, RiskAccumulator};
use serde_json::json;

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
    risk_out_csv: Option<String>, // <- optional: write per-tick + summary metrics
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
    );
    protocols.insert("aave-v3".into(), Box::new(aave));

    // Uniswap v4: ETH(1)/USDT(6)
    let uni = ank_protocol_uniswap_v4::UniswapV4::new(ank_protocol_uniswap_v4::PoolConfig {
        token0: TokenId(1),
        token1: TokenId(6),
        fee_bps: 30,
    });
    protocols.insert("uniswap-v4".into(), Box::new(uni));

    // Engine
    let mut engine = Engine::new(protocols, cfg.start_ts);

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

    // ---------- Risk CSV (optional) ----------
    let mut risk_csv = if let Some(path) = cfg.risk_out_csv.as_ref() {
        let mut w = csv::Writer::from_path(path)?;
        w.write_record([
            "ts",
            "wallet_value_e18",
            "deposit_value_e18",
            "debt_value_e18",
            "net_value_e18",
            "ltv_bps",
            "hf_bps",
            "drawdown_e18",
        ])?;
        Some(w)
    } else {
        None
    };

    // Planner (leverage loop ETH↔USDT)
    let lev = cfg.leverage.clone();
    let user_id = cfg.user;

    let mut planner = move |ctx: ank_engine::EngineCtx,
                            prots: &IndexMap<String, Box<dyn ank_protocol::Protocol>>,
                            portfolios: &IndexMap<UserId, ank_accounting::Balances>|
          -> Vec<TxBundle> {
        let mut txs: Vec<Tx> = Vec::new();

        // 1) Sync Aave prices from ETH JSON (USDT constant)
        if let Some(series) = eth_prices.as_ref() {
            if let Some((_t, px)) = latest_price_at(series, ctx.ts) {
                txs.push(Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(
                        json!({"kind":"set_price","token": 1,"price_e18": px.to_string()}),
                    ),
                });
            }
        }
        txs.push(Tx {
            to: "aave-v3".into(),
            action: Action::Custom(
                json!({"kind":"set_price","token": 6,"price_e18": usdt_px_e18_const.to_string()}),
            ),
        });

        // 2) Bootstrap Uniswap liquidity at step 0 so swaps can route
        if ctx.step_idx == 0 {
            // Provide 1_000 ETH & matching USDT at current px
            let aave_mkt = prots["aave-v3"].view_market();
            let eth_px = aave_mkt["reserves"]["1"]["price_e18"]
                .as_str()
                .and_then(|s| s.parse::<u128>().ok())
                .unwrap_or(3_500u128 * WAD);

            let eth_add_units: u128 = 1_000;
            let usdt_add_units: u128 = eth_add_units.saturating_mul(eth_px) / WAD; // convert ETH units → USDT units at px (e18)

            txs.push(Tx {
                to: "uniswap-v4".into(),
                action: Action::Custom(json!({
                    "kind":"add_liquidity",
                    "token0": 1, "token1": 6,
                    "amount0": eth_add_units.to_string(),
                    "amount1": usdt_add_units.to_string()
                })),
            });
        }

        if let Some(lev) = lev.as_ref() {
            // 3) Initial ETH deposit
            if ctx.step_idx == 0 && lev.initial_deposit_eth_units > 0 {
                txs.push(Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(json!({"kind":"deposit","token":1,"amount": lev.initial_deposit_eth_units.to_string()})),
                });
            }

            // 4) Auto-sweep: deposit any idle wallet ETH
            let wallet_eth = portfolios
                .get(&user_id)
                .map(|b| b.get(TokenId(1)))
                .unwrap_or(0);
            if wallet_eth > 0 {
                txs.push(Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(
                        json!({"kind":"deposit","token":1,"amount": wallet_eth.to_string()}),
                    ),
                });
            }

            // 5) LTV band control
            let aave_user = prots["aave-v3"].view_user(user_id);
            let aave_mkt = prots["aave-v3"].view_market();

            // robust: recompute from views
            let (dep_val, debt_val, ltv_now, _hf_now) =
                compute_aave_values_from_views(&aave_user, &aave_mkt);

            if dep_val > 0 {
                let low = lev.target_ltv_bps.saturating_sub(lev.band_bps);
                let high = lev.target_ltv_bps.saturating_add(lev.band_bps);
                let mid_debt_e18 = dep_val.saturating_mul(lev.target_ltv_bps as u128) / 10_000u128;

                // read current px
                let eth_px = aave_mkt["reserves"]["1"]["price_e18"]
                    .as_str()
                    .and_then(|s| s.parse::<u128>().ok())
                    .unwrap_or(3_500u128 * WAD);
                let usdt_px = aave_mkt["reserves"]["6"]["price_e18"]
                    .as_str()
                    .and_then(|s| s.parse::<u128>().ok())
                    .unwrap_or(WAD);

                if ltv_now < low {
                    // --- Leverage up: borrow USDT → swap to ETH (deposit next tick) ---
                    let need_val = mid_debt_e18.saturating_sub(debt_val);
                    if need_val > 0 {
                        // value/price → units (integer math)
                        let need_usdt_units = if usdt_px > 0 { need_val / usdt_px } else { 0 };

                        if need_usdt_units > 0 {
                            // 1) Borrow USDT
                            txs.push(Tx {
                                to: "aave-v3".into(),
                                action: Action::Custom(json!({"kind":"borrow","token":6,"amount": need_usdt_units.to_string()})),
                            });
                            // 2) Swap USDT → ETH
                            txs.push(Tx {
                                to: "uniswap-v4".into(),
                                action: Action::Custom(json!({
                                    "kind":"swap_exact_in",
                                    "token_in": 6,
                                    "amount_in": need_usdt_units.to_string(),
                                    "min_out": "1"
                                })),
                            });
                            // (next tick auto-deposit ETH)
                        }
                    }
                } else if ltv_now > high {
                    // --- Deleverage: repay USDT using wallet; else withdraw ETH → swap to USDT → repay ---
                    let repay_need_val = debt_val.saturating_sub(mid_debt_e18);
                    let repay_need_usdt = if usdt_px > 0 {
                        repay_need_val / usdt_px
                    } else {
                        0
                    };

                    // repay from wallet USDT
                    let wallet_usdt = portfolios
                        .get(&user_id)
                        .map(|b| b.get(TokenId(6)))
                        .unwrap_or(0);
                    let mut planned_repay = core::cmp::min(wallet_usdt, repay_need_usdt);
                    if planned_repay > 0 {
                        txs.push(Tx {
                            to: "aave-v3".into(),
                            action: Action::Custom(json!({"kind":"repay","token":6,"amount": planned_repay.to_string()})),
                        });
                    }

                    if planned_repay < repay_need_usdt {
                        // compute shortfall (USDT units)
                        let short_usdt = repay_need_usdt.saturating_sub(planned_repay);

                        // (i) compute how much ETH we need to cover that USDT shortfall
                        let need_eth_units = if eth_px > 0 {
                            // convert USDT units→ value (e18) → ETH units
                            short_usdt.saturating_mul(usdt_px) / eth_px
                        } else {
                            0
                        };

                        if need_eth_units > 0 {
                            // withdraw ETH safely (Aave gate enforces HF)
                            txs.push(Tx {
                                to: "aave-v3".into(),
                                action: Action::Custom(json!({
                                    "kind":"withdraw","token":1,"amount": need_eth_units.to_string()
                                })),
                            });

                            // (ii) swap ETH → USDT on Uniswap
                            txs.push(Tx {
                                to: "uniswap-v4".into(),
                                action: Action::Custom(json!({
                                    "kind":"swap_exact_in",
                                    "token_in": 1,
                                    "amount_in": need_eth_units.to_string(),
                                    "min_out": "1"
                                })),
                            });

                            // (iii) repay USDT (best-effort)
                            txs.push(Tx {
                                to: "aave-v3".into(),
                                action: Action::Custom(json!({
                                    "kind":"repay","token":6,"amount": short_usdt.to_string()
                                })),
                            });

                            planned_repay = planned_repay.saturating_add(short_usdt);
                        }
                    }
                }
            }
        }

        vec![TxBundle { txs }]
    };

    // ---------- Risk accumulation ----------
    let mut risk_acc = RiskAccumulator::default();

    // -------- Run --------
    for _ in 0..cfg.steps {
        let _ = engine.tick(cfg.user, &mut planner)?;

        // Views
        let aave_user = engine.protocols["aave-v3"].view_user(cfg.user);
        let aave_mkt = engine.protocols["aave-v3"].view_market();

        // Values from views (robust)
        let (dep_val_e18, debt_val_e18, ltv_bps, hf_bps) =
            compute_aave_values_from_views(&aave_user, &aave_mkt);

        // Wallet valuation (sum over tokens we have prices for: ETH, USDT)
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
                            wallet_value_e18.saturating_add(units.saturating_mul(px) / WAD);
                    }
                }
            }
        }

        let net_value_e18 = wallet_value_e18
            .saturating_add(dep_val_e18)
            .saturating_sub(debt_val_e18);

        // risk update
        let drawdown_e18 = risk_acc.update(net_value_e18, hf_bps);

        // optional CSV
        if let Some(w) = risk_csv.as_mut() {
            w.write_record(&[
                engine.ts.saturating_sub(1).to_string(),
                wallet_value_e18.to_string(),
                dep_val_e18.to_string(),
                debt_val_e18.to_string(),
                net_value_e18.to_string(),
                ltv_bps.to_string(),
                hf_bps.to_string(),
                drawdown_e18.to_string(),
            ])?;
            w.flush()?;
        }

        info!(
            "tick step={} ts={} LTV={}bp dep={} debt={} pxETH={}",
            engine.metrics.steps - 1,
            engine.ts.saturating_sub(1),
            ltv_bps,
            dep_val_e18,
            debt_val_e18,
            aave_mkt["reserves"]["1"]["price_e18"]
                .as_str()
                .unwrap_or("?")
        );
    }

    // ---------- Summary ----------
    let s = risk_acc.finalize();

    info!(
        "SUMMARY: ticks={} minHF={}bp maxHF={}bp maxDD={}e18 vol_annual={} sharpe={} sortino={} \
         init_net={}e18 term_net={}e18 pnl={}e18 total_ret={} APR={} APY={} wins={} losses={} win_rate={}",
        s.ticks,
        s.min_hf_bps,
        s.max_hf_bps,
        s.max_drawdown_e18,
        s.vol_annual,
        s.sharpe,
        s.sortino,
        s.initial_net_e18,
        s.terminal_net_e18,
        s.total_pnl_e18,
        s.total_return,
        s.apr,
        s.apy,
        s.wins,
        s.losses,
        s.win_rate
    );

    if let Some(w) = risk_csv.as_mut() {
        // write two footer rows
        w.write_record(&[
            "SUMMARY_META",
            "ticks",
            "minHF_bps",
            "maxHF_bps",
            "maxDD_e18",
            "vol_annual",
            "sharpe",
            "sortino",
            "wins/losses",
            "win_rate",
        ])?;
        w.write_record(&[
            "SUMMARY",
            &s.ticks.to_string(),
            &s.min_hf_bps.to_string(),
            &s.max_hf_bps.to_string(),
            &s.max_drawdown_e18.to_string(),
            &format!("{}", s.vol_annual),
            &format!("{}", s.sharpe),
            &format!("{}", s.sortino),
            &format!("{} / {}", s.wins, s.losses),
            &format!("{}", s.win_rate),
        ])?;

        w.write_record(&[
            "SUMMARY_PNL",
            "initial_net_e18",
            "terminal_net_e18",
            "total_pnl_e18",
            "total_return",
            "APR",
            "APY",
        ])?;
        w.write_record(&[
            "SUMMARY",
            &s.initial_net_e18.to_string(),
            &s.terminal_net_e18.to_string(),
            &s.total_pnl_e18.to_string(),
            &format!("{}", s.total_return),
            &format!("{}", s.apr),
            &format!("{}", s.apy),
        ])?;
        w.flush()?;
    }

    info!(
        "done. steps={} txs_executed={}",
        engine.metrics.steps, engine.metrics.txs_executed
    );
    Ok(())
}
