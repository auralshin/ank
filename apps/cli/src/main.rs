use anyhow::Result;
use clap::Parser;
use indexmap::IndexMap;
use serde::Deserialize;
use tracing::{info, Level};
use tracing_subscriber::EnvFilter;

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_engine::{Engine, EngineCtx};
use ank_exec::{Tx, TxBundle};
use ank_protocol::Action;

#[derive(Debug, Clone, Deserialize)]
struct LeverageCfg {
    /// Borrow token (ETH = 1). Collateral will be wstETH (3) via Lido.
    token: u32,
    initial_deposit_units: u128,
    target_ltv_bps: u64,
    band_bps: u64,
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
    risk_out_csv: Option<String>,
    #[serde(default)]
    leverage: Option<LeverageCfg>,
    #[serde(default)]
    prices_csv: Option<String>, // optional: external oracle CSV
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

    // ---------- Protocols ----------
    let mut protocols: IndexMap<String, Box<dyn ank_protocol::Protocol>> = IndexMap::new();

    // AAVE: start with ETH (1)…
    let mut aave = ank_protocol_aave_v3::AaveV3::with_token(
        TokenId(1),
        ank_protocol_aave_v3::ReserveConfig {
            ltv_bps: 8000,
            liq_threshold_bps: 8250,
            price_e18: 2_000_000_000_000_000_000_000u128, // ETH price
            variable_rate_ray_per_tick: 1_000_000_000_000_000_000_000u128, // ~1e-6 per tick
            liq_fraction_bps: 5000,                       // 50% liquidation
        },
    );
    // …then add wstETH (3). We’ll sync this price to Lido every tick.
    aave.add_token(
        TokenId(3),
        ank_protocol_aave_v3::ReserveConfig {
            ltv_bps: 8000,
            liq_threshold_bps: 8250,
            price_e18: 2_000_000_000_000_000_000_000u128, // initial; will be updated
            variable_rate_ray_per_tick: 1_000_000_000_000_000_000_000u128,
            liq_fraction_bps: 5000,
        },
    );
    protocols.insert("aave-v3".into(), Box::new(aave));

    // LIDO: stake ETH(1) -> wstETH(3)
    let lido = ank_protocol_lido::Lido::new(ank_protocol_lido::LidoConfig {
        token_in: TokenId(1),
        token_out: TokenId(3),
        reward_rate_ray_per_tick: 1_000_000_000_000_000_000_000u128, // ~1e-6 per tick
    });
    protocols.insert("lido".into(), Box::new(lido));

    // Uniswap (kept; optional)
    let uni = ank_protocol_uniswap_v4::UniswapV4::new(ank_protocol_uniswap_v4::PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30,
    });
    protocols.insert("uniswap-v4".into(), Box::new(uni));

    // Engine
    let mut engine = Engine::new(protocols, cfg.start_ts);

    // Seed wallet balances
    engine.balances_mut(cfg.user).set(TokenId(1), 50_000); // ETH
    engine.balances_mut(cfg.user).set(TokenId(2), 50_000);
    engine.balances_mut(cfg.user).set(TokenId(3), 0); // wstETH

    // Optional replay
    if let Some(path) = cfg.events_csv.as_ref() {
        let evs = ank_replay::load_routed_csv(path)?;
        ank_replay::apply_to_registry(&mut engine.protocols, &evs)?;
        info!("applied {} replay events from {}", evs.len(), path);
    }

    // Optional oracle (still supported; used for wallet valuation fallback)
    let oracle: Option<ank_oracle::SimpleOracle> = if let Some(p) = cfg.prices_csv.as_ref() {
        Some(ank_oracle::load_prices_csv(p).map_err(|e| anyhow::anyhow!("{}", e))?)
    } else {
        None
    };

    // Risk CSV writer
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
            "deposits_units",
            "debt_units",
            "drawdown_e18",
        ])?;
        Some(w)
    } else {
        None
    };

    let lev = cfg.leverage.clone();
    let user_id = cfg.user;

    let mut planner = move |ctx: ank_engine::EngineCtx,
                            prots: &IndexMap<String, Box<dyn ank_protocol::Protocol>>,
                            portfolios: &IndexMap<UserId, ank_accounting::Balances>|
          -> Vec<TxBundle> {
        let mut txs: Vec<Tx> = Vec::new();

        // A) Sync Aave wstETH (3) price from Lido ER * ETH price
        let aave_mkt = prots["aave-v3"].view_market();
        let eth_price_e18 = aave_mkt["reserves"]["1"]["price_e18"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or(0);
        let lido_mkt = prots["lido"].view_market();
        let eray = lido_mkt["exchange_rate_ray"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or(ank_math::RAY);
        let exch_wad = eray / 1_000_000_000u128; // RAY→WAD
        let wsteth_price_e18 = wad_mul(eth_price_e18, exch_wad);
        if wsteth_price_e18 > 0 {
            txs.push(Tx {
            to: "aave-v3".into(),
            action: Action::Custom(serde_json::json!({"kind":"set_price","token":3,"price_e18": wsteth_price_e18.to_string()})),
        });
        }

        if let Some(lev) = lev.as_ref() {
            // B) Bootstrap: stake initial ETH at step 0 (no early return)
            if ctx.step_idx == 0 && lev.initial_deposit_units > 0 {
                txs.push(Tx {
                to: "lido".into(),
                action: Action::Custom(serde_json::json!({"kind":"stake","amount": lev.initial_deposit_units.to_string()})),
            });
            }

            // C) Sweep: deposit ALL wallet wstETH to Aave before risk calc
            let wallet_wsteth = portfolios
                .get(&user_id)
                .map(|b| b.get(TokenId(3)))
                .unwrap_or(0) as u128;
            if wallet_wsteth > 0 {
                txs.push(Tx {
                to: "aave-v3".into(),
                action: Action::Custom(serde_json::json!({"kind":"deposit","token":3,"amount": wallet_wsteth.to_string()})),
            });
            }

            // D) LTV control (value-based)
            let aave_user = prots["aave-v3"].view_user(user_id);
            let (dep_val, debt_val, ltv_bps, _hf_bps) =
                ank_risk::compute_aave_values_from_views(&aave_user, &aave_mkt);

            if dep_val > 0 {
                let target = lev.target_ltv_bps;
                let low = target.saturating_sub(lev.band_bps);
                let high = target.saturating_add(lev.band_bps);
                let mid_debt_val = dep_val.saturating_mul(target as u128) / 10_000u128;

                if ltv_bps < low {
                    // Borrow → stake → (auto-deposit next tick)
                    let need_val = mid_debt_val.saturating_sub(debt_val);
                    if need_val > 0 && eth_price_e18 > 0 {
                        let need_eth = wad_div(need_val, eth_price_e18);
                        if need_eth > 0 {
                            txs.push(Tx { to:"aave-v3".into(),
                            action: Action::Custom(serde_json::json!({"kind":"borrow","token":1,"amount": need_eth.to_string()})) });
                            txs.push(Tx { to:"lido".into(),
                            action: Action::Custom(serde_json::json!({"kind":"stake","amount": need_eth.to_string()})) });
                        }
                    }
                } else if ltv_bps > high {
                    // Deleverage to mid: repay using wallet ETH; if insufficient, withdraw+unstake to repay
                    let wallet_eth = portfolios
                        .get(&user_id)
                        .map(|b| b.get(TokenId(1)))
                        .unwrap_or(0) as u128;
                    let repay_need_val = debt_val.saturating_sub(mid_debt_val);
                    let repay_need_eth = if eth_price_e18 > 0 {
                        wad_div(repay_need_val, eth_price_e18)
                    } else {
                        0
                    };

                    // First, repay with wallet ETH
                    let mut planned_repay_eth = core::cmp::min(wallet_eth, repay_need_eth);
                    if planned_repay_eth > 0 {
                        txs.push(Tx { to:"aave-v3".into(),
                        action: Action::Custom(serde_json::json!({"kind":"repay","token":1,"amount": planned_repay_eth.to_string()})) });
                    }

                    // If still short, withdraw wstETH (HF-safe), unstake to ETH, repay more
                    if planned_repay_eth < repay_need_eth {
                        let short_eth = repay_need_eth.saturating_sub(planned_repay_eth);
                        let short_val = wad_mul(short_eth, eth_price_e18);

                        // Compute HF-safe withdraw cap (using liq_threshold):
                        // coll_adj = Σ(dep_i * price_i) * lt_i / 10000
                        // allowed_adj = coll_adj - current_debt_val
                        // for wstETH: adj per 1 unit = price_wst * lt_wst / 10000
                        let (coll_adj, lt_min_bps) = {
                            let mut adj = 0u128;
                            let mut lt_for_wst = 10_000u64;
                            if let (Some(res), Some(deps)) = (
                                aave_mkt.get("reserves").and_then(|v| v.as_object()),
                                aave_user.get("deposits").and_then(|v| v.as_object()),
                            ) {
                                for (k, v) in deps {
                                    let units = parse_units(v);
                                    if let Some(r) = res.get(k) {
                                        let price = r
                                            .get("price_e18")
                                            .and_then(|x| x.as_str())
                                            .and_then(|s| s.parse::<u128>().ok())
                                            .unwrap_or(0);
                                        let lt = r
                                            .get("liq_threshold_bps")
                                            .and_then(|x| x.as_u64())
                                            .unwrap_or(10_000);
                                        let val = wad_mul(units, price);
                                        adj = adj.saturating_add(
                                            val.saturating_mul(lt as u128) / 10_000u128,
                                        );
                                        if k == "3" {
                                            lt_for_wst = lt as u64;
                                        }
                                    }
                                }
                            }
                            (adj, /*lt for wst*/ {
                                aave_mkt["reserves"]["3"]["liq_threshold_bps"]
                                    .as_u64()
                                    .unwrap_or(10_000) as u64
                            })
                        };
                        let allowed_adj = coll_adj.saturating_sub(debt_val);
                        let wst_lt = lt_min_bps as u128;
                        // max withdraw value (in e18) such that HF stays ≥1:
                        // W_max_adj = allowed_adj  ⇒  W_max = allowed_adj * 10000 / lt
                        let max_withdraw_val = if wst_lt == 0 {
                            0
                        } else {
                            allowed_adj.saturating_mul(10_000u128) / wst_lt
                        };
                        let need_withdraw_val = core::cmp::min(short_val, max_withdraw_val);

                        if need_withdraw_val > 0 && wsteth_price_e18 > 0 {
                            // Convert value→shares, cap by actual deposited shares
                            let mut shares_needed = wad_div(need_withdraw_val, wsteth_price_e18);
                            let dep_wst_shares = aave_user["deposits"]["3"]
                                .as_str()
                                .and_then(|s| s.parse::<u128>().ok())
                                .unwrap_or(0);
                            if shares_needed > dep_wst_shares {
                                shares_needed = dep_wst_shares;
                            }

                            if shares_needed > 0 {
                                // Withdraw shares (HF-safe by construction)
                                txs.push(Tx { to:"aave-v3".into(),
                                action: Action::Custom(serde_json::json!({"kind":"withdraw","token":3,"amount": shares_needed.to_string()})) });
                                // Unstake the withdrawn shares → ETH
                                txs.push(Tx { to:"lido".into(),
                                action: Action::Custom(serde_json::json!({"kind":"unstake","shares": shares_needed.to_string()})) });

                                // Conservative repay estimate using ERAY
                                let unstaked_eth_est =
                                    (shares_needed.saturating_mul(eray)) / ank_math::RAY;
                                let repay_cap_eth =
                                    planned_repay_eth.saturating_add(unstaked_eth_est); // plus what we already planned
                                let more_repay_eth = core::cmp::min(
                                    repay_need_eth.saturating_sub(planned_repay_eth),
                                    repay_cap_eth.saturating_sub(planned_repay_eth),
                                );
                                if more_repay_eth > 0 {
                                    txs.push(Tx { to:"aave-v3".into(),
                                    action: Action::Custom(serde_json::json!({"kind":"repay","token":1,"amount": more_repay_eth.to_string()})) });
                                    planned_repay_eth =
                                        planned_repay_eth.saturating_add(more_repay_eth);
                                }
                            }
                        }
                    }
                }
            }
        }

        vec![TxBundle { txs }]
    };

    // ---------- Tick loop + Risk ----------
    let mut risk_acc = ank_risk::RiskAccumulator::default();

    for _ in 0..cfg.steps {
        let _ = engine.tick(cfg.user, &mut planner)?;

        let aave_user = engine.protocols["aave-v3"].view_user(cfg.user);
        let aave_mkt = engine.protocols["aave-v3"].view_market();

        // deposits/debts units (sum across reserves)
        let (sum_dep_units, sum_debt_units) = {
            let parse_all = |key: &str| -> u128 {
                aave_user
                    .get(key)
                    .and_then(|v| v.as_object())
                    .map(|m| m.values().map(parse_units).sum())
                    .unwrap_or(0)
            };
            (parse_all("deposits"), parse_all("debts"))
        };

        // Wallet valuation using oracle if provided; else Aave prices
        let ts1 = engine.ts.saturating_sub(1);
        let mut wallet_value_e18: u128 = 0;
        if let Some(reserves) = aave_mkt.get("reserves").and_then(|v| v.as_object()) {
            if let Some(bals) = engine.portfolios.get(&cfg.user) {
                for (k, r) in reserves.iter() {
                    let tok: u32 = k.parse().unwrap_or(0);
                    let fallback = r
                        .get("price_e18")
                        .and_then(|x| x.as_str())
                        .and_then(|s| s.parse::<u128>().ok())
                        .unwrap_or(0);
                    let px = price_for(&oracle, tok, ts1, fallback);
                    let bal_units = bals.get(TokenId(tok));
                    wallet_value_e18 =
                        wallet_value_e18.saturating_add(wad_mul(bal_units as u128, px));
                }
            }
        }

        let (dep_val0, debt_val0, mut ltv_bps, mut hf_bps) =
            ank_risk::compute_aave_values_from_views(&aave_user, &aave_mkt);

        // If external oracle present, recompute values with it (optional override)
        if let Some(reserves) = aave_mkt.get("reserves").and_then(|v| v.as_object()) {
            let mut dep_v = 0u128;
            let mut debt_v = 0u128;
            if let Some(deps) = aave_user.get("deposits").and_then(|v| v.as_object()) {
                for (k, v) in deps {
                    let tok: u32 = k.parse().unwrap_or(0);
                    let u = parse_units(v);
                    let fb = reserves
                        .get(k)
                        .and_then(|r| r.get("price_e18"))
                        .and_then(|x| x.as_str())
                        .and_then(|s| s.parse::<u128>().ok())
                        .unwrap_or(0);
                    dep_v = dep_v.saturating_add(wad_mul(u, price_for(&oracle, tok, ts1, fb)));
                }
            }
            if let Some(debts) = aave_user.get("debts").and_then(|v| v.as_object()) {
                for (k, v) in debts {
                    let tok: u32 = k.parse().unwrap_or(0);
                    let u = parse_units(v);
                    let fb = reserves
                        .get(k)
                        .and_then(|r| r.get("price_e18"))
                        .and_then(|x| x.as_str())
                        .and_then(|s| s.parse::<u128>().ok())
                        .unwrap_or(0);
                    debt_v = debt_v.saturating_add(wad_mul(u, price_for(&oracle, tok, ts1, fb)));
                }
            }
            if dep_v > 0 || debt_v > 0 {
                let lt = reserves
                    .values()
                    .filter_map(|r| r.get("liq_threshold_bps").and_then(|x| x.as_u64()))
                    .min()
                    .unwrap_or(10_000) as u128;
                ltv_bps = if dep_v == 0 {
                    0
                } else {
                    (debt_v.saturating_mul(10_000) / dep_v) as u64
                };
                hf_bps = if debt_v == 0 {
                    u64::MAX
                } else {
                    ((dep_v.saturating_mul(lt) / 10_000).saturating_mul(10_000) / debt_v) as u64
                };
                // net_value still uses dep_val0/debt_val0 which already include Aave’s updated prices; override if you prefer oracle totals
            }
        }

        let net_value = wallet_value_e18
            .saturating_add(dep_val0)
            .saturating_sub(debt_val0);
        let drawdown_e18 = risk_acc.update(net_value, hf_bps);

        if let Some(w) = risk_csv.as_mut() {
            w.write_record(&[
                ts1.to_string(),
                wallet_value_e18.to_string(),
                dep_val0.to_string(),
                debt_val0.to_string(),
                net_value.to_string(),
                ltv_bps.to_string(),
                hf_bps.to_string(),
                sum_dep_units.to_string(),
                sum_debt_units.to_string(),
                drawdown_e18.to_string(),
            ])?;
            w.flush()?;
        }

        info!(
            "RISK ts={} net={}e18 LTV={}bp HF={}bp dd={}e18",
            ts1, net_value, ltv_bps, hf_bps, drawdown_e18
        );
    }

    // Summary row
    let summary = risk_acc.finalize();
    if let Some(w) = risk_csv.as_mut() {
        w.write_record(&["SUMMARY", "", "", "", "", "", "", "", "", ""])?;
        w.write_record(&[
            "SUMMARY",
            "",
            "",
            "",
            "",
            "", // ltv
            &summary.min_hf_bps.to_string(),
            "",
            "", // dep/debt units
            &summary.max_drawdown_e18.to_string(),
        ])?;
        w.flush()?;
    }
    info!(
        "SUMMARY ticks={} minHF={}bp maxHF={}bp maxDD={}e18 vol_e18={}",
        summary.ticks,
        summary.min_hf_bps,
        summary.max_hf_bps,
        summary.max_drawdown_e18,
        summary.vol_e18
    );

    info!(
        "done. steps={} txs_executed={}",
        engine.metrics.steps, engine.metrics.txs_executed
    );
    Ok(())
}

fn parse_units(v: &serde_json::Value) -> u128 {
    match v {
        serde_json::Value::String(s) => s.parse::<u128>().unwrap_or(0),
        serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
        _ => 0,
    }
}

fn price_for(
    oracle: &Option<ank_oracle::SimpleOracle>,
    tok: u32,
    ts: u64,
    fallback_e18: u128,
) -> u128 {
    if let Some(o) = oracle.as_ref() {
        if let Some((_t, px)) = o.latest_at(&tok.to_string(), ts) {
            return px;
        }
    }
    fallback_e18
}

fn wad_mul(a: u128, b: u128) -> u128 {
    if a == 0 || b == 0 {
        return 0;
    }
    a.saturating_mul(b) / 1_000_000_000_000_000_000u128
}

fn wad_div(a_e18: u128, price_e18: u128) -> u128 {
    if price_e18 == 0 {
        return 0;
    }
    a_e18.saturating_mul(1_000_000_000_000_000_000u128) / price_e18
}
