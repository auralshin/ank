#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Aggregated re-exports of the ank core crates.
//!
//! Example:
//! ```rust
//! use ank::accounting::Balances;
//! use ank::engine::Engine;
//! ```

/// `ank-accounting` → `ank::accounting::*`.
pub mod accounting {
    pub use ank_accounting::*;
}
/// `ank-protocol` → `ank::protocol::*`
pub mod protocol {
    pub use ank_protocol::*;
}
/// `ank-math` → `ank::math::*`
pub mod math {
    pub use ank_math::*;
}
/// `ank-common` → `ank::common::*`
pub mod common {
    pub use ank_common::*;
}
/// `ank-oracle` → `ank::oracle::*`
pub mod oracle {
    pub use ank_oracle::*;
}
/// `ank-exec` → `ank::exec::*`
pub mod exec {
    pub use ank_exec::*;
}
/// `ank-risk` → `ank::risk::*`
pub mod risk {
    pub use ank_risk::*;
}
/// `ank-replay` → `ank::replay::*`
pub mod replay {
    pub use ank_replay::*;
}
/// `ank-engine` → `ank::engine::*`
pub mod engine {
    pub use ank_engine::*;
}
/// `ank-agents` → `ank::agents::*`
pub mod agents {
    pub use ank_agents::*;
}
/// `ank-opt` → `ank::opt::*`
pub mod opt {
    pub use ank_opt::*;
}
