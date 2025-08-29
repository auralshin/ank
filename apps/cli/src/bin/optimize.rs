use anyhow::Result;
use serde::Deserialize;
use std::fs;

// ------- sweep config --------
#[derive(Deserialize)]
struct Sweep {
    sweep: SweepGrid,
}
#[derive(Deserialize)]
struct SweepGrid {
    target_ltv_bps: Vec<u64>,
    band_bps: Vec<u64>,
    initial_deposit_units: Vec<u128>,
}
#[derive(Deserialize)]
struct Objectives {
    lambda: Lambdas,
}
#[derive(Deserialize)]
struct Lambdas {
    risk: f64,
    dd: f64,
    vol: f64,
}

fn main() -> Result<()> {
    let sweep: Sweep = serde_yaml::from_str(&fs::read_to_string("apps/cli/examples/sweep.yaml")?)?;
    let obj: Objectives =
        serde_yaml::from_str(&fs::read_to_string("apps/cli/examples/objectives.yaml")?)?;

    let mut w = csv::Writer::from_path("apps/cli/examples/opt_results.csv")?;
    w.write_record([
        "target_ltv_bps",
        "band_bps",
        "deposit",
        "terminal_net_e18",
        "min_hf_bps",
        "max_dd_e18",
        "vol_annual",
        "score",
    ])?;

    for t in &sweep.sweep.target_ltv_bps {
        for b in &sweep.sweep.band_bps {
            for d in &sweep.sweep.initial_deposit_units {
                let (terminal_net, min_hf, max_dd, vol_annual) = run_one(*t, *b, *d)?;
                // Penalize HF shortfall below 1.0 (10_000 bp)
                let shortfall = (10_000i64 - (min_hf as i64)).max(0) as f64;
                let score = terminal_net as f64
                    - obj.lambda.risk * shortfall * shortfall
                    - obj.lambda.dd * (max_dd as f64)
                    - obj.lambda.vol * vol_annual;
                w.write_record(&[
                    t.to_string(),
                    b.to_string(),
                    d.to_string(),
                    terminal_net.to_string(),
                    min_hf.to_string(),
                    max_dd.to_string(),
                    format!("{}", vol_annual),
                    format!("{}", score),
                ])?;
                w.flush()?;
            }
        }
    }
    println!("wrote apps/cli/examples/opt_results.csv");
    Ok(())
}

fn run_one(target: u64, band: u64, deposit: u128) -> Result<(u128, u64, u128, f64)> {
    // small in-process sim
    use ank_accounting::{TokenId, UserId};
    use ank_engine::{Engine, EngineCtx};
    use ank_exec::{Tx, TxBundle};
    use ank_protocol::Action;
    use indexmap::IndexMap;

    // protocols
    let mut registry: IndexMap<String, Box<dyn ank_protocol::Protocol>> = IndexMap::new();
    let aave = ank_protocol_aave_v3::AaveV3::with_token(
        TokenId(1),
        ank_protocol_aave_v3::ReserveConfig {
            ltv_bps: 8000,
            liq_threshold_bps: 8250,
            price_e18: 2_000_000_000_000_000_000_000u128,
            variable_rate_ray_per_tick: 1_000_000_000_000_000_000_000u128,
            liq_fraction_bps: 5000,
            liq_close_factor_bps: 5000, // 50%
            liq_bonus_bps: 500,         // 5%
            protocol_fee_bps: 0,        // no protocol fee
        },
    );
    registry.insert("aave-v3".into(), Box::new(aave));
    registry.insert(
        "uniswap-v4".into(),
        Box::new(ank_protocol_uniswap_v4::UniswapV4::new(
            ank_protocol_uniswap_v4::PoolConfig {
                token0: TokenId(1),
                token1: TokenId(2),
                fee_bps: 30,
            },
        )),
    );

    let mut engine = Engine::new(registry, 1_725_000_000);
    let user: UserId = 1;
    engine.balances_mut(user).set(TokenId(1), 50_000);
    engine.balances_mut(user).set(TokenId(2), 50_000);

    // simple value-band leverage on token 1
    let lev = (target, band, deposit);
    let mut planner = move |ctx: EngineCtx,
                            prots: &IndexMap<String, Box<dyn ank_protocol::Protocol>>,
                            portfolios: &IndexMap<UserId, ank_accounting::Balances>|
          -> Vec<TxBundle> {
        let mut bundles = Vec::new();
        let (target, band, deposit) = lev;

        let aave_user = prots["aave-v3"].view_user(user);
        let dep_units = aave_user["deposits"]["1"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or(0);
        let debt_units = aave_user["debts"]["1"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or(0);

        if ctx.step_idx == 0 && deposit > 0 && dep_units == 0 {
            bundles.push(TxBundle {
                txs: vec![Tx {
                    to: "aave-v3".into(),
                    action: Action::Custom(serde_json::json!({
                        "kind":"deposit","token":1,"amount": deposit.to_string()
                    })),
                }],
            });
            return bundles;
        }
        if dep_units > 0 {
            let low = target.saturating_sub(band);
            let high = target.saturating_add(band);
            let cur = if dep_units == 0 {
                0
            } else {
                (debt_units.saturating_mul(10_000) / dep_units) as u64
            };
            let mid = (dep_units as u128).saturating_mul(target as u128) / 10_000u128;

            if cur < low {
                let need = mid.saturating_sub(debt_units as u128);
                if need > 0 {
                    bundles.push(TxBundle {
                        txs: vec![Tx {
                            to: "aave-v3".into(),
                            action: Action::Custom(serde_json::json!({
                                "kind":"borrow","token":1,"amount": need.to_string()
                            })),
                        }],
                    });
                }
            } else if cur > high {
                let repay = (debt_units as u128).saturating_sub(mid);
                let wallet = portfolios
                    .get(&user)
                    .map(|b| b.get(TokenId(1)))
                    .unwrap_or(0) as u128;
                let cap = core::cmp::min(repay, wallet);
                if cap > 0 {
                    bundles.push(TxBundle {
                        txs: vec![Tx {
                            to: "aave-v3".into(),
                            action: Action::Custom(serde_json::json!({
                                "kind":"repay","token":1,"amount": cap.to_string()
                            })),
                        }],
                    });
                }
            }
        }
        bundles
    };

    let mut acc = ank_risk::RiskAccumulator::default();
    for _ in 0..24 {
        let _ = engine.tick(user, &mut planner)?;
        let aave_user = engine.protocols["aave-v3"].view_user(user);
        let aave_mkt = engine.protocols["aave-v3"].view_market();
        let (dep_v, debt_v, _ltv, hf) =
            ank_risk::compute_aave_values_from_views(&aave_user, &aave_mkt);

        // wallet value: wallet_units * price_e18 / 1e18
        let price_str = aave_mkt["reserves"]["1"]["price_e18"]
            .as_str()
            .unwrap_or("0");
        let price = price_str.parse::<u128>().unwrap_or(0);
        let wallet_units = engine
            .portfolios
            .get(&user)
            .map(|b| b.get(TokenId(1)))
            .unwrap_or(0) as u128;
        let wallet_val = wallet_units.saturating_mul(price) / 1_000_000_000_000_000_000u128;

        let net = wallet_val.saturating_add(dep_v).saturating_sub(debt_v);
        let _ = acc.update(net, hf);
    }

    let s = acc.finalize();

    // recompute terminal net for return value
    let aave_user = engine.protocols["aave-v3"].view_user(user);
    let aave_mkt = engine.protocols["aave-v3"].view_market();
    let (dep_v, debt_v, _ltv, _hf) =
        ank_risk::compute_aave_values_from_views(&aave_user, &aave_mkt);
    let price = aave_mkt["reserves"]["1"]["price_e18"]
        .as_str()
        .unwrap_or("0")
        .parse::<u128>()
        .unwrap_or(0);
    let wallet_units = engine
        .portfolios
        .get(&user)
        .map(|b| b.get(TokenId(1)))
        .unwrap_or(0) as u128;
    let wallet_val = wallet_units.saturating_mul(price) / 1_000_000_000_000_000_000u128;
    let terminal_net = wallet_val.saturating_add(dep_v).saturating_sub(debt_v);

    Ok((terminal_net, s.min_hf_bps, s.max_drawdown_e18, s.vol_annual))
}
