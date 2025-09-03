use indexmap::IndexMap;
use js_sys::Array;
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

use ank_accounting::{Balances, BalancesDelta, TokenId, UserId};
use ank_engine::Engine;
use ank_exec::{execute_bundle, TxBundle};
use ank_protocol::{Action, ExecOutcome, Protocol};

use serde_json;
use serde_wasm_bindgen as swb;

// ---------------------------------------------
// Helpers
// ---------------------------------------------

fn js_err(e: impl core::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

fn map_js<T: for<'de> Deserialize<'de>>(v: JsValue) -> Result<T, JsValue> {
    swb::from_value(v).map_err(js_err)
}

fn to_js<T: Serialize>(v: &T) -> Result<JsValue, JsValue> {
    swb::to_value(v).map_err(js_err)
}

/// Convert Vec<ExecOutcome> → JS-friendly array
fn outcomes_to_js(outs: Vec<ExecOutcome>) -> Result<JsValue, JsValue> {
    use serde_json::Value;

    #[derive(Serialize)]
    struct OutJs {
        delta: IndexMap<u32, String>,
        gas_used: String,
        events: Vec<Value>,
    }

    let mut row: Vec<OutJs> = Vec::with_capacity(outs.len());
    for out in outs {
        // delta: TokenId -> i128  ==>  number -> string
        let mut delta_js: IndexMap<u32, String> = IndexMap::new();
        for (tok, d) in out.delta.0.into_iter() {
            delta_js.insert(tok.0, d.to_string());
        }
        let gas_used = out.gas_used.0.to_string();
        let events = out
            .events
            .into_iter()
            .map(|e| serde_json::to_value(e).unwrap())
            .collect();

        row.push(OutJs {
            delta: delta_js,
            gas_used,
            events,
        });
    }

    swb::to_value(&row).map_err(js_err)
}

/// Convert nested Vec<Vec<ExecOutcome>> → JS-friendly 2D array
fn outcomes_nested_to_js(nested: Vec<Vec<ExecOutcome>>) -> Result<JsValue, JsValue> {
    use serde_json::Value;

    #[derive(Serialize)]
    struct OutJs {
        delta: IndexMap<u32, String>,
        gas_used: String,
        events: Vec<Value>,
    }

    let mut outer: Vec<Vec<OutJs>> = Vec::with_capacity(nested.len());
    for outs in nested {
        let mut row: Vec<OutJs> = Vec::with_capacity(outs.len());
        for out in outs {
            let mut delta: IndexMap<u32, String> = IndexMap::new();
            for (tok, d) in out.delta.0.into_iter() {
                delta.insert(tok.0, d.to_string());
            }

            let gas_used = out.gas_used.0.to_string();
            let events = out
                .events
                .into_iter()
                .map(|e| serde_json::to_value(e).unwrap())
                .collect();

            row.push(OutJs {
                delta,
                gas_used,
                events,
            });
        }
        outer.push(row);
    }

    swb::to_value(&outer).map_err(js_err)
}

fn balances_to_js(bal: &Balances) -> Result<JsValue, JsValue> {
    let mut m: IndexMap<u32, String> = IndexMap::new();
    for (tok, amt) in bal.0.iter() {
        m.insert(tok.0, amt.to_string());
    }
    swb::to_value(&m).map_err(js_err)
}

// ---------------------------------------------
// Minimal Noop protocol (always available)
// ---------------------------------------------
#[derive(Default)]
struct Noop;

impl Protocol for Noop {
    fn id(&self) -> &'static str {
        "noop"
    }

    fn execute(&mut self, _ts: u64, _user: UserId, _action: Action) -> anyhow::Result<ExecOutcome> {
        Ok(ExecOutcome {
            delta: BalancesDelta(IndexMap::new()),
            gas_used: ank_common::num_str::U64S(0),
            events: vec![ank_protocol::Event::Info("noop".to_string())],
        })
    }
}

mod hyperwrap {
    use super::*;
    use ank_protocol_hyperliquid::{HyperConfig, Hyperliquid};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub struct HyperAddArgs {
        pub id: String,
        pub config: HyperConfig,
        pub start_price_e18: String, // big number string
    }

    pub fn new_hyper(cfg: HyperConfig, start_price_e18: &str) -> anyhow::Result<Box<dyn Protocol>> {
        let p: u128 = start_price_e18.parse::<u128>()?;
        Ok(Box::new(Hyperliquid::new(cfg, p)))
    }
}

mod univ3wrap {
    use super::*;
    use ank_protocol_uniswap_v3::{PoolConfig, Uniswapv3};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub struct UniAddArgs {
        pub id: String,
        pub config: PoolConfig,
    }

    pub fn new_uni(cfg: PoolConfig) -> anyhow::Result<Box<dyn Protocol>> {
        Ok(Box::new(Uniswapv3::new(cfg)))
    }
}

mod lidowrap {
    use super::*;
    use ank_protocol_lido::{Lido, LidoConfig};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub struct LidoAddArgs {
        pub id: String,
        pub config: LidoConfig,
    }

    pub fn new_lido(cfg: LidoConfig) -> anyhow::Result<Box<dyn Protocol>> {
        Ok(Box::new(Lido::new(cfg)))
    }
}

mod pendlewrap {
    use super::*;
    use ank_protocol_pendle::{Pendle, PendleConfig};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub struct PendleAddArgs {
        pub id: String,
        pub config: PendleConfig,
    }

    pub fn new_pendle(cfg: PendleConfig) -> anyhow::Result<Box<dyn Protocol>> {
        Ok(Box::new(Pendle::new(cfg)))
    }
}

mod aavewrap {
    use super::*;
    use ank_accounting::{Timestamp, TokenId};
    use ank_protocol_aave_v3::{AaveV3, ReserveConfig};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub struct AaveReserveItem {
        pub token: u32,
        pub cfg: ReserveConfig,
    }

    #[derive(Deserialize)]
    pub struct AaveAddArgs {
        pub id: String,
        pub reserves: Vec<AaveReserveItem>,
        pub start_ts: serde_json::Number, // accept bigint/number/string
    }

    pub fn new_aave(res: Vec<AaveReserveItem>, start_ts: u64) -> anyhow::Result<Box<dyn Protocol>> {
        let mut a = AaveV3::default();
        for r in res {
            a.add_token(TokenId(r.token), r.cfg, start_ts);
        }
        Ok(Box::new(a))
    }
}

// ---------------------------------------------
// WasmEngine exported to JS
// ---------------------------------------------
#[wasm_bindgen]
pub struct WasmEngine {
    engine: Engine,
}

#[wasm_bindgen]
impl WasmEngine {
    /// Construct an engine with empty protocol registry and provided start timestamp.
    #[wasm_bindgen(constructor)]
    pub fn new(start_ts: u64) -> WasmEngine {
        WasmEngine {
            engine: Engine::new(IndexMap::new(), start_ts),
        }
    }

    /// Get current engine time and step index.
    /// Returns: { ts: string, step_idx: string }
    #[wasm_bindgen(js_name = ctx)]
    pub fn ctx_js(&self) -> Result<JsValue, JsValue> {
        #[derive(Serialize)]
        struct Ctx {
            ts: String,
            step_idx: String,
        }
        to_js(&Ctx {
            ts: self.engine.ts.to_string(),
            step_idx: self.engine.step_idx.to_string(),
        })
    }

    /// Get aggregated metrics.
    /// Returns: { steps: string, bundles_submitted: string, txs_executed: string }
    #[wasm_bindgen(js_name = metrics)]
    pub fn metrics_js(&self) -> Result<JsValue, JsValue> {
        #[derive(Serialize)]
        struct M {
            steps: String,
            bundles_submitted: String,
            txs_executed: String,
        }
        let m = &self.engine.metrics;
        to_js(&M {
            steps: m.steps.to_string(),
            bundles_submitted: m.bundles_submitted.to_string(),
            txs_executed: m.txs_executed.to_string(),
        })
    }

    // ---------------------------
    // Registry / Protocols
    // ---------------------------

    #[wasm_bindgen(js_name = registerNoop)]
    pub fn register_noop(&mut self, id: String) {
        self.engine.protocols.insert(id, Box::new(Noop::default()));
    }

    #[wasm_bindgen(js_name = registerHyperliquid)]
    pub fn register_hyperliquid(&mut self, args: JsValue) -> Result<(), JsValue> {
        let parsed: hyperwrap::HyperAddArgs = map_js(args)?;
        let proto = hyperwrap::new_hyper(parsed.config, &parsed.start_price_e18).map_err(js_err)?;
        self.engine.protocols.insert(parsed.id, proto);
        Ok(())
    }

    #[wasm_bindgen(js_name = registerUniswapV3)]
    pub fn register_uniswap_v3(&mut self, args: JsValue) -> Result<(), JsValue> {
        let parsed: univ3wrap::UniAddArgs = map_js(args)?;
        let proto = univ3wrap::new_uni(parsed.config).map_err(js_err)?;
        self.engine.protocols.insert(parsed.id, proto);
        Ok(())
    }

    /// Register Lido. Enabled with `--features lido`.
    /// Expects: { id: string, config: LidoConfig }
    #[wasm_bindgen(js_name = registerLido)]
    pub fn register_lido(&mut self, args: JsValue) -> Result<(), JsValue> {
        let parsed: lidowrap::LidoAddArgs = map_js(args)?;
        let proto = lidowrap::new_lido(parsed.config).map_err(js_err)?;
        self.engine.protocols.insert(parsed.id, proto);
        Ok(())
    }

    /// Register Pendle. Enabled with `--features pendle`.
    /// Expects: { id: string, config: PendleConfig }
    #[wasm_bindgen(js_name = registerPendle)]
    pub fn register_pendle(&mut self, args: JsValue) -> Result<(), JsValue> {
        let parsed: pendlewrap::PendleAddArgs = map_js(args)?;
        let proto = pendlewrap::new_pendle(parsed.config).map_err(js_err)?;
        self.engine.protocols.insert(parsed.id, proto);
        Ok(())
    }

    /// Register Aave V3. Enabled with `--features aave-v3`.
    /// Expects: { id: string, reserves: Array<{token:number,cfg:ReserveConfig}>, start_ts: bigint|number|string }
    #[wasm_bindgen(js_name = registerAaveV3)]
    pub fn register_aave_v3(&mut self, args: JsValue) -> Result<(), JsValue> {
        let parsed: aavewrap::AaveAddArgs = map_js(args)?;
        let ts_u64 = parsed
            .start_ts
            .as_u64()
            .ok_or_else(|| js_err("start_ts must fit in u64"))?;
        let proto = aavewrap::new_aave(parsed.reserves, ts_u64).map_err(js_err)?;
        self.engine.protocols.insert(parsed.id, proto);
        Ok(())
    }

    /// List registered protocol ids.
    #[wasm_bindgen(js_name = protocolIds)]
    pub fn protocol_ids(&self) -> Array {
        let arr = Array::new();
        for k in self.engine.protocols.keys() {
            arr.push(&JsValue::from_str(k));
        }
        arr
    }

    /// View a protocol's **user** state → any (serde JSON).
    #[wasm_bindgen(js_name = viewUser)]
    pub fn view_user_js(&self, id: String, user: u64) -> Result<JsValue, JsValue> {
        let p = self
            .engine
            .protocols
            .get(&id)
            .ok_or_else(|| js_err(format!("unknown protocol: {}", id)))?;
        let v = p.view_user(user);
        to_js(&v)
    }

    /// View a protocol's **market** state → any (serde JSON).
    #[wasm_bindgen(js_name = viewMarket)]
    pub fn view_market_js(&self, id: String) -> Result<JsValue, JsValue> {
        let p = self
            .engine
            .protocols
            .get(&id)
            .ok_or_else(|| js_err(format!("unknown protocol: {}", id)))?;
        let v = p.view_market();
        to_js(&v)
    }

    /// Manually call on_tick(ts) for a single protocol (optional explicit control).
    #[wasm_bindgen(js_name = onProtocolTick)]
    pub fn on_protocol_tick(&mut self, id: String, ts: u64) -> Result<(), JsValue> {
        let p = self
            .engine
            .protocols
            .get_mut(&id)
            .ok_or_else(|| js_err(format!("unknown protocol: {}", id)))?;
        p.on_tick(ts).map_err(js_err)
    }

    /// Manually call on_tick(ts) on **all** protocols.
    #[wasm_bindgen(js_name = onAllProtocolsTick)]
    pub fn on_all_protocols_tick(&mut self, ts: u64) -> Result<(), JsValue> {
        for (_k, p) in self.engine.protocols.iter_mut() {
            p.on_tick(ts).map_err(js_err)?;
        }
        Ok(())
    }

    // ---------------------------
    // Engine ops
    // ---------------------------

    /// Read balances for a user: Record<number, string>
    #[wasm_bindgen(js_name = balancesOf)]
    pub fn balances_of_js(&self, user: u64) -> Result<JsValue, JsValue> {
        let binding = Balances::default();
        let bal = self.engine.portfolios.get(&user).unwrap_or(&binding);
        balances_to_js(bal)
    }

    /// Seed balances (apply a delta map) for a user.
    /// Input: Record<number, string> (may be negative)
    #[wasm_bindgen(js_name = seed_balances)]
    pub fn seed_balances_js(&mut self, user: u64, delta: JsValue) -> Result<(), JsValue> {
        let map_in: IndexMap<u32, String> = map_js(delta)?;
        let mut dm: IndexMap<TokenId, i128> = IndexMap::new();
        for (t, s) in map_in {
            let v: i128 = s
                .replace('_', "")
                .parse()
                .map_err(|e| js_err(format!("invalid delta for token {}: {}", t, e)))?;
            dm.insert(TokenId(t), v);
        }
        let bal = self.engine.balances_mut(user);
        bal.apply_delta(&BalancesDelta(dm)).map_err(js_err)
    }

    /// Execute **one** bundle at current ts; applies deltas to balances.
    /// Returns: [{ delta, gas_used, events }]
    #[wasm_bindgen(js_name = execute_bundle)]
    pub fn execute_bundle_js(&mut self, user: u64, bundle: JsValue) -> Result<JsValue, JsValue> {
        let bundle: TxBundle = map_js(bundle)?;
        let outs = execute_bundle(&mut self.engine.protocols, self.engine.ts, user, &bundle)
            .map_err(js_err)?;
        // apply to balances + metrics
        let bal = self.engine.balances_mut(user);
        for out in &outs {
            bal.apply_delta(&out.delta).map_err(js_err)?;
        }
        self.engine.metrics.bundles_submitted += 1;
        self.engine.metrics.txs_executed += bundle.txs.len() as u64;
        outcomes_to_js(outs)
    }

    /// Tick the engine with explicit bundles (array of TxBundle).
    /// Input shape (TS): Array<TxBundle>
    /// Output: nested outcomes [[{ delta, gas_used, events }]]
    #[wasm_bindgen(js_name = tick_with_bundles)]
    pub fn tick_with_bundles_js(
        &mut self,
        user: u64,
        bundles: JsValue,
    ) -> Result<JsValue, JsValue> {
        let bundles_vec: Vec<TxBundle> = map_js(bundles)?;
        let res = self
            .engine
            .tick_with_bundles(user, bundles_vec)
            .map_err(js_err)?;
        outcomes_nested_to_js(res)
    }

    /// Convenience: single-step tick with an **empty** plan (no txs). Returns [[]].
    #[wasm_bindgen(js_name = tick_empty)]
    pub fn tick_empty_js(&mut self, user: u64) -> Result<JsValue, JsValue> {
        let res = self
            .engine
            .tick_with_bundles(user, Vec::new())
            .map_err(js_err)?;
        outcomes_nested_to_js(res)
    }

    /// Apply a single protocol's historical event.
    /// Signature matches SDK: applyHistorical(target, ts, marketHint, payload)
    #[wasm_bindgen(js_name = apply_historical)]
    pub fn apply_historical_single(
        &mut self,
        target: String,
        ts: JsValue,
        market_hint: Option<String>,
        payload: JsValue,
    ) -> Result<(), JsValue> {
        let tsn: serde_json::Number = swb::from_value(ts).map_err(js_err)?;
        let ts_u64 = tsn
            .as_u64()
            .ok_or_else(|| js_err("ts must be u64-compatible"))?;
        let payload_v: serde_json::Value = swb::from_value(payload).map_err(js_err)?;

        let p = self
            .engine
            .protocols
            .get_mut(&target)
            .ok_or_else(|| js_err(format!("unknown protocol target {}", target)))?;
        p.apply_historical(ts_u64, market_hint, payload_v)
            .map_err(js_err)
    }

    /// Apply a batch of routed chain events (already parsed on JS side).
    /// Input: Array<{ ts: bigint|string|number, target: string, market_hint?: string|null, payload_json?: string, payload?: any }>
    #[wasm_bindgen(js_name = apply_routed_events)]
    pub fn apply_routed_events(&mut self, rows: JsValue) -> Result<(), JsValue> {
        #[derive(Deserialize)]
        struct RowIn {
            ts: serde_json::Number,
            target: String,
            #[serde(default)]
            market_hint: Option<String>,
            #[serde(default)]
            payload_json: Option<String>,
            #[serde(default)]
            payload: Option<serde_json::Value>,
        }

        let rows_in: Vec<RowIn> = map_js(rows)?;
        for r in rows_in.into_iter() {
            let ts_u64 =
                r.ts.as_u64()
                    .ok_or_else(|| js_err("ts must be u64-compatible"))?;
            let payload = match (r.payload, r.payload_json) {
                (Some(v), _) => v,
                (None, Some(s)) => serde_json::from_str(&s).map_err(js_err)?,
                (None, None) => serde_json::Value::Null,
            };

            let p = self
                .engine
                .protocols
                .get_mut(&r.target)
                .ok_or_else(|| js_err(format!("unknown protocol target {}", r.target)))?;

            p.apply_historical(ts_u64, r.market_hint.clone(), payload)
                .map_err(js_err)?;
        }
        Ok(())
    }

    /// Manually advance the engine clock by `secs`.
    #[wasm_bindgen(js_name = advance_time)]
    pub fn advance_time(&mut self, secs: u64) {
        self.engine.ts = self.engine.ts.saturating_add(secs);
    }

    /// Library version (for debugging).
    #[wasm_bindgen(js_name = version)]
    pub fn version_js() -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }

    /// Return which protocol features were compiled in (helpful for UI gating).
    #[wasm_bindgen(js_name = compiledProtocols)]
    pub fn compiled_protocols() -> Array {
        let arr = Array::new();
        arr.push(&JsValue::from_str("noop"));

        arr.push(&JsValue::from_str("hyperliquid"));

        arr.push(&JsValue::from_str("uniswap-v3"));

        arr.push(&JsValue::from_str("lido"));

        arr.push(&JsValue::from_str("pendle"));

        arr.push(&JsValue::from_str("aave-v3"));
        arr
    }
}
