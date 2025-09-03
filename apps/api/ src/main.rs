use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use parking_lot::Mutex;
use std::{collections::HashMap, net::SocketAddr, sync::Arc};
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use tracing::Level;
use uuid::Uuid;

use ank_accounting::{Timestamp, UserId};
use ank_engine::{Engine, EngineCtx};
use ank_exec::TxBundle;
use ank_protocol::ExecOutcome;
use ank_replay as replay;
mod registry;
mod types;

use crate::types::*;

#[derive(Debug, Default, Clone)]
pub struct AppState {
    sessions: Arc<Mutex<HashMap<Uuid, EngineCtx>>>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(Level::DEBUG)
        .with_thread_ids(true)
        .with_thread_names(true)
        .init();

    let state = AppState::default();

    let app = Router::new()
        .route("/v1/sessions", post(create_session))
        .route("/v1/sessions/:sid", get(get_session))
        .route("/v1/sessions/:sid/metrics", get(get_metrics))
        .route("/v1/sessions/:sid/protocols", get(list_protocols))
        .route("/v1/sessions/:sid/portfolio/:user", get(get_portfolio))
        .route("/v1/sessions/:sid/view/:protocol/user/:user", get(view_user))
        .route("/v1/sessions/:sid/view/:protocol/market", get(view_market))
        .route("/v1/sessions/:sid/execute", post(execute_bundle))
        .route("/v1/sessions/:sid/tick", post(tick_with_bundles))
        .route("/v1/sessions/:sid/replay", post(apply_replay_csv))
        .with_state(state);
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())

    let addr = SocketAddr::from(([127, 0, 0, 1], 8787));
    tracing::info!("listening on {}", addr);
    axum::Server::bind(&addr)
        .serve(app.into_make_service())
        .await
        .unwrap();

    Ok(())
}

async fn create_session(State(app): State<AppState>, Json(req): Json<CreateSessionReq>) -> Json<CreateSessionResp> {
let start_ts = req.start_ts.unwrap_or(0);
let registry = registry::build_registry(start_ts, req.protocols.clone());
let engine = Engine::new(registry, start_ts);
let sid = Uuid::new_v4();


let mut map = app.sessions.lock();
map.insert(sid, Arc::new(Mutex::new(engine)));


Json(CreateSessionResp { session_id: sid })
}

