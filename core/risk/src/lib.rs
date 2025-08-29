use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct RiskAccumulator {
    pub n: u64,
    pub min_hf_bps: u64,
    pub max_hf_bps: u64,
    pub max_drawdown_e18: u128,

    // for volatility on net_value_e18 (as f64; derived analytics can use float)
    mean: f64,
    m2: f64,
    running_peak_e18: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiskSummary {
    pub ticks: u64,
    pub min_hf_bps: u64,
    pub max_hf_bps: u64,
    pub max_drawdown_e18: u128,
    pub vol_e18: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RiskSnapshot {
    pub ts: u64,
    pub wallet_value_e18: u128,
    pub deposit_value_e18: u128,
    pub debt_value_e18: u128,
    pub net_value_e18: u128, // wallet + deposits - debt
    pub ltv_bps: u64,        // 0..10000
    pub hf_bps: u64,         // Health Factor scaled by 1e4 (HF * 1e4)
}

impl RiskAccumulator {
    pub fn update(&mut self, net_value_e18: u128, hf_bps: u64) {
        self.n += 1;
        self.min_hf_bps = if self.n == 1 {
            hf_bps
        } else {
            self.min_hf_bps.min(hf_bps)
        };
        self.max_hf_bps = if self.n == 1 {
            hf_bps
        } else {
            self.max_hf_bps.max(hf_bps)
        };

        // drawdown
        if net_value_e18 > self.running_peak_e18 {
            self.running_peak_e18 = net_value_e18;
        }
        let dd = self.running_peak_e18.saturating_sub(net_value_e18);
        if dd > self.max_drawdown_e18 {
            self.max_drawdown_e18 = dd;
        }

        // Welford for volatility on e18 values
        let x = net_value_e18 as f64;
        let delta = x - self.mean;
        self.mean += delta / (self.n as f64);
        let delta2 = x - self.mean;
        self.m2 += delta * delta2;
    }

    pub fn finalize(&self) -> RiskSummary {
        let var = if self.n > 1 {
            self.m2 / ((self.n - 1) as f64)
        } else {
            0.0
        };
        RiskSummary {
            ticks: self.n,
            min_hf_bps: self.min_hf_bps,
            max_hf_bps: self.max_hf_bps,
            max_drawdown_e18: self.max_drawdown_e18,
            vol_e18: var.sqrt(),
        }
    }
}

/// Parse Aave views and compute value metrics (single-asset friendly).
/// `aave_user`: { deposits: {tokenId: "units"}, debts: {tokenId: "units"} }
/// `aave_mkt`:  { reserves: {tokenId: { ltv_bps, liq_threshold_bps, price_e18 }}}
pub fn compute_aave_values_from_views(
    aave_user: &serde_json::Value,
    aave_mkt: &serde_json::Value,
) -> (
    u128, /*dep_val*/
    u128, /*debt_val*/
    u64,  /*ltv_bps*/
    u64,  /*hf_bps*/
) {
    let mut dep_val: u128 = 0;
    let mut debt_val: u128 = 0;

    let reserves = aave_mkt
        .get("reserves")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    let parse_units = |s: &serde_json::Value| -> u128 {
        match s {
            serde_json::Value::String(t) => t.parse::<u128>().unwrap_or(0),
            serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
            _ => 0,
        }
    };

    if let Some(deps) = aave_user.get("deposits").and_then(|v| v.as_object()) {
        for (k, v) in deps {
            let units = parse_units(v);
            if let Some(r) = reserves.get(k) {
                let price_e18 = r.get("price_e18").map(parse_units).unwrap_or(0);
                dep_val = dep_val.saturating_add(wad_mul(units, price_e18));
            }
        }
    }
    if let Some(debts) = aave_user.get("debts").and_then(|v| v.as_object()) {
        for (k, v) in debts {
            let units = parse_units(v);
            if let Some(r) = reserves.get(k) {
                let price_e18 = r.get("price_e18").map(parse_units).unwrap_or(0);
                debt_val = debt_val.saturating_add(wad_mul(units, price_e18));
            }
        }
    }

    let ltv_bps = if dep_val == 0 {
        0
    } else {
        ((debt_val as u128) * 10_000 / dep_val) as u64
    };

    // HF ~= (Collateral * LT) / Debt
    let mut liq_threshold_bps: u128 = 0;
    // take minimum LT across reserves present (single-asset → just that one)
    for (_k, r) in reserves.iter() {
        if let Some(lt) = r.get("liq_threshold_bps").and_then(|x| x.as_u64()) {
            let lt = lt as u128;
            if liq_threshold_bps == 0 || lt < liq_threshold_bps {
                liq_threshold_bps = lt;
            }
        }
    }
    let hf_bps: u64 = if debt_val == 0 {
        u64::MAX
    } else {
        let num = dep_val.saturating_mul(liq_threshold_bps);
        ((num / 10_000).saturating_mul(10_000) / debt_val) as u64
    };

    (dep_val, debt_val, ltv_bps, hf_bps)
}

// WAD helpers (duplicate tiny helpers to avoid a hard dep on ank-math)
const WAD: u128 = 1_000_000_000_000_000_000u128;
fn wad_mul(a: u128, b: u128) -> u128 {
    a.saturating_mul(b) / WAD
}
