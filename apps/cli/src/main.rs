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
    prices_csv: Option<String>, // NEW: oracle CSV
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

    // protocols
    let mut protocols: IndexMap<String, Box<dyn ank_protocol::Protocol>> = IndexMap::new();
    let aave = ank_protocol_aave_v3::AaveV3::with_token(
        TokenId(1),
        ank_protocol_aave_v3::ReserveConfig {
            ltv_bps: 8000,
            liq_threshold_bps: 8250,
            price_e18: 2_000_000_000_000_000_000_000u128,
            variable_rate_ray_per_tick: 1_000_000_000_000_000_000_000u128,
            liq_fraction_bps: 5000, // 50% liquidation when HF<1.0
        },
    );
    protocols.insert("aave-v3".into(), Box::new(aave));

    let uni = ank_protocol_uniswap_v4::UniswapV4::new(ank_protocol_uniswap_v4::PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30,
    });
    protocols.insert("uniswap-v4".into(), Box::new(uni));

    // engine
    let mut engine = Engine::new(protocols, cfg.start_ts);

    // seed wallet balances
    engine.balances_mut(cfg.user).set(TokenId(1), 50_000);
    engine.balances_mut(cfg.user).set(TokenId(2), 50_000);

    // optional replay
    if let Some(path) = cfg.events_csv.as_ref() {
        let evs = ank_replay::load_routed_csv(path)?;
        ank_replay::apply_to_registry(&mut engine.protocols, &evs)?;
        info!("applied {} replay events from {}", evs.len(), path);
    }

    // oracle
    let oracle: Option<ank_oracle::SimpleOracle> = if let Some(p) = cfg.prices_csv.as_ref() {
        Some(ank_oracle::load_prices_csv(p).map_err(|e| anyhow::anyhow!("{}", e))?)
    } else {
        None
    };

    // risk CSV writer (+ extra columns)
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

    // leverage controller (wallet-aware)
    let lev = cfg.leverage.clone();
    let user_id = cfg.user;

    let mut planner = move |ctx: EngineCtx,
                            prots: &IndexMap<String, Box<dyn ank_protocol::Protocol>>,
                            portfolios: &IndexMap<UserId, ank_accounting::Balances>|
          -> Vec<TxBundle> {
        let mut bundles: Vec<TxBundle> = Vec::new();
        if let Some(lev) = lev.as_ref() {
            let token = TokenId(lev.token);
            let aave_user = prots["aave-v3"].view_user(user_id);

            let (dep_units, debt_units) = {
                let parse_map = |key: &str| -> u128 {
                    aave_user
                        .get(key)
                        .and_then(|m| m.get(&lev.token.to_string()))
                        .map(|v| match v {
                            serde_json::Value::String(s) => s.parse::<u128>().unwrap_or(0),
                            serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
                            _ => 0,
                        })
                        .unwrap_or(0)
                };
                (parse_map("deposits"), parse_map("debts"))
            };

            if ctx.step_idx == 0 && lev.initial_deposit_units > 0 && dep_units == 0 {
                bundles.push(TxBundle { txs: vec![Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(serde_json::json!({
                        "kind":"deposit","token": lev.token, "amount": lev.initial_deposit_units.to_string()
                    })),
                }]});
                return bundles;
            }

            if dep_units > 0 {
                let target = lev.target_ltv_bps;
                let low = target.saturating_sub(lev.band_bps);
                let high = target.saturating_add(lev.band_bps);
                let cur_ltv_bps = if dep_units == 0 {
                    0
                } else {
                    (debt_units.saturating_mul(10_000) / dep_units) as u64
                };
                let mid_debt_units =
                    (dep_units as u128).saturating_mul(target as u128) / 10_000u128;

                if cur_ltv_bps < low {
                    let need = mid_debt_units.saturating_sub(debt_units as u128);
                    if need > 0 {
                        bundles.push(TxBundle { txs: vec![Tx {
                            to: "aave-v3".into(),
                            action: Action::Custom(serde_json::json!({"kind":"borrow","token": lev.token, "amount": need.to_string()})),
                        }]});
                    }
                } else if cur_ltv_bps > high {
                    let repay = (debt_units as u128).saturating_sub(mid_debt_units);
                    if repay > 0 {
                        let wallet_units =
                            portfolios.get(&user_id).map(|b| b.get(token)).unwrap_or(0) as u128;
                        let repay_cap = core::cmp::min(repay, wallet_units);
                        if repay_cap > 0 {
                            bundles.push(TxBundle { txs: vec![Tx {
                                to: "aave-v3".into(),
                                action: Action::Custom(serde_json::json!({"kind":"repay","token": lev.token, "amount": repay_cap.to_string()})),
                            }]});
                        }
                    }
                }
            }
        }
        bundles
    };

    // tick loop with RiskAccumulator + drawdown
    let mut risk_acc = ank_risk::RiskAccumulator::default();

    for _ in 0..cfg.steps {
        let _ = engine.tick(cfg.user, &mut planner)?;

        let aave_user = engine.protocols["aave-v3"].view_user(cfg.user);
        let aave_mkt = engine.protocols["aave-v3"].view_market();

        // deposits/debts units (sum across reserves, strings)
        let (sum_dep_units, sum_debt_units) = {
            let parse_all = |key: &str| -> u128 {
                aave_user
                    .get(key)
                    .and_then(|m| m.as_object())
                    .map(|map| {
                        map.values()
                            .map(|v| match v {
                                serde_json::Value::String(s) => s.parse::<u128>().unwrap_or(0),
                                serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
                                _ => 0,
                            })
                            .sum()
                    })
                    .unwrap_or(0)
            };
            (parse_all("deposits"), parse_all("debts"))
        };

        // wallet valuation using oracle if available; fall back to Aave price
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

        // if oracle present, override valuation using oracle price for each reserve key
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
                // recompute ratios with oracle values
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
                // overwrite values
                let _ = (dep_val0, debt_val0); // silence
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
            "", // net
            "", // ltv
            &summary.min_hf_bps.to_string(),
            "", // dep units
            "", // debt units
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
    (a.saturating_mul(b)) / 1_000_000_000_000_000_000u128
}
