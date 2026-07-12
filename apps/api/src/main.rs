use serde::Deserialize;

use axum::{
    extract::{Path, Query},
    routing::{get, post},
    Json, Router,
};
use std::net::SocketAddr;
use tracing_subscriber::{fmt, EnvFilter};

use ank_api::aave_backtest::run_backtest;
use ank_api::mock_price_api::{self, MockPriceAPI, PriceData};
use ank_api::types::{
    ApiError, BacktestRequest, BacktestResponse, UniswapBacktestRequest, UniswapBacktestResponse,
};
use ank_api::uniswap_backtest::run_uniswap_backtest;

#[derive(serde::Serialize)]
struct PriceResponse {
    symbol: String,
    price: f64,
    timestamp: u64,
}

#[derive(serde::Serialize)]
struct HistoricalResponse {
    symbol: String,
    data: Vec<PriceData>,
    start: u64,
    end: u64,
}

#[tokio::main]
async fn main() {
    fmt().with_env_filter(EnvFilter::from_default_env()).init();

    let app = Router::new()
        .route("/", get(|| async { "ank-api OK" }))
        .route("/backtest", post(run_backtests_handler))
        .route("/backtest/uniswap", post(run_uniswap_backtest_handler))
        .route("/prices/{symbol}", get(get_price_handler))
        .route("/prices/{symbol}/historical", get(get_historical_handler))
        .route("/prices/assets", get(list_assets_handler));

    let bind = std::env::var("ANK_BIND").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    let addr: SocketAddr = match bind.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("invalid ANK_BIND {bind:?}: {e}");
            std::process::exit(2);
        }
    };

    let data_dir = crate::mock_price_api::resolve_data_dir();
    if !data_dir.join("prices").is_dir() {
        eprintln!(
            "warning: no prices/ directory under {} — price and backtest \
             endpoints will fail. Set ANK_DATA_DIR to a dataset root.",
            data_dir.display()
        );
    }
    tracing::info!(data_dir = %data_dir.display(), "listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .unwrap();
}

async fn run_backtests_handler(
    Json(req): Json<BacktestRequest>,
) -> Result<Json<BacktestResponse>, ApiError> {
    let resp = run_backtest(req).map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(resp))
}

async fn run_uniswap_backtest_handler(
    Json(req): Json<UniswapBacktestRequest>,
) -> Result<Json<UniswapBacktestResponse>, ApiError> {
    let resp = run_uniswap_backtest(req)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(resp))
}

// -------- Price API handlers --------

#[derive(Deserialize)]
struct PriceQueryParams {
    timestamp: Option<u64>,
}

#[derive(Deserialize)]
struct HistoricalQueryParams {
    start: u64,
    end: u64,
}

#[axum::debug_handler]
async fn get_price_handler(
    Path(symbol): Path<String>,
    Query(params): Query<PriceQueryParams>,
) -> Result<Json<PriceResponse>, ApiError> {
    let mut api = MockPriceAPI::new();

    let asset = symbol
        .parse::<mock_price_api::Asset>()
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let timestamp = params.timestamp.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    });

    let price = api
        .get_price(asset, timestamp)
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    Ok(Json(PriceResponse {
        symbol,
        price,
        timestamp,
    }))
}

#[axum::debug_handler]
async fn get_historical_handler(
    Path(symbol): Path<String>,
    Query(params): Query<HistoricalQueryParams>,
) -> Result<Json<HistoricalResponse>, ApiError> {
    let mut api = MockPriceAPI::new();

    let asset = symbol
        .parse::<mock_price_api::Asset>()
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let data = api
        .get_ohlc_range(asset, params.start, params.end)
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    Ok(Json(HistoricalResponse {
        symbol,
        data,
        start: params.start,
        end: params.end,
    }))
}

async fn list_assets_handler() -> Result<Json<Vec<String>>, ApiError> {
    let api = MockPriceAPI::new();
    let assets = api
        .list_assets()
        .into_iter()
        .map(|a| a.to_string())
        .collect();

    Ok(Json(assets))
}

async fn shutdown_signal() {
    // Ctrl+C on all platforms
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        sigterm.recv().await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("shutdown signal received; stopping server");
}
