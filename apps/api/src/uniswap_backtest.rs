use ank_math::{tick_math, Q96};
use anyhow::{anyhow, Result};
use indexmap::IndexMap;

use ank_accounting::{Balances, TokenId, UserId};
use ank_engine::{Engine, EngineCtx};
use ank_exec::{Tx, TxBundle};
use ank_protocol::{Action, Protocol};
use ank_risk::{compute_uniswap_values_from_views, RiskAccumulator};
use serde_json::json;
use std::collections::HashMap;

use crate::mock_subgraph::{MockSubgraphProvider, UserPositionData};
use crate::registry::build_registry;
use crate::types::*;
use crate::uniswap_strategy::create_uniswap_strategy;

// Helper functions for consistent USD/e18 conversion
#[inline]
fn usd_to_e18(x: f64) -> u128 {
    if !x.is_finite() || x <= 0.0 {
        return 0;
    }
    let y = x * 1e18;
    if y >= (u128::MAX as f64) {
        u128::MAX
    } else {
        y.round() as u128
    }
}

#[inline]
fn e18_to_usd(x: u128) -> f64 {
    x as f64 / 1e18
}

// Correct price → sqrtPriceX96 conversion with decimals
#[inline]
fn encode_sqrt_price_x96_from_human_price(price_1_per_0_human: f64, dec0: u8, dec1: u8) -> u128 {
    // price_raw = P_h * 10^(dec1 - dec0)
    let exp = (dec1 as i32) - (dec0 as i32);
    let price_raw = price_1_per_0_human * 10f64.powi(exp);
    let sqrtp = price_raw.sqrt();
    // Q96 is u128 = 2^96
    ((sqrtp * (Q96 as f64)).floor()) as u128
}

#[inline]
fn tick_from_human_price(price_1_per_0_human: f64, dec0: u8, dec1: u8) -> i32 {
    let spx96 = encode_sqrt_price_x96_from_human_price(price_1_per_0_human, dec0, dec1);
    tick_math::get_tick_at_sqrt_ratio(spx96).expect("tick_from_human_price")
}

// floor-align to spacing even for negative ticks
#[inline]
fn align_tick(tick: i32, spacing: i32) -> i32 {
    let r = tick.rem_euclid(spacing);
    tick - r
}

pub async fn run_uniswap_backtest(req: UniswapBacktestRequest) -> Result<UniswapBacktestResponse> {
    // Run the CPU-bound work in a blocking thread
    tokio::task::spawn_blocking(move || run_uniswap_backtest_sync(req))
        .await
        .map_err(|e| anyhow!("Task join error: {}", e))?
}

fn run_uniswap_backtest_sync(req: UniswapBacktestRequest) -> Result<UniswapBacktestResponse> {
    // 1) Build initial state similar to backtest.rs
    let registry = build_registry();

    let mut portfolios = IndexMap::new();
    let mut b = Balances::default();
    for (&tok_id, &amt) in &req.initial_wallet {
        b.set(TokenId(tok_id), amt);
    }
    portfolios.insert(req.user, b);

    let mut engine = Engine::new(registry, req.start_ts);
    engine.portfolios = portfolios;

    let user_id = req.user;

    // Resolve token ids (e.g., WETH/USDC) from request tokens map
    let token0_id = TokenId(*req.tokens.get("WETH").unwrap_or(&req.pool_config.token0));
    let token1_id = TokenId(*req.tokens.get("USDC").unwrap_or(&req.pool_config.token1));

    // 2) Check Uniswap protocol exists and initialize pool price
    if !engine.protocols.contains_key("uniswap-v3") {
        return Err(anyhow!("Uniswap V3 protocol not found in registry"));
    }

    // 3) Initialize pool to correct price ($3000) before simulation starts

    // 3) Initialize risk accumulator following AAVE pattern
    let mut risk_accumulator = RiskAccumulator::default();

    // 4) Initialize market data provider based on configuration
    // This will use real subgraph data, price feeds, or mock data based on config
    let mut market_data_provider = create_market_data_provider(req.market_data_config.clone())?;

    // 5) Track initial portfolio value for IL calculations
    let initial_token0_balance = req.initial_wallet.get(&token0_id.0).copied().unwrap_or(0);
    let initial_token1_balance = req.initial_wallet.get(&token1_id.0).copied().unwrap_or(0);

    // Initialize pool price to correct value before the loop
    if let Some(proto) = engine.protocols.get_mut("uniswap-v3") {
        let market_mid = match &req.market_data_config {
            MarketDataConfig::Mock { base_price, .. } => *base_price,
            // Fallback when using other sources
            _ => 3000.0,
        };

        let sqrt_init = encode_sqrt_price_x96_from_human_price(market_mid, 18, 6);

        // Initialize the pool with the correct sqrtPriceX96
        let _ = proto.execute(
            req.start_ts,
            req.user,
            Action::Custom(json!({
                "kind": "initialize_pool",
                "token0": req.pool_config.token0,
                "token1": req.pool_config.token1,
                "fee_tier": req.pool_config.fee_tier,
                "sqrt_price_x96": sqrt_init.to_string()
            })),
        );

        tracing::info!(price_usd = market_mid, sqrt_price_x96 = %sqrt_init, "initialized uniswap-v3 pool");
    }

    // 5) Run simulation
    let span = req.end_ts.saturating_sub(req.start_ts);
    let time_step = std::cmp::max(1, (span + req.steps - 1) / req.steps);
    let mut snapshots = Vec::new();
    let mut step_results = Vec::new();
    let mut did_provide_liquidity = false; // Track to prevent re-minting every tick

    // Instantiate chosen Uniswap strategy (supports V4Hook, Bunni, Kyber, etc.)
    let mut strategy = create_uniswap_strategy(&req.strategy);
    let mut last_rebalance_ts: Option<u64> = None;
    // v4-hook valuation shim: dynamic fee scale (1.0 = baseline v3 fee accrual)
    let mut fee_scale: f64 = 1.0;
    // Uniswap fee units are in 1e-6; convert to bps baseline (e.g., 3000 -> 30 bps)
    let base_fee_bps: f64 = (req.pool_config.fee_tier as f64) / 100.0;
    let mut last_hook_events: Vec<String> = Vec::new();

    for step in 0..req.steps {
        let current_time = req.start_ts + step * time_step;

        // Generate market data using the configured provider
        let market_data = market_data_provider.get_market_data(current_time, None)?;

        // Execute strategy outside the planner to construct desired transactions
        let mut action = StrategyAction::Hold;
        let mut pending_bundles: Vec<TxBundle> = Vec::new();

        // Try running the high-level strategy API; fall back to simple logic if it errors
        match strategy.execute_tick(
            &engine,
            &req,
            &market_data,
            step == 0,
            current_time,
            &mut last_rebalance_ts,
        ) {
            Ok(txs) => {
                // Map returned Txs to engine-recognized bundles
                // - Route everything to "uniswap-v3" since that's the available protocol implementation
                // - Translate a subset of hook/CL instructions into supported actions when possible
                for tx in txs.into_iter() {
                    let mut v = match tx.action {
                        Action::Custom(v) => v,
                        _ => serde_json::Value::Null,
                    };

                    // Detect hook-only operations for reporting; skip engine execution
                    let maybe_kind = v.get("kind").and_then(|k| k.as_str()).unwrap_or("");
                    let is_hook_op = matches!(
                        maybe_kind,
                        "initialize_hook"
                            | "update_fee"
                            | "auto_rebalance"
                            | "oracle_update"
                            | "initialize_bunni_curve"
                            | "add_bunni_liquidity"
                            | "update_bunni_curve"
                            | "initialize_kyber_dmm"
                            | "add_kyber_liquidity"
                            | "update_kyber_params"
                            | "kyber_emergency_rebalance"
                    );
                    if is_hook_op {
                        // Update valuation shim state for supported hook ops
                        if maybe_kind == "update_fee" {
                            // Accept decimal (<=1.0) or raw bps (>1.0) or integer bps
                            let new_fee_bps =
                                if let Some(x) = v.get("new_fee").and_then(|n| n.as_f64()) {
                                    if x <= 1.0 {
                                        x * 10_000.0
                                    } else {
                                        x
                                    }
                                } else if let Some(x) = v.get("new_fee").and_then(|n| n.as_i64()) {
                                    x as f64
                                } else {
                                    0.0
                                };

                            if new_fee_bps > 0.0 && base_fee_bps > 0.0 {
                                fee_scale = (new_fee_bps / base_fee_bps).clamp(0.1, 10.0);
                                last_hook_events.push(format!(
                                    "update_fee: {:.2} bps (scale {:.3}x)",
                                    new_fee_bps, fee_scale
                                ));
                            }
                        }
                        if maybe_kind == "auto_rebalance" {
                            last_hook_events.push("auto_rebalance".to_string());
                        }
                        action = StrategyAction::HookAction {
                            hook_type: maybe_kind.to_string(),
                            parameters: std::collections::HashMap::new(),
                        };
                        // Do not push to engine; these are simulated hook side-effects
                        continue;
                    }

                    // Translate concentrated-liquidity to the engine's v3 mint action
                    if maybe_kind == "add_concentrated_liquidity" {
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert(
                                "kind".to_string(),
                                serde_json::Value::String("mint_position".to_string()),
                            );
                            if let Some(lower) = obj.remove("lower_tick") {
                                obj.insert("tick_lower".to_string(), lower);
                            }
                            if let Some(upper) = obj.remove("upper_tick") {
                                obj.insert("tick_upper".to_string(), upper);
                            }
                            if let Some(a0) = obj.remove("amount0") {
                                obj.insert("amount0_desired".to_string(), a0);
                            }
                            if let Some(a1) = obj.remove("amount1") {
                                obj.insert("amount1_desired".to_string(), a1);
                            }
                            obj.entry("deadline".to_string())
                                .or_insert(serde_json::Value::Number(serde_json::Number::from(
                                    current_time + 3600,
                                )));
                        }
                        action = StrategyAction::AddLiquidity {
                            amount_usd: 0.0,
                            range_lower: market_data.current_price, // informational only
                            range_upper: market_data.current_price,
                        };
                    } else if maybe_kind == "remove_concentrated_liquidity" {
                        action = StrategyAction::RemoveLiquidity { percentage: 100.0 };
                        continue;
                    } else if maybe_kind == "add_liquidity" {
                        action = StrategyAction::AddLiquidity {
                            amount_usd: 0.0,
                            range_lower: 0.0,
                            range_upper: 0.0,
                        };
                    }

                    // Route to uniswap-v3 protocol
                    pending_bundles.push(TxBundle {
                        txs: vec![Tx {
                            to: "uniswap-v3".to_string(),
                            action: Action::Custom(v),
                        }],
                    });
                }
            }
            Err(_) => {
                // Fall back to simple one-time LP minting if strategy trait path errors
                let market_data_clone = market_data.clone();
                let req_clone = req.clone();
                let mut fallback_action = StrategyAction::Hold;
                let mut planner = |ctx: EngineCtx,
                                   protocols: &IndexMap<String, Box<dyn Protocol>>,
                                   portfolios: &IndexMap<UserId, Balances>|
                 -> Vec<TxBundle> {
                    if let Some(balances) = portfolios.get(&user_id) {
                        let mut should_provide = false;
                        if let Some(uni) = protocols.get("uniswap-v3") {
                            let uv = uni.view_user(user_id);
                            let position_count = uv
                                .get("positions")
                                .and_then(|p| p.as_array())
                                .map(|a| a.len())
                                .unwrap_or(0);
                            should_provide = position_count == 0 && !did_provide_liquidity;
                        }
                        if should_provide {
                            let strategy_result = execute_uniswap_strategy_logic(
                                ctx,
                                balances,
                                &req_clone,
                                &market_data_clone,
                            );
                            fallback_action = strategy_result.0;
                            did_provide_liquidity = true;
                            return strategy_result.1;
                        }
                    }
                    vec![]
                };
                let _ = engine.tick(user_id, &mut planner)?;
                action = fallback_action;
            }
        }

        // If we have pending bundles from the high-level strategy path, execute them this tick
        if !pending_bundles.is_empty() {
            let mut dispatched = false;
            let mut planner = |_ctx: EngineCtx,
                               _protocols: &IndexMap<String, Box<dyn Protocol>>,
                               _portfolios: &IndexMap<UserId, Balances>|
             -> Vec<TxBundle> {
                if dispatched {
                    return Vec::new();
                }
                dispatched = true;
                pending_bundles.clone()
            };
            let _ = engine.tick(user_id, &mut planner)?;
        }

        // Calculate portfolio value using both protocol views and wallet balances
        let current_token0_balance = engine.portfolios.get(&user_id).unwrap().get(token0_id);
        let current_token1_balance = engine.portfolios.get(&user_id).unwrap().get(token1_id);

        // Calculate current portfolio value consistently in USD-e18
        let current_eth_price = market_data.current_price;

        // Wallet in USD (f64)
        let wallet_usd_f = (current_token0_balance as f64 / 1e18) * current_eth_price
            + (current_token1_balance as f64 / 1e18);

        // Get liquidity position value from protocol (already in USD-e18)
        let (
            protocol_liquidity_val_e18,
            protocol_fees_e18_raw,
            _utilization_bps,
            position_health_bps,
        ) = if let Some(uniswap_protocol) = engine.protocols.get("uniswap-v3") {
            let uniswap_user = uniswap_protocol.view_user(user_id);
            let mut uniswap_market_for_valuation = uniswap_protocol.view_market();

            // Debug: check if positions exist and their details
            let position_count = uniswap_user
                .get("positions")
                .and_then(|p| p.as_array())
                .map(|a| a.len())
                .unwrap_or(0);

            if position_count > 0 {
                if let Some(positions) = uniswap_user.get("positions").and_then(|p| p.as_array()) {
                    if let Some(pos) = positions.get(0) {
                        let liquidity =
                            pos.get("liquidity").and_then(|l| l.as_str()).unwrap_or("0");
                        let tick_lower =
                            pos.get("tick_lower").and_then(|t| t.as_i64()).unwrap_or(0);
                        let tick_upper =
                            pos.get("tick_upper").and_then(|t| t.as_i64()).unwrap_or(0);
                        tracing::debug!(
                            "step {}: pos[0] liq={}, ticks={}..{}",
                            step,
                            liquidity,
                            tick_lower,
                            tick_upper
                        );
                    }
                }
            }

            // Override sqrt_price_x96 to use current market price from market_data
            // This is for mark-to-market valuation independent of pool state
            let spx96_now = encode_sqrt_price_x96_from_human_price(current_eth_price, 18, 6);

            if let Some(market_obj) = uniswap_market_for_valuation.as_object_mut() {
                market_obj.insert(
                    "sqrt_price_x96".to_string(),
                    serde_json::Value::String(spx96_now.to_string()),
                );
            }

            // Debug: check sqrt_price_x96
            if let Some(sqrt_price) = uniswap_market_for_valuation.get("sqrt_price_x96") {
                tracing::debug!(
                    "step {}: sqrtP {} (valuation override for ${:.2})",
                    step,
                    sqrt_price,
                    current_eth_price
                );
            }

            let result =
                compute_uniswap_values_from_views(&uniswap_user, &uniswap_market_for_valuation);
            tracing::debug!("step {}: liq_e18={}, fees_e18={}", step, result.0, result.1);
            result
        } else {
            (0, 0, 0, 1_000_000)
        };

        // Apply v4-hook valuation shim: scale fees by dynamic fee factor
        let protocol_fees_e18 = ((protocol_fees_e18_raw as f64) * fee_scale) as u128;

        // Convert wallet to e18 and sum with protocol value
        let wallet_usd_e18 = usd_to_e18(wallet_usd_f);
        let total_usd_e18 = wallet_usd_e18
            .saturating_add(protocol_liquidity_val_e18)
            .saturating_add(protocol_fees_e18);

        // Debug output
        tracing::debug!(
            "step {}: wallet=${:.2}, wallet_e18={}, liq_e18={}, total_e18={}",
            step,
            wallet_usd_f,
            wallet_usd_e18,
            protocol_liquidity_val_e18,
            total_usd_e18
        );

        // For display, convert back to USD f64
        let portfolio_value_usd = e18_to_usd(total_usd_e18);
        let fees_earned_usd = e18_to_usd(protocol_fees_e18);

        // Calculate Impermanent Loss correctly: HODL value - Portfolio value at current price
        // HODL baseline: value the ORIGINAL wallet amounts at current price
        let hodl_value_usd = (initial_token0_balance as f64 / 1e18) * current_eth_price
            + (initial_token1_balance as f64 / 1e18);

        // IL = HODL value - actual portfolio value (both at current price)
        let il_usd = hodl_value_usd - portfolio_value_usd;
        let il_percentage = if hodl_value_usd > 0.0 {
            (il_usd / hodl_value_usd) * 100.0
        } else {
            0.0
        };

        // Calculate position delta (change from last step)
        let position_delta_usd = portfolio_value_usd
            - step_results
                .last()
                .map(|r: &UniswapStepResult| r.portfolio_value_usd)
                .unwrap_or(0.0);

        // Debug output for first few steps
        if step < 3 {
            tracing::debug!(
                step,
                eth_price = current_eth_price,
                hodl = hodl_value_usd,
                portfolio = portfolio_value_usd,
                il = il_usd,
                il_pct = il_percentage,
                init_eth = initial_token0_balance as f64 / 1e18,
                init_usdc = initial_token1_balance as f64 / 1e18,
                cur_eth = current_token0_balance as f64 / 1e18,
                cur_usdc = current_token1_balance as f64 / 1e18,
                "valuation snapshot"
            );
        }

        // Update risk accumulator with e18 values (no extra multiply)
        risk_accumulator.update(current_time, total_usd_e18, position_health_bps);

        // Record step result
        step_results.push(UniswapStepResult {
            timestamp: current_time,
            market_data: market_data.clone(),
            action,
            portfolio_value_usd,
            fees_earned: fees_earned_usd,
            gas_cost: {
                let gas_per_tx = req
                    .simulation
                    .as_ref()
                    .map(|s| s.gas_usd_per_tx)
                    .unwrap_or(0.0);
                gas_per_tx * (pending_bundles.len() as f64)
            },
            il_percentage,
            position_delta: position_delta_usd,
        });

        // Record snapshot
        let hook_fee_bps_applied = base_fee_bps * fee_scale;
        snapshots.push(UniswapSnapshot {
            ts: current_time,
            engine_step: step,
            market_data,
            portfolio_value_usd,
            lp_token_balance: 0, // Simplified
            token0_balance: current_token0_balance,
            token1_balance: current_token1_balance,
            fees_earned_usd,
            impermanent_loss_usd: il_usd,
            total_pnl_usd: portfolio_value_usd - hodl_value_usd, // PnL vs HODL strategy
            hook_fee_bps_applied,
            hook_events: std::mem::take(&mut last_hook_events),
        });
    }

    // 5) Create summary from risk accumulator following AAVE pattern
    let time_step_seconds = time_step; // use the exact step used in the loop
    let summary = create_uniswap_summary_from_risk_accumulator(
        risk_accumulator,
        time_step_seconds,
        &snapshots,
    );

    // Calculate performance metrics from the step results
    let performance_metrics =
        calculate_performance_metrics(&step_results, &snapshots, req.steps, time_step);

    Ok(UniswapBacktestResponse {
        snapshots,
        summary,
        performance_metrics,
        step_results,
        success: true,
        message: "Backtest completed successfully".to_string(),
    })
}

fn execute_uniswap_strategy_logic(
    _ctx: EngineCtx,
    balances: &Balances,
    req: &UniswapBacktestRequest,
    market_data: &MarketData,
) -> (StrategyAction, Vec<TxBundle>) {
    // Simple strategy: provide liquidity if we have tokens
    let token0_balance = balances.get(TokenId(1)); // WETH
    let token6_balance = balances.get(TokenId(6)); // USDC

    // If we have both tokens, provide liquidity
    if token0_balance > 1000 && token6_balance > 1000 {
        let spacing = req.pool_config.tick_spacing as i32;
        let amount0 = token0_balance / 2;
        let amount1 = token6_balance / 2;

        // Use correct tick calculation from human price
        let current_tick = tick_from_human_price(market_data.current_price, 18, 6);
        let mid = align_tick(current_tick, spacing);
        let width = 10 * spacing;
        let (tick_lower, tick_upper) = (mid - width, mid + width);

        // Create liquidity transaction bundle
        let bundle = TxBundle {
            txs: vec![Tx {
                to: "uniswap-v3".to_string(),
                action: Action::Custom(json!({
                    "kind": "mint_position",
                    "token0": 1,
                    "token1": 6,
                    "amount0_desired": amount0.to_string(),
                    "amount1_desired": amount1.to_string(),
                    "tick_lower": tick_lower,
                    "tick_upper": tick_upper,
                    "deadline": _ctx.ts + 3600
                })),
            }],
        };

        return (
            StrategyAction::AddLiquidity {
                amount_usd: (amount0 as f64 / 1e18) * market_data.current_price
                    + (amount1 as f64 / 1e18),
                range_lower: market_data.current_price * 0.95,
                range_upper: market_data.current_price * 1.05,
            },
            vec![bundle],
        );
    }

    (StrategyAction::Hold, vec![])
}

/// Create appropriate market data provider based on configuration
///
/// Data Source Options:
/// 1. Mock: Simulated realistic market data for testing
/// 2. Subgraph: Real historical data from Uniswap V3 subgraph (TODO: implement)
/// 3. Hybrid: Real price feeds + simulated liquidity data (TODO: implement)
fn create_market_data_provider(config: MarketDataConfig) -> Result<Box<dyn MarketDataProvider>> {
    match config {
        MarketDataConfig::Mock { .. } => Ok(Box::new(MockSubgraphProvider::new(config))),
        MarketDataConfig::Subgraph {
            subgraph_url,
            pool_address,
            ..
        } => {
            // TODO: Implement SubgraphDataProvider that:
            // - Queries historical swap events from Uniswap V3 subgraph
            // - Fetches mint/burn liquidity events
            // - Calculates real price movements and volume
            // - Uses actual tick data and liquidity distribution
            tracing::warn!("subgraph provider not yet implemented; using mock data");
            tracing::info!(%subgraph_url, %pool_address);
            Ok(Box::new(MockSubgraphProvider::new(
                MarketDataConfig::Mock {
                    base_price: 3000.0,
                    volatility: 0.02,
                    volume_pattern: "realistic".to_string(),
                    liquidity_depth: 50_000_000.0,
                    seed: Some(0),
                },
            )))
        }
        MarketDataConfig::Hybrid {
            real_price_feed, ..
        } => {
            // TODO: Implement HybridDataProvider that:
            // - Fetches real ETH prices from Chainlink, CoinGecko, or DEX aggregators
            // - Simulates realistic liquidity and volume based on price movements
            // - Combines real price action with modeled market microstructure
            tracing::warn!("hybrid provider not yet implemented; using mock data");
            tracing::info!(%real_price_feed, "using real price data with simulated liquidity");
            Ok(Box::new(MockSubgraphProvider::new(
                MarketDataConfig::Mock {
                    base_price: 3000.0,
                    volatility: 0.02,
                    volume_pattern: "realistic".to_string(),
                    liquidity_depth: 50_000_000.0,
                    seed: Some(0),
                },
            )))
        }
    }
}

/// Trait for different market data sources
trait MarketDataProvider {
    fn get_market_data(
        &mut self,
        timestamp: u64,
        user_data: Option<UserPositionData>,
    ) -> Result<MarketData>;
}

impl MarketDataProvider for MockSubgraphProvider {
    fn get_market_data(
        &mut self,
        timestamp: u64,
        user_data: Option<UserPositionData>,
    ) -> Result<MarketData> {
        // Call the struct's inherent method, not the trait method
        MockSubgraphProvider::get_market_data(self, timestamp, user_data)
    }
}

fn generate_market_data(
    step: f64,
    _req: &UniswapBacktestRequest,
    previous_price: f64,
) -> MarketData {
    // Simple price simulation
    let base_price = 3000.0; // ETH price in USDC
    let volatility = 0.02;
    let price_change = (step * 0.1).sin() * volatility;
    let current_price = base_price * (1.0 + price_change);

    MarketData {
        timestamp: (step as u64) * 3600, // 1 hour steps
        current_price,
        previous_price, // Use actual previous price
        oracle_price: current_price,
        volume_24h: 1_000_000.0,
        liquidity_usd: 50_000_000.0,
        volatility,
        price_impact_bps: 10,

        // User-specific data
        user_lp_balance: 0,
        position_entry_price: current_price,
        position_id: 1,
        total_value_usd: 0.0,
        il_percentage: 0.0,

        // Hook-specific data
        fee_tier_dynamic: 0.003,
        amplification_current: 1.0,
        curve_price: current_price,
    }
}

fn calculate_portfolio_value(
    engine: &Engine,
    user_id: UserId,
    _tokens: &HashMap<String, u32>,
) -> Result<f64> {
    let balances = engine.portfolios.get(&user_id).unwrap();
    let eth_balance = balances.get(TokenId(1)) as f64;
    let usdc_balance = balances.get(TokenId(6)) as f64;

    // Simple valuation: ETH at $3000, USDC at $1
    let total_value = eth_balance / 1e18 * 3000.0 + usdc_balance / 1e18;
    Ok(total_value)
}

fn calculate_performance_metrics(
    step_results: &[UniswapStepResult],
    snapshots: &[UniswapSnapshot],
    total_steps: u64,
    time_step_seconds: u64,
) -> UniswapPerformanceMetrics {
    if step_results.len() < 2 {
        return UniswapPerformanceMetrics::default();
    }

    // Calculate per-step returns
    let mut returns = Vec::new();
    for i in 1..step_results.len() {
        let prev_value = step_results[i - 1].portfolio_value_usd;
        let curr_value = step_results[i].portfolio_value_usd;

        if prev_value > 0.0 {
            let return_pct = (curr_value / prev_value) - 1.0;
            returns.push(return_pct);
        }
    }

    if returns.is_empty() {
        return UniswapPerformanceMetrics::default();
    }

    // Calculate basic statistics
    let mean_return = returns.iter().sum::<f64>() / returns.len() as f64;
    let variance = returns
        .iter()
        .map(|r| (r - mean_return).powi(2))
        .sum::<f64>()
        / returns.len() as f64;
    let volatility_per_step = variance.sqrt();

    // Annualize based on actual time step, with guards for ultra-short runs
    let seconds_per_year = 365.25 * 24.0 * 3600.0;
    let simulation_seconds = total_steps * time_step_seconds;
    let simulation_days = simulation_seconds as f64 / (24.0 * 3600.0);

    // For very short simulations (< 1 day), cap the annualization to avoid explosive numbers
    let volatility_annualized = if simulation_days >= 1.0 {
        let steps_per_year = seconds_per_year / time_step_seconds as f64;
        let annualization_factor = steps_per_year.sqrt();
        volatility_per_step * annualization_factor
    } else {
        // For ultra-short runs, avoid explosive annualization
        volatility_per_step
    };

    // Calculate total return
    let initial_value = step_results[0].portfolio_value_usd;
    let final_value = step_results.last().unwrap().portfolio_value_usd;
    let total_return = if initial_value > 0.0 {
        (final_value / initial_value) - 1.0
    } else {
        0.0
    };

    // Calculate annualized return (APY) with guard for ultra-short runs
    let simulation_days = (total_steps * time_step_seconds) as f64 / (24.0 * 3600.0);
    let apy = if simulation_days >= 1.0 && initial_value > 0.0 {
        ((final_value / initial_value).powf(365.25 / simulation_days) - 1.0) * 100.0
    } else {
        0.0
    };

    // Calculate annualized Sharpe ratio (assuming 0% risk-free rate)
    let sharpe_ratio = if volatility_per_step > 0.0 && simulation_days >= 1.0 {
        // For normal simulations: full annualization
        let steps_per_year = seconds_per_year / time_step_seconds as f64;
        let mean_annual = mean_return * steps_per_year;
        let vol_annual = volatility_per_step * steps_per_year.sqrt();
        mean_annual / vol_annual
    } else if volatility_per_step > 0.0 {
        // For ultra-short runs: per-step ratio only
        mean_return / volatility_per_step
    } else {
        0.0
    };

    // Calculate annualized Sortino ratio (downside deviation)
    let negative_returns: Vec<f64> = returns.iter().filter(|&&r| r < 0.0).copied().collect();
    let downside_volatility = if !negative_returns.is_empty() {
        let downside_variance =
            negative_returns.iter().map(|r| r.powi(2)).sum::<f64>() / negative_returns.len() as f64;
        downside_variance.sqrt()
    } else {
        volatility_per_step // fallback to regular volatility
    };

    let sortino_ratio = if downside_volatility > 0.0 && simulation_days >= 1.0 {
        // For normal simulations: full annualization
        let steps_per_year = seconds_per_year / time_step_seconds as f64;
        let mean_annual = mean_return * steps_per_year;
        mean_annual / downside_volatility
    } else if downside_volatility > 0.0 {
        // For ultra-short runs: per-step ratio only
        mean_return / downside_volatility
    } else {
        0.0
    };

    // Calculate max drawdown
    let mut peak = step_results[0].portfolio_value_usd;
    let mut max_drawdown = 0.0;

    for result in step_results.iter().skip(1) {
        if result.portfolio_value_usd > peak {
            peak = result.portfolio_value_usd;
        }
        let drawdown = (peak - result.portfolio_value_usd) / peak;
        if drawdown > max_drawdown {
            max_drawdown = drawdown;
        }
    }

    // Calculate win rate
    let positive_returns = returns.iter().filter(|&&r| r > 0.0).count();
    let win_rate = (positive_returns as f64 / returns.len() as f64) * 100.0;

    // Calculate profit factor
    let gross_profits: f64 = returns.iter().filter(|&&r| r > 0.0).sum();
    let gross_losses: f64 = returns.iter().filter(|&&r| r < 0.0).map(|r| r.abs()).sum();
    let profit_factor = if gross_losses > 0.0 {
        gross_profits / gross_losses
    } else {
        f64::INFINITY
    };

    // Calculate Calmar ratio
    let calmar_ratio = if max_drawdown > 0.0 {
        (apy / 100.0) / max_drawdown
    } else {
        0.0
    };

    UniswapPerformanceMetrics {
        total_return_percentage: total_return * 100.0,
        annualized_return_percentage: apy,
        volatility_percentage: volatility_annualized * 100.0,
        sharpe_ratio,
        sortino_ratio,
        max_drawdown_percentage: max_drawdown * 100.0,
        win_rate_percentage: win_rate,
        profit_factor,
        calmar_ratio,
        apy_percentage: apy,
        total_trades: step_results
            .iter()
            .filter(|s| !matches!(s.action, StrategyAction::Hold))
            .count() as u32,
        fees_to_gas_ratio: 0.0, // Could be enhanced to track actual fees/gas
    }
}

// Create summary from risk accumulator following AAVE pattern
fn create_uniswap_summary_from_risk_accumulator(
    risk_accumulator: RiskAccumulator,
    time_step_seconds: u64,
    snapshots: &[UniswapSnapshot],
) -> UniswapSummary {
    let risk_summary = risk_accumulator.finalize();

    // Use consistent annualization based on time step
    let seconds_per_year = 365.25 * 24.0 * 3600.0;
    let simulation_days = risk_summary.ticks.0 as f64 * time_step_seconds as f64 / (24.0 * 3600.0);

    // Convert from e18 values to USD for display
    let initial_value_usd = (risk_summary.initial_net_e18.0 as f64) / 1e18;
    let final_value_usd = (risk_summary.terminal_net_e18.0 as f64) / 1e18;
    let max_drawdown_usd = (risk_summary.max_drawdown_e18.0 as f64) / 1e18;

    // Calculate percentage drawdown
    let max_drawdown_percentage = if initial_value_usd > 0.0 {
        (max_drawdown_usd / initial_value_usd) * 100.0
    } else {
        0.0
    };

    // Calculate consistent APR/APY with same logic as performance_metrics
    let apr_percentage = if initial_value_usd > 0.0 && simulation_days >= 1.0 {
        ((final_value_usd / initial_value_usd).powf(365.25 / simulation_days) - 1.0) * 100.0
    } else {
        0.0
    };

    // Calculate average price impact from snapshots
    let avg_price_impact_bps = if !snapshots.is_empty() {
        snapshots
            .iter()
            .map(|s| s.market_data.price_impact_bps as f64)
            .sum::<f64>()
            / snapshots.len() as f64
    } else {
        0.0
    };

    UniswapSummary {
        ticks: risk_summary.ticks.0,
        initial_value_usd,
        final_value_usd,
        total_return_percentage: risk_summary.total_return * 100.0,
        annualized_return: apr_percentage,
        max_drawdown_percentage,
        total_fees_earned_usd: 0.0,      // Could be enhanced to track fees
        total_impermanent_loss_usd: 0.0, // Could be enhanced to track IL
        sharpe_ratio: risk_summary.sharpe, // Keep RA's calculation for now
        sortino_ratio: risk_summary.sortino, // Keep RA's calculation for now
        calmar_ratio: if max_drawdown_percentage > 0.0 {
            apr_percentage / max_drawdown_percentage
        } else {
            0.0
        },
        max_liquidity_utilization: 100.0, // Simplified
        avg_price_impact_bps,
        rebalance_count: risk_summary.wins.0 + risk_summary.losses.0,
        gas_costs_usd: 0.0, // Could be enhanced to track gas
        net_profit_after_costs: final_value_usd - initial_value_usd,
    }
}
