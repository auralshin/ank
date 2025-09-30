#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Protocol interface and execution results for `ank`.
//!
//! This module defines the minimal surface for integrating DeFi protocols
//! with the engine/runtime:
//!
//! - [`Action`] — opaque input sent to a protocol
//! - [`Event`] — structured/opaque events emitted by a protocol
//! - [`ExecOutcome`] — result of executing a single action
//! - [`Protocol`] — trait each on-chain/off-chain protocol must implement
//!
//! ## Notes
//! - Amounts and balance updates are carried via [`BalancesDelta`] (token → i128,
//!   serialized as strings in TS/JSON).
//! - Gas usage is modeled as [`U64S`] (a `u64` **serialized as string**) to avoid
//!   precision loss in JS runtimes.
//!
//! ## Example
//! ```rust,no_run
//! use anyhow::Result;
//! use ank_accounting::{BalancesDelta, Timestamp, UserId, TokenId};
//! use ank_protocol::{Action, ExecOutcome, Event, Protocol};
//!
//! struct MyProto;
//! impl Protocol for MyProto {
//!     fn id(&self) -> &'static str { "my-proto" }
//!
//!     fn execute(&mut self, _ts: Timestamp, _user: UserId, action: Action) -> Result<ExecOutcome> {
//!         // parse your action here; this example just credits token 0 by 1e18
//!         let mut delta = BalancesDelta::default();
//!         delta.0.insert(TokenId(0), 1_000_000_000_000_000_000i128);
//!         Ok(ExecOutcome {
//!             delta,
//!             gas_used: 210_000u64.into(),               // wrap into U64S
//!             events: vec![Event::Info(format!("ok: {:?}", action))],
//!         })
//!     }
//! }
//! ```

use ank_accounting::{BalancesDelta, Timestamp, UserId};
use ank_common::num_str::U64S;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

/// An instruction sent to a protocol.
///
/// This enum keeps the core protocol surface **format-agnostic**:
/// you can either use the predefined [`Action::Noop`] or a custom payload.
///
/// When the `ts-bindings` feature is enabled, `Custom` is exported to TS as `any`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum Action {
    /// No operation (useful for smoke tests or heartbeat calls).
    Noop,
    /// Arbitrary JSON payload (protocol-specific schema).
    ///
    /// In TypeScript this is emitted as `any`; individual SDKs can
    /// provide strongly-typed builders around it.
    #[cfg_attr(feature = "ts-bindings", ts(type = "any"))]
    Custom(serde_json::Value),
}

/// An event emitted by a protocol during execution.
///
/// Use `Info` for simple textual logs; use `Custom` for structured data.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum Event {
    /// Human-readable note (for logs/inspection).
    Info(String),
    /// Structured/opaque event payload.
    #[cfg_attr(feature = "ts-bindings", ts(type = "any"))]
    Custom(serde_json::Value),
}

/// Result of executing a single [`Action`] on a protocol.
///
/// - [`ExecOutcome::delta`] is applied by the engine to the user's balances
///   **after** execution (subject to engine policies/fees).
/// - [`ExecOutcome::gas_used`] reports the protocol-estimated gas cost.
/// - [`ExecOutcome::events`] carries human/structured telemetry.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct ExecOutcome {
    /// Balance updates in e18 units: `token → i128` (serialized as strings in TS).
    ///
    /// Positive values credit the user; negatives debit the user.
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<number, string>"))]
    pub delta: BalancesDelta,

    /// Gas consumed for this action (protocol’s estimate/measurement).
    ///
    /// Wrapped in [`U64S`] so JSON/TS use string representation (safe for JS).
    pub gas_used: U64S,

    /// Optional events emitted during execution.
    pub events: Vec<Event>,
}

/// Trait that integrates a protocol with the engine.
///
/// A protocol implementation must be `Send + Sync` so it can be hosted by
/// multithreaded runners. The engine calls:
///
/// - [`Protocol::on_tick`] once per global tick (e.g., to advance funding, decay, etc.)
/// - [`Protocol::execute`] to apply a user action and get an [`ExecOutcome`]
/// - optional read-only views via [`Protocol::view_user`] / [`Protocol::view_market`]
pub trait Protocol: Send + Sync {
    /// Stable identifier for the protocol (e.g., `"aave-v3"`, `"uniswap-v3"`).
    fn id(&self) -> &'static str;

    /// Execute an [`Action`] at `ts` on behalf of `user`, returning an [`ExecOutcome`].
    ///
    /// The implementor is responsible for:
    /// - validating and applying the action to internal state,
    /// - computing the resulting balance delta,
    /// - estimating/measuring `gas_used`,
    /// - emitting any events of interest.
    fn execute(&mut self, ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome>;

    /// Optional per-user read-only view (free-shape JSON).
    ///
    /// Useful for UI/debugging and agent decision-making.
    fn view_user(&self, _user: UserId) -> serde_json::Value {
        serde_json::json!({})
    }

    /// Optional market-wide read-only view (free-shape JSON).
    ///
    /// Should be cheap to compute; cached if necessary.
    fn view_market(&self) -> serde_json::Value {
        serde_json::json!({})
    }

    /// Apply historical data (e.g., chain events, exogenous updates).
    ///
    /// Engines/replayers can call this to feed protocol state with externally
    /// sourced data at a given timestamp.
    fn apply_historical(
        &mut self,
        _ts: Timestamp,
        _market_hint: Option<String>,
        _payload: serde_json::Value,
    ) -> Result<()> {
        Ok(())
    }

    /// Per-tick callback to advance protocol state (funding, interest, decay, etc.).
    fn on_tick(&mut self, _ts: Timestamp) -> Result<()> {
        Ok(())
    }
}
