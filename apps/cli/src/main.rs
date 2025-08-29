use ank_accounting::{Timestamp, TokenId, UserId};
use ank_engine::{Engine, EngineCtx};
use ank_exec::TxBundle;
use ank_strategy_sdk::Strategy;
use anyhow::Result;
use clap::Parser;
use indexmap::IndexMap;
use serde::Deserialize;
use tracing::{info, Level};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Deserialize)]
struct Config {
    steps: u64,
    start_ts: Timestamp,
    user: UserId,
    #[serde(default = "default_log")]
    log_level: String,
    /// Optional CSV for replay; columns: ts,target,market_hint,payload_json
    #[serde(default)]
    events_csv: Option<String>,
}

fn default_log() -> String {
    "INFO".to_string()
}

#[derive(Parser, Debug)]
#[command(name = "ank-cli")]
struct Args {
    /// Path to YAML config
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

    // protocols registry
    let mut protocols: IndexMap<String, Box<dyn ank_protocol::Protocol>> = IndexMap::new();

    // --- Aave config
    let aave = ank_protocol_aave_v3::AaveV3::with_token(
        TokenId(1),
        ank_protocol_aave_v3::ReserveConfig {
            ltv_bps: 8000,
            liq_threshold_bps: 8250,
            price_e18: 2_000_000_000_000_000_000_000u128, // 2000 * 1e18
            variable_rate_ray_per_tick: 1_000_000_000_000_000_000_000u128, // 1e-6 * 1e27
        },
    );
    protocols.insert("aave-v3".into(), Box::new(aave));

    // --- Uniswap V4 single pool (1/2, 30 bps)
    let uni = ank_protocol_uniswap_v4::UniswapV4::new(ank_protocol_uniswap_v4::PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30,
    });
    protocols.insert("uniswap-v4".into(), Box::new(uni));

    // engine
    let mut engine = Engine::new(protocols, cfg.start_ts);

    // seed wallet balances so examples succeed
    engine.balances_mut(cfg.user).set(TokenId(1), 10_000); // token1
    engine.balances_mut(cfg.user).set(TokenId(2), 10_000); // token2

    // optional replay load
    if let Some(path) = cfg.events_csv.as_ref() {
        let evs = ank_replay::load_routed_csv(path)?;
        ank_replay::apply_to_registry(&mut engine.protocols, &evs)?;
        info!("applied {} replay events from {}", evs.len(), path);
    }

    // compose strategies: Aave deposit/borrow + Uni LP + swap
    let mut aave_strat = ank_strategy_examples::AaveLoopOnce::new(TokenId(1), 1_000, 600);
    let mut uni_strat =
        ank_strategy_examples::UniOnce::new(TokenId(1), TokenId(2), 2_000, 2_000, 500);

    let mut planner = move |ctx: EngineCtx| -> Vec<TxBundle> {
        let sctx = ank_strategy_sdk::StrategyCtx {
            ts: ctx.ts,
            step_idx: ctx.step_idx,
        };
        let mut out = Vec::new();
        out.extend(aave_strat.on_step(sctx));
        out.extend(uni_strat.on_step(sctx));
        out
    };

    for _ in 0..cfg.steps {
        let _ = engine.tick(cfg.user, &mut planner)?;
        let bal = engine
            .portfolios
            .get(&cfg.user)
            .cloned()
            .unwrap_or_default();
        info!(
            "user={} ts={} balances={:?}",
            cfg.user,
            engine.ts.saturating_sub(1),
            bal.0
        );
        info!(
            "aave user view: {}",
            engine.protocols["aave-v3"].view_user(cfg.user)
        );
        info!(
            "uni user view : {}",
            engine.protocols["uniswap-v4"].view_user(cfg.user)
        );
        info!(
            "uni market    : {}",
            engine.protocols["uniswap-v4"].view_market()
        );
    }

    info!(
        "done. steps={} txs_executed={}",
        engine.metrics.steps, engine.metrics.txs_executed
    );
    Ok(())
}
