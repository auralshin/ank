use serde_wasm_bindgen as swb;
use wasm_bindgen::prelude::*;

use indexmap::IndexMap;

use ank_engine::Engine;
use ank_exec::{execute_bundle, TxBundle};
use ank_protocol::{ExecOutcome, Protocol};

#[wasm_bindgen(start)]
pub fn __init_panic_hook() {
    console_error_panic_hook::set_once();
}

#[wasm_bindgen]
pub struct WasmEngine {
    engine: Engine,
}

#[wasm_bindgen]
impl WasmEngine {
    /// Create a new Engine starting at `start_ts` and register any enabled protocols.
    #[wasm_bindgen(constructor)]
    pub fn new(start_ts: u64) -> Result<WasmEngine, JsValue> {
        let mut protocols: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();

        // ---- Register concrete protocols (behind features) ----
        #[cfg(feature = "aave-v3")]
        {
            use ank_protocol_aave_v3::AaveV3;
            protocols.insert("aave-v3".into(), Box::new(AaveV3::default()));
        }
        #[cfg(feature = "uniswap-v3")]
        {
            use ank_protocol_uniswap_v3::Uniswapv3;
            protocols.insert("uniswap-v3".into(), Box::new(Uniswapv3::default()));
        }
        #[cfg(feature = "pendle")]
        {
            use ank_protocol_pendle::Pendle;
            protocols.insert("pendle".into(), Box::new(Pendle::default()));
        }
        #[cfg(feature = "lido")]
        {
            use ank_protocol_lido::Lido;
            protocols.insert("lido".into(), Box::new(Lido::default()));
        }

        Ok(WasmEngine {
            engine: Engine::new(protocols, start_ts),
        })
    }

    /// Mutably seed a user's wallet balances.
    /// `delta` is an object like: { "1": "1000000000000000000", "6": "25000000" }
    #[wasm_bindgen]
    pub fn seed_balances(&mut self, user: u64, delta: JsValue) -> Result<(), JsValue> {
        use ank_accounting::{BalancesDelta, TokenId};
        let val: serde_json::Value =
            swb::from_value(delta).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let mut bd = BalancesDelta::default();

        match val {
            serde_json::Value::Object(obj) => {
                for (k, v) in obj {
                    let token = k.parse::<u32>().map(TokenId).map_err(|_| {
                        JsValue::from_str("invalid token key (expect u32 as string)")
                    })?;
                    let delta_i128 = match v {
                        serde_json::Value::String(s) => s
                            .parse::<i128>()
                            .map_err(|_| JsValue::from_str("bad i128 string"))?,
                        serde_json::Value::Number(n) => n
                            .as_i64()
                            .ok_or_else(|| JsValue::from_str("number not i64"))?
                            as i128,
                        _ => return Err(JsValue::from_str("delta values must be string/number")),
                    };
                    bd.0.insert(token, delta_i128);
                }
            }
            _ => return Err(JsValue::from_str("balances delta must be an object")),
        }

        let bal = self.engine.balances_mut(user);
        bal.apply_delta(&bd)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Execute a single bundle against the current registry/time for `user`.
    /// `bundle` must match the serde shape of `TxBundle`.
    #[wasm_bindgen]
    pub fn execute_bundle(&mut self, user: u64, bundle: JsValue) -> Result<JsValue, JsValue> {
        let bundle: TxBundle =
            swb::from_value(bundle).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let outs: Vec<ExecOutcome> =
            execute_bundle(&mut self.engine.protocols, self.engine.ts, user, &bundle)
                .map_err(|e| JsValue::from_str(&e.to_string()))?;
        swb::to_value(&outs).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Tick once using precomputed bundles (planner lives on the TS side).
    /// Pass an array of `TxBundle`.
    #[wasm_bindgen]
    pub fn tick_with_bundles(&mut self, user: u64, bundles: JsValue) -> Result<JsValue, JsValue> {
        let bundles: Vec<TxBundle> =
            swb::from_value(bundles).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let outs = self
            .engine
            .tick_with_bundles(user, bundles)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        swb::to_value(&outs).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Read-only market view for a protocol target (JSON).
    #[wasm_bindgen]
    pub fn view_market(&self, target: String) -> Result<JsValue, JsValue> {
        let v = self
            .engine
            .protocols
            .get(&target)
            .ok_or_else(|| JsValue::from_str("unknown protocol"))?
            .view_market();
        swb::to_value(&v).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Read-only user view for a protocol target (JSON).
    #[wasm_bindgen]
    pub fn view_user(&self, target: String, user: u64) -> Result<JsValue, JsValue> {
        let v = self
            .engine
            .protocols
            .get(&target)
            .ok_or_else(|| JsValue::from_str("unknown protocol"))?
            .view_user(user);
        swb::to_value(&v).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Historical ingestion into a protocol at timestamp `ts`.
    #[wasm_bindgen]
    pub fn apply_historical(
        &mut self,
        target: String,
        ts: u64,
        market_hint: Option<String>,
        payload: JsValue,
    ) -> Result<(), JsValue> {
        let payload: serde_json::Value =
            swb::from_value(payload).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.engine
            .protocols
            .get_mut(&target)
            .ok_or_else(|| JsValue::from_str("unknown protocol"))?
            .apply_historical(ts, market_hint, payload)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }
}
