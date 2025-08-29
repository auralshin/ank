use serde::{Deserialize, Serialize};

const WAD_F64: f64 = 1e18;
const TICKS_PER_YEAR: f64 = 31_536_000.0; // assume 1s per tick (365d)

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct RiskAccumulator {
    // ticks observed (calls to update)
    pub n: u64,
    pub min_hf_bps: u64,
    pub max_hf_bps: u64,
    pub max_drawdown_e18: u128,

    // drawdown state
    running_peak_e18: u128,
    pub last_drawdown_e18: u128,

    // equity series state (for returns)
    initial_net_e18: u128,
    last_net_e18: u128,
    terminal_net_e18: u128,

    // returns Welford (per-tick simple returns)
    ret_n: u64,
    ret_mean: f64,
    ret_m2: f64,

    // downside deviation (only negative returns)
    dd_n: u64,
    dd_m2: f64,

    // win/loss counts
    wins: u64,
    losses: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiskSummary {
    pub ticks: u64,
    pub min_hf_bps: u64,
    pub max_hf_bps: u64,
    pub max_drawdown_e18: u128,

    /// Annualized volatility of returns (per-tick → annualized), unitless.
    pub vol_annual: f64,
    /// Sharpe with rf=0 (annualized).
    pub sharpe: f64,
    /// Sortino with rf=0 (annualized).
    pub sortino: f64,

    /// Terminal net, initial net, and total PnL (all in e18).
    pub terminal_net_e18: u128,
    pub initial_net_e18: u128,
    pub total_pnl_e18: i128,

    /// Total return over the run (unitless), APR (linearized), APY (compounded).
    pub total_return: f64,
    pub apr: f64,
    pub apy: f64,

    /// Win/loss counts and win rate.
    pub wins: u64,
    pub losses: u64,
    pub win_rate: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RiskSnapshot {
    pub ts: u64,
    pub wallet_value_e18: u128,
    pub deposit_value_e18: u128,
    pub debt_value_e18: u128,
    pub net_value_e18: u128,
    pub ltv_bps: u64,
    pub hf_bps: u64,
}

impl RiskAccumulator {
    /// Update with current net value (e18) and HF (bp). Returns current drawdown (e18).
    pub fn update(&mut self, net_value_e18: u128, hf_bps: u64) -> u128 {
        self.n += 1;

        // HF extrema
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

        // Initialize equity series bounds
        if self.n == 1 {
            self.initial_net_e18 = net_value_e18;
            self.last_net_e18 = net_value_e18;
            self.terminal_net_e18 = net_value_e18;
            self.running_peak_e18 = net_value_e18;
            self.last_drawdown_e18 = 0;
            return 0;
        }

        // Drawdown tracking
        if net_value_e18 > self.running_peak_e18 {
            self.running_peak_e18 = net_value_e18;
        }
        let dd = self.running_peak_e18.saturating_sub(net_value_e18);
        if dd > self.max_drawdown_e18 {
            self.max_drawdown_e18 = dd;
        }
        self.last_drawdown_e18 = dd;

        // Per-tick simple return r_t = net_t / net_{t-1} - 1
        let prev = self.last_net_e18 as f64 / WAD_F64;
        let curr = net_value_e18 as f64 / WAD_F64;
        let r_t = if prev <= 0.0 {
            0.0
        } else {
            (curr / prev) - 1.0
        };

        // Welford on returns
        self.ret_n += 1;
        let delta = r_t - self.ret_mean;
        self.ret_mean += delta / (self.ret_n as f64);
        let delta2 = r_t - self.ret_mean;
        self.ret_m2 += delta * delta2;

        // Downside deviation (only negative returns)
        if r_t < 0.0 {
            self.dd_n += 1;
            // Welford on negative returns around 0 (target = 0 → use value as dev)
            // Equivalent to variance of negative returns relative to 0:
            // accumulate r_t^2
            self.dd_m2 += r_t * r_t;
            self.losses += 1;
        } else {
            self.wins += 1;
        }

        // advance equity state
        self.last_net_e18 = net_value_e18;
        self.terminal_net_e18 = net_value_e18;

        dd
    }

    pub fn finalize(&self) -> RiskSummary {
        // Returns volatility per tick
        let stdev_per_tick = if self.ret_n > 1 {
            (self.ret_m2 / ((self.ret_n - 1) as f64)).sqrt()
        } else {
            0.0
        };
        // Annualize returns stats
        let vol_annual = stdev_per_tick * TICKS_PER_YEAR.sqrt();
        let mean_per_tick = self.ret_mean;
        let mean_annual = mean_per_tick * TICKS_PER_YEAR;
        let sharpe = if vol_annual > 0.0 {
            mean_annual / vol_annual
        } else {
            0.0
        };

        // Downside deviation (per tick) → annualized
        let downside_per_tick = if self.dd_n > 1 {
            (self.dd_m2 / ((self.dd_n - 1) as f64)).sqrt()
        } else {
            0.0
        };
        let downside_annual = downside_per_tick * TICKS_PER_YEAR.sqrt();
        let sortino = if downside_annual > 0.0 {
            mean_annual / downside_annual
        } else {
            0.0
        };

        // Totals & rates
        let init = self.initial_net_e18 as f64 / WAD_F64;
        let term = self.terminal_net_e18 as f64 / WAD_F64;
        let total_return = if init > 0.0 { (term / init) - 1.0 } else { 0.0 };
        let horizon_ticks = self.ret_n.max(1) as f64;
        let apr = total_return * (TICKS_PER_YEAR / horizon_ticks); // linearized
        let apy = if init > 0.0 && horizon_ticks > 0.0 {
            (term / init).powf(TICKS_PER_YEAR / horizon_ticks) - 1.0
        } else {
            0.0
        };

        let total_pnl_e18 = (self.terminal_net_e18 as i128) - (self.initial_net_e18 as i128);
        let wins = self.wins;
        let losses = self.losses;
        let win_rate = if wins + losses > 0 {
            (wins as f64) / ((wins + losses) as f64)
        } else {
            0.0
        };

        RiskSummary {
            ticks: self.n,
            min_hf_bps: self.min_hf_bps,
            max_hf_bps: self.max_hf_bps,
            max_drawdown_e18: self.max_drawdown_e18,

            vol_annual,
            sharpe,
            sortino,

            terminal_net_e18: self.terminal_net_e18,
            initial_net_e18: self.initial_net_e18,
            total_pnl_e18,

            total_return,
            apr,
            apy,

            wins,
            losses,
            win_rate,
        }
    }
}

/// Compute aggregate values from Aave views.
/// NOTE: values are `units * price_e18` (not `wad_mul`).
pub fn compute_aave_values_from_views(
    aave_user: &serde_json::Value,
    aave_mkt: &serde_json::Value,
) -> (
    u128, /*dep_val_e18*/
    u128, /*debt_val_e18*/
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
                dep_val = dep_val.saturating_add(units.saturating_mul(price_e18));
            }
        }
    }
    if let Some(debts) = aave_user.get("debts").and_then(|v| v.as_object()) {
        for (k, v) in debts {
            let units = parse_units(v);
            if let Some(r) = reserves.get(k) {
                let price_e18 = r.get("price_e18").map(parse_units).unwrap_or(0);
                debt_val = debt_val.saturating_add(units.saturating_mul(price_e18));
            }
        }
    }

    let ltv_bps = if dep_val == 0 {
        0
    } else {
        (debt_val.saturating_mul(10_000) / dep_val) as u64
    };

    // HF ≈ (Collateral * LT) / Debt. Use min(liq_threshold_bps) across reserves.
    let mut liq_threshold_bps: u128 = 0;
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
