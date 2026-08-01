use std::collections::HashMap;
use std::fmt::{Display, Formatter};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use ank_accounting::{Timestamp, UserId};

fn default_data_dir() -> String {
    crate::mock_price_api::resolve_data_dir()
        .to_string_lossy()
        .into_owned()
}

#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    Internal(String),
}

impl Display for ApiError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::BadRequest(s) => write!(f, "bad request: {s}"),
            ApiError::Internal(s) => write!(f, "internal error: {s}"),
        }
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::BadRequest(s) => (StatusCode::BAD_REQUEST, s).into_response(),
            ApiError::Internal(s) => (StatusCode::INTERNAL_SERVER_ERROR, s).into_response(),
        }
    }
}

// ----------------------- Price Configuration ----------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PriceConfig {
    /// Constant prices applied directly into protocol views each tick
    Constant {
        /// price map: symbol -> 1e18 price string
        tokens_e18: HashMap<String, String>,
    },
    /// Local price simulation (GBM-ish) with simple Box–Muller RNG
    Simulated {
        params: SimParams,
        /// route: symbol -> (target protocol, token_id in that protocol)
        routes: Vec<PriceRoute>,
        /// seconds between price updates
        interval_secs: u64,
    },
    /// Use real historical price data from MockPriceAPI
    Historical {
        range: TsRange,
        interval_secs: u64,
        routes: Vec<PriceRoute>,
        #[serde(default = "default_data_dir")]
        data_dir: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimParams {
    pub start_price_e18: String, // "e18"
    pub sigma_bps: u64,          // per-step stdev (basis points)
    pub drift_bps: i64,          // per-step drift (basis points)
    pub drift_steps: u64,        // apply drift every N steps
    #[serde(default)]
    pub fat_tails: bool, // optional heavy tails mix
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PriceRoute {
    pub key: String,    // e.g., "ETH"
    pub target: String, // e.g., "aave-v3"
    pub token_id: u32,  // engine token id in that protocol
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TsRange {
    pub start_ts: u64,
    pub end_ts: u64,
}

// ----------------------- Strategy Config --------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StrategyConfig {
    /// Supply only on Aave
    AaveSupplyOnly {
        aave_id: Option<String>,
        token: u32,
        deposit_units_e18: String,
    },
    /// Supply + one-time borrow on Aave
    AaveSupplyBorrowOnce {
        aave_id: Option<String>,
        collateral_token: u32,
        borrow_token: u32,
        deposit_units_e18: String,
        borrow_units_e18: String,
    },
    /// Lido stake, wrap to wstETH, then supply to Aave
    LidoStakeWrapSupply {
        lido_id: Option<String>,
        aave_id: Option<String>,
        stake_units_e18: String,
        wsteth_token: u32,
    },
    /// A strategy supplied by the embedding application and looked up by name
    /// in a `StrategyRegistry`. Unknown names are a hard error, never a no-op.
    Custom {
        name: String,
        #[serde(default)]
        params: serde_json::Value,
    },
    /// Leverage band controller on Aave
    AaveLeverageBand {
        aave_id: Option<String>,
        uniswap_id: Option<String>, // needed for ShortViaSwap
        collateral_token: u32,
        debt_token: u32,
        target_ltv_bps: u64,
        band_bps: u64,
        cooldown_secs: u64,
        mode: LeverageMode,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeverageMode {
    LoopSameAssetLong,
    ShortViaSwap,
}

// ----------------------- Protocol IDs -----------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProtocolIds {
    pub aave_id: Option<String>,
    pub lido_id: Option<String>,
    pub uniswap_id: Option<String>,
}

// ----------------------- Backtest IO ------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BacktestRequest {
    pub user: UserId,
    pub start_ts: Timestamp,
    pub steps: u64,

    /// Wallet seed: token_id -> units (e18 string)
    pub initial_wallet: HashMap<u32, String>,

    /// Token map (symbol -> TokenId) to help strategies/oracle routing
    pub tokens: HashMap<String, u32>,

    pub protocol_ids: ProtocolIds,
    pub price_config: PriceConfig,
    pub strategy: StrategyConfig,

    /// Optional rates configuration for Aave protocols
    /// Maps token symbol to variable borrow rate per tick (in ray units)
    #[serde(default)]
    pub rates_config: Option<RatesConfig>,

    /// Optional simulation configuration for gas fees and other parameters
    #[serde(default)]
    pub simulation: Option<SimulationConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RatesConfig {
    /// Variable borrow rates per tick in RAY format (1e27)
    /// Format: token_symbol -> rate_ray_per_tick_string
    pub variable_borrow_rates: HashMap<String, String>,
    /// Optional supply rates (currently Aave v3 doesn't separate these, but for future extensibility)
    #[serde(default)]
    pub supply_rates: Option<HashMap<String, String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub ts: u64,
    pub engine_step: u64,
    pub aave_dep_value_e18: u128,
    pub aave_debt_value_e18: u128,
    /// Health factor in bps, or `null` when the position carries no debt.
    pub hf_bps: Option<u64>,
    pub net_value_e18: u128,
    /// Gas cost for transactions in this step (in USD)
    pub gas_cost_usd: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BacktestResponse {
    pub snapshots: Vec<Snapshot>,
    pub summary: Summary,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Summary {
    pub ticks: u64,
    pub min_hf_bps: u64,
    pub max_hf_bps: u64,
    pub max_drawdown_e18: u128,
    pub terminal_net_e18: u128,
    pub initial_net_e18: u128,
    pub total_pnl_e18: i128,
    // Risk metrics
    pub vol_annual: f64,
    pub sharpe: f64,
    pub sortino: f64,
    // Additional metrics from ank_risk
    pub total_return: f64,
    pub apr: f64,
    pub apy: f64,
    pub wins: u64,
    pub losses: u64,
    pub win_rate: f64,
    /// Total gas costs incurred during the backtest (in USD)
    pub total_gas_cost_usd: f64,

    /// Transactions the engine executed successfully.
    pub txs_executed: u64,
    /// Transactions rejected at gas precharge (insufficient balance for fees).
    pub txs_rejected_gas: u64,
    /// Transactions that failed for any other reason — a protocol rejecting the
    /// action, or a strategy targeting a protocol that is not registered.
    /// Non-zero here means the run did less than the strategy asked for.
    pub txs_failed: u64,
}

// ----------------------- Uniswap Backtesting Types -------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniswapBacktestRequest {
    pub user: UserId,
    pub start_ts: Timestamp,
    pub end_ts: Timestamp,
    pub steps: u64,

    /// Initial wallet seed: token_id -> units (e18 string)
    pub initial_wallet: HashMap<u32, u128>,

    /// Token map (symbol -> TokenId)
    pub tokens: HashMap<String, u32>,

    /// Pool configuration
    pub pool_config: PoolConfig,

    /// Strategy configuration
    pub strategy: UniswapStrategyConfig,

    /// Market data source configuration
    pub market_data_config: MarketDataConfig,

    /// Optional simulation config (gas, knobs)
    #[serde(default)]
    pub simulation: Option<SimulationConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PoolConfig {
    pub pool_address: String,
    pub token0: u32,
    pub token1: u32,
    pub fee_tier: u32, // e.g., 500 for 0.05%, 3000 for 0.3%
    pub tick_spacing: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UniswapStrategyConfig {
    /// Simple market maker that provides liquidity and rebalances periodically
    SimpleMarketMaker {
        pool_address: String,
        token0: u32,
        token1: u32,
        fee_tier: u32,
        rebalance_threshold_bps: u32,
        min_liquidity_usd: f64,
    },
    /// A strategy supplied by the embedding application and looked up by name
    /// in a `UniswapStrategyRegistry`. Unknown names are a hard error.
    Custom {
        name: String,
        #[serde(default)]
        params: serde_json::Value,
    },
    /// Concentrated liquidity strategy (V3-style)
    ConcentratedLiquidity {
        pool_address: String,
        token0: u32,
        token1: u32,
        price_range_bps: u32,    // e.g., 500 = 5% range around current price
        capital_efficiency: f64, // higher = tighter ranges
        auto_compound: bool,
    },
    /// V4 Hook strategy testing
    V4HookStrategy {
        hook_address: String,
        hook_type: String, // "dynamic_fee", "rebalancing", "oracle_integration", etc.
        custom_params: serde_json::Value,
        test_against_v3_pool: String,
    },
    /// Bunni protocol hooks (custom bonding curves)
    BunniHook {
        bunni_pool: String,
        curve_parameters: serde_json::Value,
        liquidity_concentration: f64,
        rebalance_frequency: u64, // seconds
    },
    /// Kyber DMM hooks (dynamic market making)
    KyberHook {
        kyber_pool: String,
        amplification_factor: f64,
        dynamic_fee_params: serde_json::Value,
        volatility_adjustment: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MarketDataConfig {
    /// Mock data for testing
    Mock {
        base_price: f64,
        volatility: f64,
        volume_pattern: String, // "random", "trending", "cyclical"
        liquidity_depth: f64,
        #[serde(default)]
        seed: Option<u64>,
    },
    /// Live subgraph data. Accepted by the schema but not yet implemented;
    /// `create_market_data_provider` rejects it rather than substituting
    /// simulated data under a config that asked for real data.
    Subgraph {
        subgraph_url: String,
        pool_address: String,
        historical_depth_hours: u32,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarketData {
    pub timestamp: u64,
    pub current_price: f64,
    pub previous_price: f64,
    pub oracle_price: f64,
    pub volume_24h: f64,
    pub liquidity_usd: f64,
    pub volatility: f64,
    pub price_impact_bps: u32,

    // User-specific data
    pub user_lp_balance: u128,
    pub position_entry_price: f64,
    pub position_id: u64,
    pub total_value_usd: f64,
    pub il_percentage: f64, // Impermanent loss percentage

    // Hook-specific data
    pub fee_tier_dynamic: f64,
    pub amplification_current: f64,
    pub curve_price: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniswapSnapshot {
    pub ts: u64,
    pub engine_step: u64,
    pub market_data: MarketData,
    pub portfolio_value_usd: f64,
    pub lp_token_balance: u128,
    pub token0_balance: u128,
    pub token1_balance: u128,
    pub fees_earned_usd: f64,
    pub impermanent_loss_usd: f64,
    pub total_pnl_usd: f64,
    // v4-hook valuation shim observability
    #[serde(default)]
    pub hook_fee_bps_applied: f64,
    #[serde(default)]
    pub hook_events: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniswapBacktestResponse {
    pub snapshots: Vec<UniswapSnapshot>,
    pub summary: UniswapSummary,
    pub performance_metrics: UniswapPerformanceMetrics,
    pub step_results: Vec<UniswapStepResult>,
    pub success: bool,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniswapSummary {
    pub ticks: u64,
    pub initial_value_usd: f64,
    pub final_value_usd: f64,
    pub total_return_percentage: f64,
    pub annualized_return: f64,
    pub max_drawdown_percentage: f64,
    pub total_fees_earned_usd: f64,
    pub total_impermanent_loss_usd: f64,
    pub sharpe_ratio: f64,
    pub sortino_ratio: f64,
    pub calmar_ratio: f64,
    pub max_liquidity_utilization: f64,
    pub avg_price_impact_bps: f64,
    pub rebalance_count: u64,
    pub gas_costs_usd: f64, // Estimated
    pub net_profit_after_costs: f64,
}

// Uniswap-specific strategy actions
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action_type", rename_all = "snake_case")]
pub enum StrategyAction {
    /// Add liquidity to the pool
    AddLiquidity {
        amount_usd: f64,
        range_lower: f64,
        range_upper: f64,
    },
    /// Remove liquidity from the pool
    RemoveLiquidity {
        percentage: f64, // Percentage of position to remove
    },
    /// Rebalance position to new range
    Rebalance {
        new_range_lower: f64,
        new_range_upper: f64,
    },
    /// Execute hook-specific action
    HookAction {
        hook_type: String,
        parameters: std::collections::HashMap<String, f64>,
    },
    /// Hold current position
    Hold,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniswapStepResult {
    pub timestamp: u64,
    pub market_data: MarketData,
    pub action: StrategyAction,
    pub portfolio_value_usd: f64,
    pub fees_earned: f64,
    pub gas_cost: f64,
    pub il_percentage: f64,
    pub position_delta: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniswapPerformanceMetrics {
    pub total_return_percentage: f64,
    pub annualized_return_percentage: f64,
    pub volatility_percentage: f64,
    pub sharpe_ratio: f64,
    pub sortino_ratio: f64,
    pub max_drawdown_percentage: f64,
    pub win_rate_percentage: f64,
    pub profit_factor: f64,
    pub calmar_ratio: f64,
    pub apy_percentage: f64,
    pub total_trades: u32,
    pub fees_to_gas_ratio: f64,
}

impl Default for UniswapPerformanceMetrics {
    fn default() -> Self {
        Self {
            total_return_percentage: 0.0,
            annualized_return_percentage: 0.0,
            volatility_percentage: 0.0,
            sharpe_ratio: 0.0,
            sortino_ratio: 0.0,
            max_drawdown_percentage: 0.0,
            win_rate_percentage: 0.0,
            profit_factor: 0.0,
            calmar_ratio: 0.0,
            apy_percentage: 0.0,
            total_trades: 0,
            fees_to_gas_ratio: 0.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookPerformanceData {
    pub hook_type: String,
    pub total_hook_calls: u32,
    pub hook_fees_earned: f64,
    pub hook_gas_costs: f64,
    pub hook_efficiency_ratio: f64,
    pub hook_success_rate: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimulationConfig {
    /// Gas price in gwei (matches engine's GasPricePolicy::FixedGwei)
    pub gas_price_gwei: u64,
    /// Gas token (default is TokenId(1) for ETH)
    #[serde(default = "default_gas_token")]
    pub gas_token: u32,
    /// What to do if user cannot pay fees
    #[serde(default)]
    pub on_shortfall: GasShortfallPolicy,
}

fn default_gas_token() -> u32 {
    1 // ETH
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum GasShortfallPolicy {
    /// Reject the transaction if user cannot pay fees
    #[default]
    RejectTx,
    /// Allow negative balance on the gas token
    AllowDebt,
}
