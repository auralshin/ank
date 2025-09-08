use axum::{routing::get, routing::post, Json, Router};
use std::net::SocketAddr;
use tracing_subscriber::{fmt, EnvFilter};

mod backtest;
mod mock_subgraph;
mod prices;
mod registry;
mod strategy;
mod types;
mod uniswap_backtest; // Use comprehensive version
mod uniswap_strategy;

use crate::backtest::run_backtest;
use crate::types::{
    ApiError, BacktestRequest, BacktestResponse, UniswapBacktestRequest, UniswapBacktestResponse,
};
use crate::uniswap_backtest::run_uniswap_backtest; // Use comprehensive version

#[tokio::main]
async fn main() {
    fmt().with_env_filter(EnvFilter::from_default_env()).init();

    let app = Router::new()
        .route("/", get(|| async { "ank-api OK" }))
        .route("/backtest", post(run_backtests_handler))
        .route("/backtest/uniswap", post(run_uniswap_backtest_handler));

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
