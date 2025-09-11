#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Stateless execution helpers for calling protocols.
//!
//! This crate/module provides:
//! - [`Tx`] and [`TxBundle`] — minimal transaction types,
//! - [`ExecStage`] — hook stages for the callback API,
//! - [`execute_tx_with_cb`] / [`execute_bundle_with_cb`] — stateless drivers that
//!   let the caller (e.g., the engine) handle balances, fees, and metrics,
//! - [`execute_bundle`] — a simple, non-callback convenience helper.
//!
//! ## Design
//! - The **exec layer is stateless**: it only looks up the target protocol and calls
//!   `Protocol::execute`, returning the [`ExecOutcome`].
//! - Any **stateful concerns** (fees, balance mutations, metrics, rollback, etc.) must be
//!   implemented by the caller via the callback supplied to `*_with_cb` functions.
//!
//! ## Gas semantics (via the engine/caller)
//! - If [`Tx::gas_limit`] is `Some`, callers typically **precharge** `gas_limit * gas_price`
//!   at [`ExecStage::PreTx`] and **refund** on [`ExecStage::PostTx`] using `outcome.gas_used`.
//! - If `gas_limit` is `None`, callers often **post-charge** by `outcome.gas_used` in `PostTx`.
//!
//! > Note: Examples below are `no_run` because they depend on your wider project types.

use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

use ank_accounting::{Timestamp, UserId};
use ank_protocol::{Action, ExecOutcome, Protocol};

/// A single protocol call to be executed by the engine/runner.
///
/// The `exec` layer does not interpret the `action`; it is passed through to the
/// target protocol, which is looked up by [`Tx::to`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct Tx {
    /// Target protocol id (e.g., `"aave-v3"`, `"uniswap-v3"`).
    pub to: String,
    /// Opaque action payload. Each protocol parses and validates its own actions.
    ///
    /// When `ts-bindings` are enabled, this is exported as `any` to TypeScript.
    #[cfg_attr(feature = "ts-bindings", ts(type = "any"))]
    pub action: Action,
    /// Optional gas limit for **precharge/refund** flows.
    ///
    /// - If `Some(limit)`, callers can precharge `limit * gas_price` at [`ExecStage::PreTx`]
    ///   and refund the unused portion after execution.
    /// - If `None`, callers typically post-charge by `outcome.gas_used` at [`ExecStage::PostTx`].
    #[serde(default)]
    pub gas_limit: Option<u64>,
}

/// A sequence of transactions to be executed for a single user.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct TxBundle {
    /// Ordered list of transactions.
    pub txs: Vec<Tx>,
}

/// Execution phases observed by the callback passed to the `*_with_cb` helpers.
///
/// The callback is invoked:
/// - once with [`ExecStage::PreTx`] **before** calling `Protocol::execute`,
/// - once with [`ExecStage::PostTx`] **after** obtaining the [`ExecOutcome`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecStage {
    /// Pre-execution hook — ideal for preflight checks and **precharge** of gas.
    PreTx,
    /// Post-execution hook — ideal for applying deltas and **charging/refunding** fees.
    PostTx,
}

/// Execute a **single** tx with a user-supplied callback.
///
/// The callback can mutate external state (e.g., balances, metrics, fee buckets)
/// by capturing environment by mutable reference.
///
/// # Errors
/// - Returns any error surfaced by `Protocol::execute`.
/// - Returns any error your callback chooses to return at either stage.
///
/// # Example
/// ```rust,no_run
/// # use indexmap::IndexMap;
/// # use ank_accounting::{Timestamp, UserId};
/// # use ank_protocol::{Protocol, ExecOutcome};
/// # use ank_exec::{Tx, ExecStage, execute_tx_with_cb};
/// # fn proto_map() -> IndexMap<String, Box<dyn Protocol>> { unimplemented!() }
/// let mut protocols = proto_map();
/// let ts: Timestamp = 0;
/// let user: UserId = 1;
/// let tx = Tx { to: "uniswap-v3".into(), action: ank_protocol::Action::Custom(serde_json::json!({})), gas_limit: None };
///
/// let mut cb = |stage: ExecStage, _tx: &Tx, out: Option<&ExecOutcome>| -> anyhow::Result<()> {
///     match stage {
///         ExecStage::PreTx => { /* preflight / precharge */ }
///         ExecStage::PostTx => { let _out = out.unwrap(); /* apply deltas / fees */ }
///     }
///     Ok(())
/// };
///
/// let outcome = execute_tx_with_cb(&mut protocols, ts, user, &tx, &mut cb)?;
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn execute_tx_with_cb<F>(
    protocols: &mut IndexMap<String, Box<dyn Protocol>>,
    ts: Timestamp,
    user: UserId,
    tx: &Tx,
    cb: &mut F,
) -> Result<ExecOutcome>
where
    F: FnMut(ExecStage, &Tx, Option<&ExecOutcome>) -> anyhow::Result<()>,
{
    // Pre-flight / pre-charge
    cb(ExecStage::PreTx, tx, None)?;

    // Execute (limit mutable borrow of `protocols` to this block)
    let outcome = {
        let p = protocols
            .get_mut(&tx.to)
            .ok_or_else(|| anyhow::anyhow!("unknown protocol target {}", tx.to))?;
        p.execute(ts, user, tx.action.clone())?
    };

    // Commit / post-charge
    cb(ExecStage::PostTx, tx, Some(&outcome))?;

    Ok(outcome)
}

/// Execute **all** txs in a bundle with the same callback.
///
/// Stops on the first error (either from `Protocol::execute` or from the callback).
///
/// # Example
/// ```rust,no_run
/// # use indexmap::IndexMap;
/// # use ank_accounting::{Timestamp, UserId};
/// # use ank_protocol::{Protocol, ExecOutcome};
/// # use ank_exec::{Tx, TxBundle, ExecStage, execute_bundle_with_cb};
/// # fn proto_map() -> IndexMap<String, Box<dyn Protocol>> { unimplemented!() }
/// let mut protocols = proto_map();
/// let ts: Timestamp = 0;
/// let user: UserId = 1;
/// let bundle = TxBundle { txs: vec![Tx { to: "dex".into(), action: ank_protocol::Action::Custom(serde_json::json!({})), gas_limit: Some(200_000) }] };
///
/// let outcomes = execute_bundle_with_cb(&mut protocols, ts, user, &bundle, |stage, _tx, _out| {
///     match stage {
///         ExecStage::PreTx => { /* reserve gas / preflight */ }
///         ExecStage::PostTx => { /* apply deltas / refund */ }
///     }
///     Ok(())
/// })?;
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn execute_bundle_with_cb<F>(
    protocols: &mut IndexMap<String, Box<dyn Protocol>>,
    ts: Timestamp,
    user: UserId,
    bundle: &TxBundle,
    mut cb: F,
) -> Result<Vec<ExecOutcome>>
where
    F: FnMut(ExecStage, &Tx, Option<&ExecOutcome>) -> anyhow::Result<()>,
{
    let mut outs = Vec::with_capacity(bundle.txs.len());
    for tx in &bundle.txs {
        let out = execute_tx_with_cb(protocols, ts, user, tx, &mut cb)?;
        outs.push(out);
    }
    Ok(outs)
}

/// Convenience helper that executes a bundle **without** callbacks.
///
/// This is suitable when the caller does not need to track balances, fees,
/// or any side effects and only wants raw [`ExecOutcome`] values.
pub fn execute_bundle(
    protocols: &mut IndexMap<String, Box<dyn Protocol>>,
    ts: Timestamp,
    user: UserId,
    bundle: &TxBundle,
) -> Result<Vec<ExecOutcome>> {
    let mut outcomes = Vec::with_capacity(bundle.txs.len());
    for tx in &bundle.txs {
        let p = protocols
            .get_mut(&tx.to)
            .ok_or_else(|| anyhow::anyhow!("unknown protocol target {}", tx.to))?;
        let out = p.execute(ts, user, tx.action.clone())?;
        outcomes.push(out);
    }
    Ok(outcomes)
}
