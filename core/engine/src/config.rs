#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Fee configuration and gas pricing policies for the engine.
//!
//! Enabled behind the `fees` feature flag. Provides:
//! - [`GasPricePolicy`] — how gas price (in gwei) is resolved,
//! - [`OnShortfall`] — what happens if a user can’t pay fees,
//! - [`FeesConfig`] — full configuration struct.

use ank_accounting::{Timestamp, TokenId};
use std::fmt;
use std::sync::Arc;

/// Gas price policy (in gwei).
#[cfg(feature = "fees")]
#[derive(Clone, Debug)]
pub enum GasPricePolicy {
    /// Fixed gas price in gwei (1e9 wei).
    FixedGwei(u64),
    /// Callback: compute gas price (in gwei) for the given timestamp.
    Callback(Arc<dyn Fn(Timestamp) -> u64 + Send + Sync>),
}

/// Behavior when user balance is insufficient to cover gas.
#[cfg(feature = "fees")]
#[derive(Clone, Debug)]
pub enum OnShortfall {
    /// Reject the tx **before** execution (only possible when precharge is used).
    RejectTx,
    /// Allow execution and record debt (negative balance).
    AllowDebt,
}

#[cfg(feature = "fees")]
impl Default for OnShortfall {
    fn default() -> Self {
        Self::RejectTx
    }
}

/// Full configuration for charging gas fees.
///
/// # Example
/// ```rust
/// # use ank_accounting::TokenId;
/// # use your_crate::{FeesConfig, GasPricePolicy, OnShortfall};
/// let cfg = FeesConfig {
///     gas_token: TokenId(1),                   // e.g. ETH
///     price: GasPricePolicy::FixedGwei(5),     // 5 gwei
///     on_shortfall: OnShortfall::RejectTx,
/// };
/// ```
#[cfg(feature = "fees")]
#[derive(Clone, Debug)]
pub struct FeesConfig {
    /// Token used to pay gas (usually the native coin).
    pub gas_token: TokenId,
    /// Gas price policy.
    pub price: GasPricePolicy,
    /// Action to take if user cannot pay.
    pub on_shortfall: OnShortfall,
}

#[cfg(feature = "fees")]
impl FeesConfig {
    /// Convenience constructor for a fixed gas price config.
    pub fn fixed(gas_token: TokenId, gwei: u64) -> Self {
        Self {
            gas_token,
            price: GasPricePolicy::FixedGwei(gwei),
            on_shortfall: OnShortfall::RejectTx,
        }
    }
}
