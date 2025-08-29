use serde::{Deserialize, Serialize};
use ank_accounting::{Timestamp};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RiskSnapshot {
    pub ts: Timestamp,
    pub notes: String,
}
