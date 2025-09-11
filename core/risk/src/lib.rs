#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Risk accumulation, summaries, and protocol-specific valuation helpers.
//!
//! This module provides two complementary trackers:
//!
//! - [`RiskAccumulator`] — tick-level metrics in **e18 units** (engine-native).
//! - [`RiskAccumulatorUsd`] — day-bucketed metrics in **USD (f64)** for
//    human-scale analytics.
//!
//! It also includes helpers to derive values from protocol views:
//! - [`compute_aave_values_from_views`]
//! - [`compute_uniswap_values_from_views`]
//!
//! ## Conventions
//! - Amounts denominated in on-chain “wei style” use **e18 scaling**.
//! - Annualization assumes 365 days and, for tick-level stats, infers an
//!   effective ticks-per-year when timestamps are present.

use ank_common::num_str::{I128S, U128S, U64S};
use ank_math::{liquidity_math, tick_math, wad_mul, Q96};
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

/// Floating-point WAD scale (`1e18`) for conversions.
const WAD_F64: f64 = 1e18;
/// Default ticks per year when timestamps are absent (1s ticks × 365d).
const TICKS_PER_YEAR: f64 = 31_536_000.0; // assume 1s per tick (365d)
/// Seconds per day.
const SECS_PER_DAY: u64 = 86_400;
/// Days per (civil) year used for annualization.
const DAYS_PER_YEAR: f64 = 365.0;

/// Tick-level accumulator of portfolio risk metrics in **e18** space.
///
/// Call [`RiskAccumulator::update`] once per tick with current net equity and
/// health factor (in bps). When the backtest/ABM run ends, call
/// [`RiskAccumulator::finalize`] to obtain a summary snapshot.
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct RiskAccumulator {
    /// Number of `update` observations (ticks).
    pub n: u64,
    /// Minimum observed health factor (bps).
    pub min_hf_bps: u64,
    /// Maximum observed health factor (bps).
    pub max_hf_bps: u64,
    /// Maximum drawdown in e18 units, tracked over the run.
    pub max_drawdown_e18: u128,

    // drawdown state
    running_peak_e18: u128,
    /// Last computed drawdown in e18 units.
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

    first_ts: Option<u64>,
    last_ts: Option<u64>,
}

// ------------------------------
// JSON/TS-FACING SUMMARY (newtypes)
// ------------------------------

/// Compact summary produced by [`RiskAccumulator::finalize`].
///
/// Numeric identifiers and e18 amounts are wrapped in string-serialized
/// types (`U64S`, `U128S`, `I128S`) so JSON/TS never lose precision.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct RiskSummary {
    /// Number of ticks observed.
    pub ticks: U64S,
    /// Minimum observed health factor (bps).
    pub min_hf_bps: U64S,
    /// Maximum observed health factor (bps).
    pub max_hf_bps: U64S,
    /// Max drawdown in e18.
    pub max_drawdown_e18: U128S,

    /// Annualized volatility (from per-tick simple returns).
    pub vol_annual: f64,
    /// Annualized Sharpe ratio (rf = 0).
    pub sharpe: f64,
    /// Annualized Sortino ratio (rf = 0).
    pub sortino: f64,

    /// Terminal net equity (e18).
    pub terminal_net_e18: U128S,
    /// Initial net equity (e18).
    pub initial_net_e18: U128S,
    /// Total PnL over the run (e18, signed).
    pub total_pnl_e18: I128S,

    /// Total return (terminal / initial − 1).
    pub total_return: f64,
    /// Time-based APR (linearized).
    pub apr: f64,
    /// Time-based APY (compounded).
    pub apy: f64,

    /// Number of up ticks.
    pub wins: U64S,
    /// Number of down ticks.
    pub losses: U64S,
    /// `wins / (wins + losses)`.
    pub win_rate: f64,
}

/// One-tick snapshot of wallet/health state (all e18 except `*_bps`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct RiskSnapshot {
    /// Timestamp for this snapshot (seconds or ms; ms are auto-normalized).
    pub ts: u64,
    /// Total wallet value in e18 (sum of assets).
    pub wallet_value_e18: u128,
    /// Collateral/deposits value in e18.
    pub deposit_value_e18: u128,
    /// Debt value in e18.
    pub debt_value_e18: u128,
    /// Net equity in e18.
    pub net_value_e18: u128,
    /// Loan-to-value in bps.
    pub ltv_bps: u64,
    /// Health factor in bps (higher is safer).
    pub hf_bps: u64,
}

impl RiskAccumulator {
    /// Update the accumulator with the current **net value (e18)** and **HF (bps)**.
    ///
    /// Timestamps may be in seconds or milliseconds; milliseconds are converted
    /// to seconds automatically for horizon/annualization.
    ///
    /// Returns the **current drawdown** in e18 after the update.
    #[inline]
    #[must_use]
    pub fn update(&mut self, ts: u64, net_value_e18: u128, hf_bps: u64) -> u128 {
        let ts_sec: u64 = if ts > 100_000_000_000 { ts / 1000 } else { ts };
        self.n += 1;
        if self.first_ts.is_none() {
            self.first_ts = Some(ts_sec);
        }
        self.last_ts = Some(ts_sec);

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

    /// Finalize and produce a [`RiskSummary`].
    ///
    /// If timestamps were observed, annualization uses the actual horizon;
    /// otherwise, it falls back to `TICKS_PER_YEAR`.
    #[inline]
    #[must_use]
    pub fn finalize(&self) -> RiskSummary {
        // Per-tick stdev
        let stdev_per_tick = if self.ret_n > 1 {
            (self.ret_m2 / ((self.ret_n - 1) as f64)).sqrt()
        } else {
            0.0
        };
        let years = match (self.first_ts, self.last_ts) {
            (Some(t0), Some(t1)) if t1 > t0 => {
                (t1 - t0) as f64 / (SECS_PER_DAY as f64 * DAYS_PER_YEAR)
            }
            _ => 0.0,
        };
        let ticks = self.ret_n.max(1) as f64;
        let eff_tpy = if years > 0.0 {
            ticks / years
        } else {
            TICKS_PER_YEAR
        };

        let vol_annual = stdev_per_tick * eff_tpy.sqrt();
        let mean_per_tick = self.ret_mean;
        let mean_annual = mean_per_tick * eff_tpy;
        let sharpe = if vol_annual > 0.0 {
            mean_annual / vol_annual
        } else {
            0.0
        };

        let downside_per_tick = if self.dd_n > 1 {
            (self.dd_m2 / ((self.dd_n - 1) as f64)).sqrt()
        } else {
            0.0
        };
        let downside_annual = downside_per_tick * eff_tpy.sqrt();
        let sortino = if downside_annual > 0.0 {
            mean_annual / downside_annual
        } else {
            0.0
        };

        let init = self.initial_net_e18 as f64 / WAD_F64;
        let term = self.terminal_net_e18 as f64 / WAD_F64;
        let total_return = if init > 0.0 { (term / init) - 1.0 } else { 0.0 };

        let (apr, apy) = if years > 0.0 && init > 0.0 && term > 0.0 {
            let ln_total = (term / init).ln();
            let apr = total_return / years;
            let apy = (ln_total / years).exp() - 1.0;
            (apr, apy)
        } else {
            let horizon_ticks = ticks;
            let apr = if horizon_ticks > 0.0 {
                total_return * (TICKS_PER_YEAR / horizon_ticks)
            } else {
                0.0
            };
            let apy = if init > 0.0 && horizon_ticks > 0.0 {
                (term / init).powf(TICKS_PER_YEAR / horizon_ticks) - 1.0
            } else {
                0.0
            };
            (apr, apy)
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
            ticks: U64S(self.n),
            min_hf_bps: U64S(self.min_hf_bps),
            max_hf_bps: U64S(self.max_hf_bps),
            max_drawdown_e18: U128S(self.max_drawdown_e18),

            vol_annual,
            sharpe,
            sortino,

            terminal_net_e18: U128S(self.terminal_net_e18),
            initial_net_e18: U128S(self.initial_net_e18),
            total_pnl_e18: I128S(total_pnl_e18),

            total_return,
            apr,
            apy,

            wins: U64S(wins),
            losses: U64S(losses),
            win_rate,
        }
    }
}

/// Human-scale (USD, f64) summary of risk over day buckets.
///
/// Produced by [`RiskAccumulatorUsd::finalize`].
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct RiskSummaryUsd {
    /// Number of distinct days observed.
    pub days: u64,
    /// Number of ticks observed.
    pub ticks: u64,
    /// Minimum observed health factor (bps).
    pub min_hf_bps: u64,
    /// Maximum observed health factor (bps).
    pub max_hf_bps: u64,

    /// Maximum drawdown on the **USD** series.
    pub max_drawdown_usd: f64,
    /// Annualized volatility from **daily log returns**.
    pub vol_annual: f64,
    /// Annualized Sharpe (rf = 0) from daily log returns.
    pub sharpe: f64,
    /// Annualized Sortino (rf = 0) from daily log returns.
    pub sortino: f64,

    /// Initial USD equity.
    pub initial_net_usd: f64,
    /// Terminal USD equity.
    pub terminal_net_usd: f64,
    /// Terminal − Initial (USD).
    pub total_pnl_usd: f64,
    /// Total return (terminal/initial − 1).
    pub total_return: f64,
    /// APR (linearized, time-based).
    pub apr: f64,
    /// APY (compounded, time-based).
    pub apy: f64,

    /// #days with positive daily return.
    pub wins: u64,
    /// #days with negative daily return.
    pub losses: u64,
    /// `wins / (wins + losses)`.
    pub win_rate: f64,
}

/// Day-bucketed risk accumulator in **USD (f64)**.
///
/// Feed it tick-level net equity (e18) each call; it will maintain a rolling
/// USD value, track drawdown, and close out daily bars.
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct RiskAccumulatorUsd {
    // tick-level
    ticks: u64,
    /// Minimum observed health factor (bps).
    pub min_hf_bps: u64,
    /// Maximum observed health factor (bps).
    pub max_hf_bps: u64,

    // per-tick USD series for drawdown
    peak_usd: f64,
    /// Last computed drawdown in USD.
    pub last_drawdown_usd: f64,
    /// Maximum drawdown in USD.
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
    /// Ingest a tick at `ts` with current net value (e18) and HF (bps).
    ///
    /// Returns the **current USD drawdown** after the update.
    #[inline]
    #[must_use]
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

    /// Finalize and produce a daily (USD) [`RiskSummaryUsd`].
    ///
    /// Uses **daily log returns** for volatility and Sharpe/Sortino, and a
    /// timestamp-based horizon for APR/APY when available.
    #[inline]
    #[must_use]
    pub fn finalize(mut self) -> RiskSummaryUsd {
        // finalize last open day
        if let Some(d) = self.cur_day {
            self.daily_close(d, self.day_close_usd);
            self.cur_day = None;
        }

        // build daily log returns r_i = ln(P_i / P_{i-1})
        let mut log_rets: Vec<f64> = Vec::new();
        for i in 1..self.daily_closes.len() {
            let p0 = self.daily_closes[i - 1].1;
            let p1 = self.daily_closes[i].1;
            if p0 > 0.0 && p1 > 0.0 {
                log_rets.push((p1 / p0).ln());
            }
        }
        let days = self.daily_closes.len() as u64;

        // stats (log returns)
        let (mean_log, std_log) = mean_std(&log_rets);
        let downside_log = std_downside(&log_rets); // downside std of negative log rets (vs 0)
        let vol_annual = std_log * DAYS_PER_YEAR.sqrt();
        let sharpe = if std_log > 0.0 {
            (mean_log / std_log) * DAYS_PER_YEAR.sqrt()
        } else {
            0.0
        };
        let sortino = if downside_log > 0.0 {
            (mean_log / downside_log) * DAYS_PER_YEAR.sqrt()
        } else {
            0.0
        };

        // PnL horizon (years from timestamps)
        let initial = self.initial_usd.unwrap_or(0.0);
        let terminal = self.terminal_usd;

        let total_ret = if initial > 0.0 {
            (terminal / initial) - 1.0
        } else {
            0.0
        };

        let years = match (self.first_ts, self.last_ts) {
            (Some(t0), Some(t1)) if t1 > t0 => {
                (t1 - t0) as f64 / (SECS_PER_DAY as f64 * DAYS_PER_YEAR)
            }
            _ => 0.0,
        };

        // Time-based APR/APY
        let (apr, apy) = if years > 0.0 && initial > 0.0 && terminal > 0.0 {
            let ln_total = (terminal / initial).ln(); // cumulative log return
            let apr = total_ret / years; // linearized
            let apy = (ln_total / years).exp() - 1.0; // compounding on log scale
            (apr, apy)
        } else {
            (0.0, 0.0)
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

#[inline]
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

#[inline]
fn std_downside(xs: &[f64]) -> f64 {
    let downs: Vec<f64> = xs.iter().copied().filter(|r| *r < 0.0).collect();
    if downs.len() < 2 {
        return 0.0;
    }
    let mean = downs.iter().copied().sum::<f64>() / downs.len() as f64;
    let var = downs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (downs.len() as f64 - 1.0);
    var.sqrt()
}

/// Compute Aave-style valuation metrics from protocol views.
///
/// Returns `(deposit_value_e18, debt_value_e18, ltv_bps, hf_bps)`.
///
/// ### Expected view shapes
/// - `aave_market["reserves"][symbol]` contains:
///   - `"price_e18"` (string or number)
///   - `"liq_threshold_bps"` (number)
/// - `aave_user["deposits"][symbol]` and `["debts"][symbol]` are amounts (string/number).
#[inline]
#[must_use]
pub fn compute_aave_values_from_views(
    aave_user: &serde_json::Value,
    aave_mkt: &serde_json::Value,
) -> (u128, u128, u64, u64) {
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
                let px = r.get("price_e18").map(parse_units).unwrap_or(0);
                dep_val = dep_val.saturating_add(wad_mul(units, px));
            }
        }
    }
    if let Some(debts) = aave_user.get("debts").and_then(|v| v.as_object()) {
        for (k, v) in debts {
            let units = parse_units(v);
            if let Some(r) = reserves.get(k) {
                let px = r.get("price_e18").map(parse_units).unwrap_or(0);
                debt_val = debt_val.saturating_add(wad_mul(units, px));
            }
        }
    }

    let ltv_bps = if dep_val == 0 {
        0
    } else {
        (debt_val.saturating_mul(10_000) / dep_val) as u64
    };

    // Use min liq_threshold_bps across reserves (conservative)
    let mut liq_threshold_bps: u128 = u128::MAX;
    for (_k, r) in reserves.iter() {
        if let Some(lt) = r.get("liq_threshold_bps").and_then(|x| x.as_u64()) {
            liq_threshold_bps = liq_threshold_bps.min(lt as u128);
        }
    }
    if liq_threshold_bps == u128::MAX {
        liq_threshold_bps = 0;
    }

    let hf_bps: u64 = if debt_val == 0 {
        u64::MAX
    } else {
        // HF (bps) ≈ (CollateralValue * liq_threshold_bps) / DebtValue
        (dep_val.saturating_mul(liq_threshold_bps) / debt_val) as u64
    };

    (dep_val, debt_val, ltv_bps, hf_bps)
}

/// Compute Uniswap V3-style valuation metrics from views.
///
/// Returns `(total_liquidity_value_e18, fees_earned_e18, utilization_bps, position_health_bps)`.
///
/// ### Expected view shapes
/// - `uniswap_market`:
///   - `"sqrt_price_x96"` (string),
///   - optionally `"token0_price_e18"`, `"token1_price_e18"` overrides.
/// - `uniswap_user["positions"]` is an array of:
///   - `tick_lower` / `tick_upper` (i32),
///   - `liquidity` (string),
///   - `fees_owed_0` / `fees_owed_1` (string).
#[inline]
#[must_use]
pub fn compute_uniswap_values_from_views(
    uniswap_user: &serde_json::Value,
    uniswap_market: &serde_json::Value,
) -> (u128, u128, u64, u64) {
    let mut liquidity_val: u128 = 0;
    let mut fees_earned: u128 = 0;

    let parse_units = |s: &serde_json::Value| -> u128 {
        match s {
            serde_json::Value::String(t) => t.parse::<u128>().unwrap_or(0),
            serde_json::Value::Number(n) => n.as_u64().unwrap_or(0) as u128,
            _ => 0,
        }
    };

    // ---- Prices (all e18) ---------------------------------------------------
    // Prefer deriving from sqrt_price_x96 for consistency.
    let sqrt_price_x96: u128 = uniswap_market
        .get("sqrt_price_x96")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u128>().ok())
        .unwrap_or(Q96); // default price=1

    // price (token1 per token0) in e18
    let price_1_per_0_e18: u128 = {
        let sp = sqrt_price_x96 as f64 / Q96 as f64;
        (sp * sp * 1e18) as u128
    };

    // If explicit prices are supplied, you may override here (optional):
    let token0_price_e18 = uniswap_market
        .get("token0_price_e18")
        .map(parse_units)
        .unwrap_or(price_1_per_0_e18); // default from sqrtP
    let token1_price_e18 = uniswap_market
        .get("token1_price_e18")
        .map(parse_units)
        .unwrap_or(1_000_000_000_000_000_000); // 1 USD

    // ---- Decompose each position’s liquidity into amounts -------------------
    let mut utilization_bps: u64 = 0;
    let mut health_bps: u64 = 0;

    if let Some(positions) = uniswap_user.get("positions").and_then(|v| v.as_array()) {
        for pos in positions {
            let tick_lower = pos.get("tick_lower").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let tick_upper = pos.get("tick_upper").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let liq = pos
                .get("liquidity")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u128>().ok())
                .unwrap_or(0);

            let sqrt_a = tick_math::get_sqrt_ratio_at_tick(tick_lower).unwrap_or(Q96);
            let sqrt_b = tick_math::get_sqrt_ratio_at_tick(tick_upper).unwrap_or(Q96);
            let sx = sqrt_price_x96;

            let (amt0, amt1) = if sx <= sqrt_a {
                (
                    liquidity_math::get_amount0_for_liquidity(sqrt_a, sqrt_b, liq),
                    0u128,
                )
            } else if sx < sqrt_b {
                (
                    liquidity_math::get_amount0_for_liquidity(sx, sqrt_b, liq),
                    liquidity_math::get_amount1_for_liquidity(sqrt_a, sx, liq),
                )
            } else {
                (
                    0u128,
                    liquidity_math::get_amount1_for_liquidity(sqrt_a, sqrt_b, liq),
                )
            };

            // Value in USD e18
            let v0 = wad_mul(amt0, token0_price_e18); // e18
            let v1 = wad_mul(amt1, token1_price_e18); // e18
            liquidity_val = liquidity_val.saturating_add(v0).saturating_add(v1);

            // Fees (use fees_owed_* names from your Position)
            let f0 = pos
                .get("fees_owed_0")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u128>().ok())
                .unwrap_or(0);
            let f1 = pos
                .get("fees_owed_1")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u128>().ok())
                .unwrap_or(0);
            let fv0 = wad_mul(f0, token0_price_e18);
            let fv1 = wad_mul(f1, token1_price_e18);
            fees_earned = fees_earned.saturating_add(fv0).saturating_add(fv1);

            // Utilization (tick-math based, then map to health)
            let sp_l =
                tick_math::get_sqrt_ratio_at_tick(tick_lower).unwrap_or(Q96) as f64 / Q96 as f64;
            let sp_u =
                tick_math::get_sqrt_ratio_at_tick(tick_upper).unwrap_or(Q96) as f64 / Q96 as f64;
            let price_lower = sp_l * sp_l;
            let price_upper = sp_u * sp_u;
            let sp_x = sx as f64 / Q96 as f64;
            let current_price = sp_x * sp_x;

            let util = if current_price < price_lower || current_price > price_upper {
                0.0
            } else {
                let center = 0.5 * (price_lower + price_upper);
                let half = 0.5 * (price_upper - price_lower);
                let dist = ((current_price - center) / half).abs().min(1.0);
                (1.0 - dist).max(0.0)
            };
            let util_bps = (util * 10_000.0).round() as u64;
            utilization_bps = utilization_bps.max(util_bps); // aggregate (pick your policy)

            let hbps = ((util.sqrt()) * 10_000.0).round() as u64;
            health_bps = health_bps.max(hbps);
        }
    }

    if health_bps == 0 {
        health_bps = 1_000;
    } // floor when out of range
    if utilization_bps > 10_000 {
        utilization_bps = 10_000;
    }

    (liquidity_val, fees_earned, utilization_bps, health_bps)
}
