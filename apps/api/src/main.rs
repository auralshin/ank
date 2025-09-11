use axum::{
    extract::{Path, Query},
    routing::get,
    routing::post,
    Json, Router,
};
use serde::Deserialize;
use std::net::SocketAddr;
use tracing_subscriber::{fmt, EnvFilter};

mod backtest;
mod mock_price_api;
mod mock_subgraph;
mod prices;
mod registry;
mod strategy;
mod types;
mod uniswap_backtest;
mod uniswap_strategy;

use crate::backtest::run_backtest;
use crate::mock_price_api::{HistoricalResponse, MockPriceAPI, PriceResponse};
use crate::types::{
    ApiError, BacktestRequest, BacktestResponse, UniswapBacktestRequest, UniswapBacktestResponse,
};
use crate::uniswap_backtest::run_uniswap_backtest;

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

    let addr: SocketAddr = "0.0.0.0:8080".parse().unwrap();
    tracing::info!("listening on {}", addr);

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

// Price API handlers
#[derive(Deserialize)]
struct PriceQueryParams {
    timestamp: Option<u64>,
}

#[derive(Deserialize)]
struct HistoricalQueryParams {
    start: u64,
    end: u64,
}

async fn get_price_handler(
    Path(symbol): Path<String>,
    Query(params): Query<PriceQueryParams>,
) -> Result<Json<PriceResponse>, ApiError> {
    let mut api = MockPriceAPI::new("./apps/api/data");
    let price = api
        .api_get_price(&symbol, params.timestamp)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let timestamp = params.timestamp.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    });

    Ok(Json(PriceResponse {
        symbol,
        price,
        timestamp,
    }))
}

async fn get_historical_handler(
    Path(symbol): Path<String>,
    Query(params): Query<HistoricalQueryParams>,
) -> Result<Json<HistoricalResponse>, ApiError> {
    let mut api = MockPriceAPI::new("./apps/api/data");
    let data = api
        .api_get_historical(&symbol, params.start, params.end)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    Ok(Json(HistoricalResponse {
        symbol,
        data,
        start: params.start,
        end: params.end,
    }))
}

async fn list_assets_handler() -> Result<Json<Vec<String>>, ApiError> {
    let api = MockPriceAPI::new("./apps/api/data");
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
