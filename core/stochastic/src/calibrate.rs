//! Estimating process parameters from observed prices.
//!
//! A stress number is only as good as the parameters behind it. Asserting
//! "70% vol" makes every downstream result an assumption; estimating it from a
//! price history makes them measurements, with a stated fit quality.
//!
//! # Method
//!
//! Merton jump diffusion is fitted by iterative threshold separation, the
//! standard first-cut estimator:
//!
//! 1. attribute all variation to diffusion, giving a starting `sigma`;
//! 2. mark returns beyond `k·sigma·sqrt(dt)` as jump-contaminated;
//! 3. re-estimate `sigma` from the remainder, correcting for the downward bias
//!    that truncation introduces;
//! 4. estimate jump intensity from how often the threshold is crossed, and the
//!    jump size distribution from those returns, net of the diffusion still
//!    present in them;
//! 5. repeat until the classification stops changing.
//!
//! It is deliberately not maximum likelihood. The Merton likelihood is an
//! infinite sum over jump counts and is non-convex; this estimator is
//! transparent, converges quickly, and degrades to plain GBM when no jumps are
//! present. Every fit reports its diagnostics so the reader can judge it rather
//! than trust it.
//!
//! # Caveat
//!
//! Estimates are backward-looking. A history containing no crash produces a
//! model that cannot produce one. Fit over a window that includes the regime
//! you care about, and check [`JumpFit::implied`] against
//! [`JumpFit::sample`] before relying on the result.

use crate::model::{Gbm, JumpDiffusion};
use anyhow::{bail, Result};

/// Log returns from a price series.
///
/// # Errors
///
/// Needs at least two prices, all strictly positive.
pub fn log_returns(prices: &[f64]) -> Result<Vec<f64>> {
    if prices.len() < 2 {
        bail!("need at least two prices, got {}", prices.len());
    }
    if let Some(bad) = prices.iter().find(|p| !p.is_finite() || **p <= 0.0) {
        bail!("prices must be finite and positive, found {bad}");
    }
    Ok(prices.windows(2).map(|w| (w[1] / w[0]).ln()).collect())
}

/// Moments of an observed return series.
#[derive(Clone, Copy, Debug)]
pub struct Moments {
    /// Number of returns.
    pub n: usize,
    /// Mean per-step log return.
    pub mean: f64,
    /// Standard deviation of per-step log returns.
    pub sd: f64,
    /// Sample skewness.
    pub skew: f64,
    /// Excess kurtosis; zero for a normal.
    pub excess_kurtosis: f64,
    /// Annualised volatility, `sd / sqrt(dt)`.
    pub annual_vol: f64,
}

impl Moments {
    /// Compute moments of `returns` observed at step `dt` years.
    ///
    /// # Errors
    ///
    /// Needs at least two returns and a positive `dt`.
    pub fn of(returns: &[f64], dt: f64) -> Result<Self> {
        if returns.len() < 2 {
            bail!("need at least two returns, got {}", returns.len());
        }
        if !dt.is_finite() || dt <= 0.0 {
            bail!("dt must be positive and finite, got {dt}");
        }
        let n = returns.len();
        let mean = returns.iter().sum::<f64>() / n as f64;
        let m2 = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / n as f64;
        let m3 = returns.iter().map(|r| (r - mean).powi(3)).sum::<f64>() / n as f64;
        let m4 = returns.iter().map(|r| (r - mean).powi(4)).sum::<f64>() / n as f64;
        // Bessel-corrected sd, but raw central moments for shape.
        let var = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
        let sd = var.sqrt();
        let (skew, kurt) = if m2 > 0.0 {
            (m3 / m2.powf(1.5), m4 / (m2 * m2) - 3.0)
        } else {
            (0.0, 0.0)
        };
        Ok(Self {
            n,
            mean,
            sd,
            skew,
            excess_kurtosis: kurt,
            annual_vol: sd / dt.sqrt(),
        })
    }
}

/// Standard normal probability density.
fn phi(x: f64) -> f64 {
    (-0.5 * x * x).exp() / (std::f64::consts::TAU).sqrt()
}

/// Standard normal CDF, via Abramowitz & Stegun 7.1.26 (|error| < 1.5e-7).
fn big_phi(x: f64) -> f64 {
    0.5 * (1.0 + erf(x / std::f64::consts::SQRT_2))
}

fn erf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-x * x).exp();
    sign * y
}

/// Variance of a standard normal truncated to `[-k, k]`, as a fraction of 1.
///
/// Estimating sigma from returns that survived a `k·sigma` cut understates it,
/// because the cut removes the tails. Dividing by the square root of this
/// factor restores the untruncated scale.
fn truncated_variance_factor(k: f64) -> f64 {
    let denom = 2.0 * big_phi(k) - 1.0;
    if denom <= 0.0 {
        return 1.0;
    }
    (1.0 - 2.0 * k * phi(k) / denom).max(1e-9)
}

/// Settings for [`fit_jump_diffusion`].
#[derive(Clone, Copy, Debug)]
pub struct FitOptions {
    /// Returns beyond this many standard deviations count as jumps.
    ///
    /// Lower finds more jumps but misclassifies ordinary moves; 4 is a
    /// conservative default that keeps the diffusion estimate clean.
    pub threshold_sigmas: f64,
    /// Cap on refinement passes.
    pub max_iterations: usize,
}

impl Default for FitOptions {
    fn default() -> Self {
        Self {
            threshold_sigmas: 4.0,
            max_iterations: 20,
        }
    }
}

/// Moments the fitted model implies, for comparison against the sample.
#[derive(Clone, Copy, Debug)]
pub struct Implied {
    /// Per-step standard deviation the parameters imply.
    pub sd: f64,
    /// Annualised volatility including the jump contribution.
    pub annual_vol: f64,
    /// Excess kurtosis the parameters imply.
    ///
    /// From the cumulants: diffusion contributes nothing to the fourth
    /// cumulant, so `kappa4 = lambda·dt·E[Y^4]` and the excess kurtosis is
    /// `kappa4 / kappa2^2`.
    pub excess_kurtosis: f64,
}

/// A fitted jump-diffusion model plus everything needed to judge the fit.
#[derive(Clone, Copy, Debug)]
pub struct JumpFit {
    /// The fitted process.
    pub model: JumpDiffusion,
    /// Step size the fit was performed at, in years.
    pub dt: f64,
    /// How many returns were classified as jumps.
    pub jumps_detected: usize,
    /// Passes taken before the classification stabilised.
    pub iterations: usize,
    /// Threshold actually used, in per-step return units.
    pub threshold: f64,
    /// Moments of the observed returns.
    pub sample: Moments,
    /// Moments the fitted parameters imply.
    pub implied: Implied,
    /// Share of the sample's excess kurtosis the fitted parameters reproduce.
    ///
    /// Threshold separation only sees jumps larger than `k·sigma·sqrt(dt)`.
    /// Smaller ones are absorbed into diffusion, which inflates `sigma` and
    /// leaves the model with less tail mass than the data has. That shortfall
    /// is measurable here, and unlike the jump parameters themselves it is not
    /// conditioned on what was detected. `1.0` means the tail is fully
    /// accounted for; well below that means jumps are being missed.
    pub kurtosis_captured: f64,
}

impl JumpFit {
    /// Standard error of the annualised drift estimate, `sigma / sqrt(T)`.
    ///
    /// Drift is far harder to estimate than volatility: the error shrinks only
    /// with the *span* of the sample, not the number of observations, so
    /// sampling more finely does not help. Over a short window it routinely
    /// exceeds the estimate itself, and a spurious drift will dominate any
    /// long-horizon simulation. Compare against
    /// [`JumpDiffusion::gbm`]'s `mu` before trusting it; for stress work,
    /// setting drift to zero is usually more honest than using a number this
    /// noisy.
    #[must_use]
    pub fn mu_std_error(&self) -> f64 {
        let years = self.sample.n as f64 * self.dt;
        if years <= 0.0 {
            return f64::INFINITY;
        }
        self.model.gbm.sigma / years.sqrt()
    }

    /// Whether the drift estimate is distinguishable from zero at roughly two
    /// standard errors (~95%).
    ///
    /// False means the sample is too short to say anything about direction —
    /// which is the usual case for windows shorter than a few years.
    #[must_use]
    pub fn drift_is_identifiable(&self) -> bool {
        self.model.gbm.mu.abs() > 2.0 * self.mu_std_error()
    }

    /// Relative gap between implied and observed per-step standard deviation.
    ///
    /// A well-behaved fit sits near zero. A large value means the parameters do
    /// not reproduce the variation they were estimated from.
    #[must_use]
    pub fn sd_error(&self) -> f64 {
        if self.sample.sd == 0.0 {
            return 0.0;
        }
        (self.implied.sd - self.sample.sd).abs() / self.sample.sd
    }

    /// Whether the fit reproduces the sample's second and fourth moments.
    ///
    /// Kurtosis is estimated from the tail and is noisy, so the tolerance on it
    /// is deliberately loose; treat a failure as a prompt to look at the data,
    /// not as an error.
    #[must_use]
    pub fn is_plausible(&self) -> bool {
        let kurt_ok = if self.sample.excess_kurtosis.abs() < 0.5 {
            self.implied.excess_kurtosis.abs() < 1.0
        } else {
            let rel = (self.implied.excess_kurtosis - self.sample.excess_kurtosis).abs()
                / self.sample.excess_kurtosis.abs();
            rel < 1.0
        };
        self.sd_error() < 0.10 && kurt_ok
    }
}

/// Fit plain GBM: all variation is diffusion.
///
/// The honest baseline. Compare against [`fit_jump_diffusion`] to see how much
/// of the observed shape the jump component is actually explaining.
///
/// # Errors
///
/// Propagates from [`Moments::of`], and rejects a non-finite estimate.
pub fn fit_gbm(returns: &[f64], dt: f64) -> Result<(Gbm, Moments)> {
    let m = Moments::of(returns, dt)?;
    let sigma = m.annual_vol;
    // E[r] = (mu - sigma^2/2)·dt, so mu follows from the sample mean.
    let mu = m.mean / dt + 0.5 * sigma * sigma;
    Ok((Gbm::new(mu, sigma)?, m))
}

/// Fit a Merton jump diffusion by iterative threshold separation.
///
/// # Errors
///
/// Needs at least 30 returns — below that the tail estimate is meaningless —
/// a positive `dt`, and a threshold above zero.
pub fn fit_jump_diffusion(returns: &[f64], dt: f64, opts: FitOptions) -> Result<JumpFit> {
    if returns.len() < 30 {
        bail!(
            "need at least 30 returns to separate jumps from diffusion, got {}",
            returns.len()
        );
    }
    if !opts.threshold_sigmas.is_finite() || opts.threshold_sigmas <= 0.0 {
        bail!(
            "threshold_sigmas must be positive, got {}",
            opts.threshold_sigmas
        );
    }
    let sample = Moments::of(returns, dt)?;
    let k = opts.threshold_sigmas;
    let correction = truncated_variance_factor(k).sqrt();

    let median = {
        let mut v = returns.to_vec();
        v.sort_by(|a, b| a.partial_cmp(b).expect("returns are finite"));
        v[v.len() / 2]
    };

    // Start by attributing everything to diffusion, then peel jumps off.
    let mut sigma = sample.annual_vol;
    let mut is_jump = vec![false; returns.len()];
    let mut jump_count = 0usize;
    let mut iterations = 0;
    let mut threshold = 0.0;

    for _ in 0..opts.max_iterations {
        iterations += 1;
        threshold = k * sigma * dt.sqrt();
        // A boolean mask, not a membership scan: the latter makes the pass
        // quadratic and a long history unusably slow.
        let next: Vec<bool> = returns
            .iter()
            .map(|r| (r - median).abs() > threshold)
            .collect();
        let next_count = next.iter().filter(|f| **f).count();

        // Leaving nothing behind would make the diffusion estimate undefined.
        if next_count >= returns.len().saturating_sub(2) {
            break;
        }
        let stable = next == is_jump;
        is_jump = next;
        jump_count = next_count;

        let cont: Vec<f64> = returns
            .iter()
            .zip(&is_jump)
            .filter(|(_, j)| !**j)
            .map(|(r, _)| *r)
            .collect();
        if cont.len() < 2 {
            break;
        }
        let cm = Moments::of(&cont, dt)?;
        // Undo the truncation bias, or sigma drifts down every pass.
        sigma = cm.annual_vol / correction;

        if stable {
            break;
        }
    }

    let n = returns.len() as f64;
    let intensity = jump_count as f64 / (n * dt);

    // Jump-flagged returns still contain a diffusion draw, so the jump size
    // distribution is what remains after removing that contribution.
    let jump_returns: Vec<f64> = returns
        .iter()
        .zip(&is_jump)
        .filter(|(_, j)| **j)
        .map(|(r, _)| *r)
        .collect();
    let (jump_mean, jump_vol) = if jump_returns.len() >= 2 {
        let js = &jump_returns;
        let jm = js.iter().sum::<f64>() / js.len() as f64;
        let jv = js.iter().map(|r| (r - jm).powi(2)).sum::<f64>() / (js.len() - 1) as f64;
        // Var(observed jump return) = jump_vol^2 + sigma^2·dt
        let net = (jv - sigma * sigma * dt).max(0.0);
        (jm - median, net.sqrt())
    } else if jump_returns.len() == 1 {
        // One observation gives a location but no spread.
        (jump_returns[0] - median, 0.0)
    } else {
        (0.0, 0.0)
    };

    // E[r] = (mu - sigma^2/2 - lambda·k_c)·dt + lambda·dt·jump_mean
    let kc = (jump_mean + 0.5 * jump_vol * jump_vol).exp() - 1.0;
    let mu = sample.mean / dt + 0.5 * sigma * sigma + intensity * kc - intensity * jump_mean;

    let gbm = Gbm::new(mu, sigma)?;
    let model = JumpDiffusion::new(gbm, intensity, jump_mean, jump_vol)?;

    // Cumulants of one step: diffusion adds to kappa2 only.
    let ey2 = jump_mean * jump_mean + jump_vol * jump_vol;
    let ey4 = jump_mean.powi(4)
        + 6.0 * jump_mean * jump_mean * jump_vol * jump_vol
        + 3.0 * jump_vol.powi(4);
    let kappa2 = sigma * sigma * dt + intensity * dt * ey2;
    let kappa4 = intensity * dt * ey4;
    let implied = Implied {
        sd: kappa2.max(0.0).sqrt(),
        annual_vol: (sigma * sigma + intensity * ey2).max(0.0).sqrt(),
        excess_kurtosis: if kappa2 > 0.0 {
            kappa4 / (kappa2 * kappa2)
        } else {
            0.0
        },
    };

    // Measured against the sample rather than against the fitted jumps: the
    // latter only describes what was detected, so it cannot reveal what was
    // missed.
    let kurtosis_captured = if sample.excess_kurtosis > 0.1 {
        (implied.excess_kurtosis / sample.excess_kurtosis).clamp(0.0, 2.0)
    } else {
        // No excess tail to account for; nothing is being missed.
        1.0
    };

    Ok(JumpFit {
        model,
        dt,
        kurtosis_captured,
        jumps_detected: jump_count,
        iterations,
        threshold,
        sample,
        implied,
    })
}
