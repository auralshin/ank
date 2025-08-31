use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

const WAD_F64: f64 = 1e18;
const TICKS_PER_YEAR: f64 = 31_536_000.0; // assume 1s per tick (365d)
const SECS_PER_DAY: u64 = 86_400;
const DAYS_PER_YEAR: f64 = 365.0;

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

    // win/loss counts (per tick)
    wins: u64,
    losses: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/RiskSummary.d.ts")
)]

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
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/RiskSnapshot.d.ts")
)]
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
            // accumulate r_t^2 (variance around 0 for negatives)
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

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/RiskSummaryUsd.d.ts")
)]
pub struct RiskSummaryUsd {
    pub days: u64,
    pub ticks: u64,
    pub min_hf_bps: u64,
    pub max_hf_bps: u64,

    pub max_drawdown_usd: f64, // on per-tick USD series (human scale)
    pub vol_annual: f64,       // annualized stdev of daily returns
    pub sharpe: f64,           // daily → annualized (rf=0)
    pub sortino: f64,          // daily → annualized (rf=0)

    pub initial_net_usd: f64,
    pub terminal_net_usd: f64,
    pub total_pnl_usd: f64,
    pub total_return: f64, // (terminal/initial - 1)
    pub apr: f64,          // simple annualized return
    pub apy: f64,          // compounded annualized

    pub wins: u64,   // #days with positive daily return
    pub losses: u64, // #days with negative daily return
    pub win_rate: f64,
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct RiskAccumulatorUsd {
    // tick-level
    ticks: u64,
    pub min_hf_bps: u64,
    pub max_hf_bps: u64,

    // per-tick USD series for drawdown
    peak_usd: f64,
    pub last_drawdown_usd: f64,
    pub max_drawdown_usd: f64,

    // daily bucketing
    cur_day: Option<u64>, // UTC day key = ts / 86400
    day_close_usd: f64,
    prev_day_close_usd: Option<f64>,
    daily_closes: Vec<(u64, f64)>, // (day_key, close)

    // PnL horizon
    first_ts: Option<u64>,
    last_ts: Option<u64>,
    initial_usd: Option<f64>,
    terminal_usd: f64,

    // win/loss by day
    wins: u64,
    losses: u64,
}

impl RiskAccumulatorUsd {
    pub fn update(&mut self, ts: u64, net_value_e18: u128, hf_bps: u64) -> f64 {
        let ts_sec: u64 = if ts > 100_000_000_000 { ts / 1000 } else { ts };
        let usd = (net_value_e18 as f64) / WAD_F64;

        // ticks / time window
        self.ticks += 1;
        if self.first_ts.is_none() {
            self.first_ts = Some(ts_sec);
        }
        self.last_ts = Some(ts_sec);
        if self.initial_usd.is_none() {
            self.initial_usd = Some(usd);
        }
        self.terminal_usd = usd;

        // HF extrema
        if self.ticks == 1 {
            self.min_hf_bps = hf_bps;
            self.max_hf_bps = hf_bps;
        } else {
            self.min_hf_bps = self.min_hf_bps.min(hf_bps);
            self.max_hf_bps = self.max_hf_bps.max(hf_bps);
        }

        // tick-level drawdown on USD
        if usd > self.peak_usd {
            self.peak_usd = usd;
        }
        let dd = (self.peak_usd - usd).max(0.0);
        self.last_drawdown_usd = dd;
        if dd > self.max_drawdown_usd {
            self.max_drawdown_usd = dd;
        }

        // daily bucketing (UTC)
        let day_key = ts_sec / SECS_PER_DAY;
        match self.cur_day {
            None => {
                self.cur_day = Some(day_key);
                self.day_close_usd = usd;
            }
            Some(d) if d == day_key => {
                // same day, update close
                self.day_close_usd = usd;
            }
            Some(prev) => {
                // day rolled → finalize previous day
                self.daily_close(prev, self.day_close_usd);
                // reset for new day
                self.cur_day = Some(day_key);
                self.day_close_usd = usd;
            }
        }

        dd
    }

    fn daily_close(&mut self, day_key: u64, close_usd: f64) {
        // compute daily return vs previous day close
        if let Some(prev) = self.prev_day_close_usd {
            let r = if prev > 0.0 {
                (close_usd / prev) - 1.0
            } else {
                0.0
            };
            if r > 0.0 {
                self.wins += 1;
            } else if r < 0.0 {
                self.losses += 1;
            }
        }
        self.prev_day_close_usd = Some(close_usd);
        self.daily_closes.push((day_key, close_usd));
    }

    pub fn finalize(mut self) -> RiskSummaryUsd {
        // finalize last open day
        if let Some(d) = self.cur_day {
            self.daily_close(d, self.day_close_usd);
            self.cur_day = None;
        }

        // build daily returns
        let mut rets: Vec<f64> = Vec::new();
        for i in 1..self.daily_closes.len() {
            let p0 = self.daily_closes[i - 1].1;
            let p1 = self.daily_closes[i].1;
            if p0 > 0.0 {
                rets.push((p1 / p0) - 1.0);
            }
        }
        let days = self.daily_closes.len() as u64;

        // stats
        let (mean, std) = mean_std(&rets);
        let downside_std = std_downside(&rets);
        let vol_annual = std * DAYS_PER_YEAR.sqrt();
        let sharpe = if std > 0.0 {
            mean / std * DAYS_PER_YEAR.sqrt()
        } else {
            0.0
        };
        let sortino = if downside_std > 0.0 {
            mean / downside_std * DAYS_PER_YEAR.sqrt()
        } else {
            0.0
        };

        let initial = self.initial_usd.unwrap_or(0.0);
        let terminal = self.terminal_usd;
        let total_ret = if initial > 0.0 {
            (terminal / initial) - 1.0
        } else {
            0.0
        };

        let (apr, apy) = {
            // first_ts/last_ts are guaranteed seconds now
            let years = match (self.first_ts, self.last_ts) {
                (Some(t0), Some(t1)) if t1 > t0 => {
                    ((t1 - t0) as f64) / (SECS_PER_DAY as f64 * DAYS_PER_YEAR)
                }
                _ => 0.0,
            };
            if years > 0.0 {
                let apr = total_ret / years;
                let apy = (1.0 + total_ret).powf(1.0 / years) - 1.0;
                (apr, apy)
            } else {
                (0.0, 0.0)
            }
        };

        let wins = self.wins;
        let losses = self.losses;
        let wl = wins + losses;
        let win_rate = if wl > 0 { wins as f64 / wl as f64 } else { 0.0 };

        RiskSummaryUsd {
            days,
            ticks: self.ticks,
            min_hf_bps: self.min_hf_bps,
            max_hf_bps: self.max_hf_bps,
            max_drawdown_usd: self.max_drawdown_usd,
            vol_annual,
            sharpe,
            sortino,
            initial_net_usd: initial,
            terminal_net_usd: terminal,
            total_pnl_usd: terminal - initial,
            total_return: total_ret,
            apr,
            apy,
            wins,
            losses,
            win_rate,
        }
    }
}

// helpers for USD/daily stats
fn mean_std(xs: &[f64]) -> (f64, f64) {
    let n = xs.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    if n == 1 {
        return (xs[0], 0.0);
    }
    let mean = xs.iter().copied().sum::<f64>() / n as f64;
    let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n as f64 - 1.0);
    (mean, var.sqrt())
}
fn std_downside(xs: &[f64]) -> f64 {
    let downs: Vec<f64> = xs.iter().copied().filter(|r| *r < 0.0).collect();
    if downs.len() < 2 {
        return 0.0;
    }
    let mean = downs.iter().copied().sum::<f64>() / downs.len() as f64;
    let var = downs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (downs.len() as f64 - 1.0);
    var.sqrt()
}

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
