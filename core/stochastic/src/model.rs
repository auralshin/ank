//! Price processes.
//!
//! Every model is parameterised in **annualised** terms and steps by an
//! explicit `dt` in years. That is what makes "80% vol" mean the same thing at
//! hourly and daily resolution — a per-step sigma with no time basis silently
//! changes the process when you change the tick size.

use crate::rng::Rng;
use anyhow::{bail, Result};

/// Seconds in a 365-day year, for converting a tick length into `dt`.
pub const SECONDS_PER_YEAR: f64 = 365.0 * 24.0 * 3_600.0;

/// `dt` in years for a tick of `secs` seconds.
#[must_use]
pub fn dt_from_secs(secs: u64) -> f64 {
    secs as f64 / SECONDS_PER_YEAR
}

/// A process that can advance a price by one step.
pub trait PriceModel {
    /// Advance `spot` by `dt` years, drawing from `rng`.
    fn step(&self, spot: f64, dt: f64, rng: &mut Rng) -> f64;

    /// Generate a path of `steps` prices after the initial spot.
    ///
    /// The returned vector has `steps + 1` entries, starting at `spot0`.
    fn path(&self, spot0: f64, steps: usize, dt: f64, rng: &mut Rng) -> Vec<f64> {
        let mut out = Vec::with_capacity(steps + 1);
        out.push(spot0);
        let mut s = spot0;
        for _ in 0..steps {
            s = self.step(s, dt, rng);
            out.push(s);
        }
        out
    }
}

/// Geometric Brownian motion.
///
/// ```text
/// S(t+dt) = S(t) · exp((mu − sigma²/2)·dt + sigma·sqrt(dt)·Z)
/// ```
///
/// Exponential form, so the price is positive by construction — an arithmetic
/// walk (`S·(1 + sigma·Z)`) can cross zero and has to be clamped, which
/// truncates exactly the left tail a stress test cares about.
#[derive(Clone, Copy, Debug)]
pub struct Gbm {
    /// Annualised drift of the log price.
    pub mu: f64,
    /// Annualised volatility.
    pub sigma: f64,
}

impl Gbm {
    /// A process with annualised drift and volatility.
    ///
    /// # Errors
    ///
    /// Negative volatility is rejected; it is almost always a sign error.
    pub fn new(mu: f64, sigma: f64) -> Result<Self> {
        if sigma < 0.0 {
            bail!("volatility must be non-negative, got {sigma}");
        }
        if !mu.is_finite() || !sigma.is_finite() {
            bail!("mu and sigma must be finite");
        }
        Ok(Self { mu, sigma })
    }
}

impl PriceModel for Gbm {
    fn step(&self, spot: f64, dt: f64, rng: &mut Rng) -> f64 {
        let z = rng.normal();
        // The −sigma²/2 term is what makes E[S(t)] = S0·exp(mu·t); dropping it
        // biases the mean upward by exp(sigma²t/2).
        let drift = (self.mu - 0.5 * self.sigma * self.sigma) * dt;
        let diffusion = self.sigma * dt.sqrt() * z;
        spot * (drift + diffusion).exp()
    }
}

/// Merton jump diffusion: GBM plus a compound Poisson jump component.
///
/// ```text
/// S(t+dt) = S(t) · exp((mu − sigma²/2 − lambda·k)·dt + sigma·sqrt(dt)·Z) · prod(J_i)
/// ```
///
/// where `N ~ Poisson(lambda·dt)` jumps occur in the step, each
/// `ln(J) ~ Normal(jump_mean, jump_vol)`, and `k = E[J] − 1` compensates the
/// drift so the jumps do not also shift the mean.
///
/// This produces genuine excess kurtosis. Simply scaling the normal draw by a
/// constant does not — it widens the distribution while leaving it Gaussian.
#[derive(Clone, Copy, Debug)]
pub struct JumpDiffusion {
    /// Continuous part.
    pub gbm: Gbm,
    /// Expected jumps per year.
    pub intensity: f64,
    /// Mean of the log jump size.
    pub jump_mean: f64,
    /// Standard deviation of the log jump size.
    pub jump_vol: f64,
}

impl JumpDiffusion {
    /// A jump process.
    ///
    /// # Errors
    ///
    /// Rejects negative intensity or jump volatility.
    pub fn new(gbm: Gbm, intensity: f64, jump_mean: f64, jump_vol: f64) -> Result<Self> {
        if intensity < 0.0 {
            bail!("jump intensity must be non-negative, got {intensity}");
        }
        if jump_vol < 0.0 {
            bail!("jump volatility must be non-negative, got {jump_vol}");
        }
        Ok(Self {
            gbm,
            intensity,
            jump_mean,
            jump_vol,
        })
    }

    /// Drift compensator `k = E[J] − 1` for lognormal jumps.
    fn compensator(&self) -> f64 {
        (self.jump_mean + 0.5 * self.jump_vol * self.jump_vol).exp() - 1.0
    }
}

impl PriceModel for JumpDiffusion {
    fn step(&self, spot: f64, dt: f64, rng: &mut Rng) -> f64 {
        let sigma = self.gbm.sigma;
        let k = self.compensator();
        // Subtracting lambda·k keeps E[S] matching the pure-diffusion case, so
        // adding jumps changes the shape of the distribution and not its mean.
        let drift = (self.gbm.mu - 0.5 * sigma * sigma - self.intensity * k) * dt;
        let diffusion = sigma * dt.sqrt() * rng.normal();

        let n = rng.poisson(self.intensity * dt);
        let mut jump = 0.0;
        for _ in 0..n {
            jump += self.jump_mean + self.jump_vol * rng.normal();
        }

        spot * (drift + diffusion + jump).exp()
    }
}

/// Lower-triangular Cholesky factor of a correlation matrix.
///
/// Multiplying independent normals by this factor yields normals with the
/// requested correlation, which is how correlated multi-asset paths are drawn.
#[derive(Clone, Debug)]
pub struct Cholesky {
    lower: Vec<Vec<f64>>,
}

impl Cholesky {
    /// Factor a correlation matrix.
    ///
    /// # Errors
    ///
    /// Rejects a non-square or asymmetric matrix, off-diagonal entries outside
    /// `[-1, 1]`, a diagonal that is not 1, and matrices that are not positive
    /// definite — the last of which means the requested correlations cannot all
    /// hold simultaneously.
    pub fn new(corr: &[Vec<f64>]) -> Result<Self> {
        let n = corr.len();
        if n == 0 {
            bail!("correlation matrix is empty");
        }
        for (i, row) in corr.iter().enumerate() {
            if row.len() != n {
                bail!(
                    "correlation matrix is not square: row {i} has {} entries, expected {n}",
                    row.len()
                );
            }
            if (row[i] - 1.0).abs() > 1e-9 {
                bail!(
                    "correlation matrix diagonal must be 1, got {} at {i}",
                    row[i]
                );
            }
            for (j, &v) in row.iter().enumerate() {
                if !(-1.0..=1.0).contains(&v) {
                    bail!("correlation [{i}][{j}] = {v} is outside [-1, 1]");
                }
                if (v - corr[j][i]).abs() > 1e-9 {
                    bail!("correlation matrix is not symmetric at [{i}][{j}]");
                }
            }
        }

        let mut l = vec![vec![0.0; n]; n];
        for i in 0..n {
            for j in 0..=i {
                // Dot product of the two rows' already-computed prefixes.
                let dot: f64 = l[i][..j].iter().zip(&l[j][..j]).map(|(a, b)| a * b).sum();
                let sum = corr[i][j] - dot;
                if i == j {
                    if sum <= 0.0 {
                        bail!(
                            "correlation matrix is not positive definite (failed at asset {i}); \
                             the requested correlations cannot hold together"
                        );
                    }
                    l[i][j] = sum.sqrt();
                } else {
                    l[i][j] = sum / l[j][j];
                }
            }
        }
        Ok(Self { lower: l })
    }

    /// Number of assets.
    #[must_use]
    pub fn dim(&self) -> usize {
        self.lower.len()
    }

    /// Correlate a vector of independent standard normals in place.
    ///
    /// # Errors
    ///
    /// The input length must match [`Cholesky::dim`].
    pub fn correlate(&self, independent: &[f64]) -> Result<Vec<f64>> {
        if independent.len() != self.dim() {
            bail!("expected {} normals, got {}", self.dim(), independent.len());
        }
        Ok((0..self.dim())
            .map(|i| (0..=i).map(|j| self.lower[i][j] * independent[j]).sum())
            .collect())
    }
}

/// Several correlated GBM assets stepped together.
#[derive(Clone, Debug)]
pub struct CorrelatedGbm {
    /// Per-asset processes, in the same order as the correlation matrix.
    pub assets: Vec<Gbm>,
    chol: Cholesky,
}

impl CorrelatedGbm {
    /// Build from per-asset processes and a correlation matrix.
    ///
    /// # Errors
    ///
    /// The matrix dimension must match the number of assets, and it must
    /// factor (see [`Cholesky::new`]).
    pub fn new(assets: Vec<Gbm>, corr: &[Vec<f64>]) -> Result<Self> {
        let chol = Cholesky::new(corr)?;
        if chol.dim() != assets.len() {
            bail!(
                "{} assets but a {}x{} correlation matrix",
                assets.len(),
                chol.dim(),
                chol.dim()
            );
        }
        Ok(Self { assets, chol })
    }

    /// Advance every asset one step, sharing one correlated normal draw.
    pub fn step(&self, spots: &[f64], dt: f64, rng: &mut Rng) -> Result<Vec<f64>> {
        if spots.len() != self.assets.len() {
            bail!("expected {} spots, got {}", self.assets.len(), spots.len());
        }
        let independent: Vec<f64> = (0..self.assets.len()).map(|_| rng.normal()).collect();
        let z = self.chol.correlate(&independent)?;

        Ok(self
            .assets
            .iter()
            .zip(spots)
            .zip(&z)
            .map(|((m, &s), &zi)| {
                let drift = (m.mu - 0.5 * m.sigma * m.sigma) * dt;
                s * (drift + m.sigma * dt.sqrt() * zi).exp()
            })
            .collect())
    }

    /// Generate correlated paths, indexed `[asset][step]`.
    ///
    /// # Errors
    ///
    /// Propagates dimension mismatches from [`CorrelatedGbm::step`].
    pub fn paths(
        &self,
        spots0: &[f64],
        steps: usize,
        dt: f64,
        rng: &mut Rng,
    ) -> Result<Vec<Vec<f64>>> {
        let mut out: Vec<Vec<f64>> = spots0.iter().map(|s| vec![*s]).collect();
        let mut spots = spots0.to_vec();
        for _ in 0..steps {
            spots = self.step(&spots, dt, rng)?;
            for (series, s) in out.iter_mut().zip(&spots) {
                series.push(*s);
            }
        }
        Ok(out)
    }
}
