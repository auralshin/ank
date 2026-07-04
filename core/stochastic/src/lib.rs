#![warn(missing_docs)]
//! Stochastic price paths and Monte Carlo for stress testing.
//!
//! Deterministic simulation answers "what happens at this price". Protocol risk
//! is usually a distributional question instead — how often does a position
//! become unliquidatable, how bad is the deficit in the worst 1% — and that
//! needs paths and a distribution over outcomes.
//!
//! ```
//! use ank_stochastic::{dt_from_secs, Gbm, MonteCarlo};
//!
//! # fn main() -> anyhow::Result<()> {
//! // 80% annualised vol, no drift, hourly steps for 30 days.
//! let model = Gbm::new(0.0, 0.80)?;
//! let dt = dt_from_secs(3_600);
//!
//! let outcomes = MonteCarlo::new(10_000, 24 * 30, dt)
//!     .seed(42)
//!     .run(&model, 3_000.0, |path| *path.last().expect("non-empty"))?;
//!
//! // Where does the price end up, and how bad is the tail?
//! let p5 = outcomes.percentile(5.0)?;
//! let es = outcomes.expected_shortfall(0.95)?;
//! assert!(es <= p5);
//! # Ok(())
//! # }
//! ```
//!
//! # Conventions
//!
//! - Model parameters are **annualised**; steps take an explicit `dt` in years.
//!   A per-step sigma with no time basis silently changes the process whenever
//!   the tick size changes.
//! - Risk statistics assume **larger is better**, so losses are negative and
//!   nothing is sign-flipped for you.
//! - Everything is seeded and reproducible. A stress result nobody can re-run
//!   is not evidence.

pub mod calibrate;
pub mod model;
pub mod rng;
pub mod stats;

pub use calibrate::{fit_gbm, fit_jump_diffusion, log_returns, FitOptions, JumpFit, Moments};
pub use model::{
    dt_from_secs, Cholesky, CorrelatedGbm, Gbm, JumpDiffusion, PriceModel, SECONDS_PER_YEAR,
};
pub use rng::Rng;
pub use stats::Distribution;

use anyhow::Result;

/// Runs many independent paths and collects one measurement from each.
///
/// The measurement is a closure, so the same machinery answers "where does the
/// price end up" and "what was the worst drawdown along the way" without the
/// runner knowing anything about either.
#[derive(Clone, Copy, Debug)]
pub struct MonteCarlo {
    paths: usize,
    steps: usize,
    dt: f64,
    seed: u64,
}

impl MonteCarlo {
    /// A run of `paths` simulations, each `steps` long with step size `dt` years.
    #[must_use]
    pub fn new(paths: usize, steps: usize, dt: f64) -> Self {
        Self {
            paths,
            steps,
            dt,
            seed: 0,
        }
    }

    /// Set the seed. Two runs with the same seed produce identical results.
    #[must_use]
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// Number of paths.
    #[must_use]
    pub fn paths(&self) -> usize {
        self.paths
    }

    /// Steps per path.
    #[must_use]
    pub fn steps(&self) -> usize {
        self.steps
    }

    /// Simulate, measuring each path with `measure`.
    ///
    /// # Errors
    ///
    /// Fails if the run is empty, or if a measurement is not finite — that
    /// would poison every quantile downstream.
    pub fn run<M: PriceModel>(
        &self,
        model: &M,
        spot0: f64,
        mut measure: impl FnMut(&[f64]) -> f64,
    ) -> Result<Distribution> {
        let mut out = Vec::with_capacity(self.paths);
        for i in 0..self.paths {
            // Each path gets its own stream, so a path's result depends on its
            // index and the seed but never on how many paths precede it.
            let mut rng = Rng::new(self.seed.wrapping_add(i as u64));
            let path = model.path(spot0, self.steps, self.dt, &mut rng);
            out.push(measure(&path));
        }
        Distribution::new(out)
    }

    /// Simulate correlated assets, measuring each set of paths together.
    ///
    /// `measure` receives one slice per asset, indexed as `[asset][step]`.
    ///
    /// # Errors
    ///
    /// Propagates dimension mismatches, and rejects non-finite measurements.
    pub fn run_correlated(
        &self,
        model: &CorrelatedGbm,
        spots0: &[f64],
        mut measure: impl FnMut(&[Vec<f64>]) -> f64,
    ) -> Result<Distribution> {
        let mut out = Vec::with_capacity(self.paths);
        for i in 0..self.paths {
            let mut rng = Rng::new(self.seed.wrapping_add(i as u64));
            let paths = model.paths(spots0, self.steps, self.dt, &mut rng)?;
            out.push(measure(&paths));
        }
        Distribution::new(out)
    }
}

/// Largest peak-to-trough fall along a path, as a fraction in `[0, 1]`.
///
/// A convenience measurement, since "how far down did it go" is usually a
/// better risk question than "where did it close".
#[must_use]
pub fn max_drawdown(path: &[f64]) -> f64 {
    let mut peak = f64::MIN;
    let mut worst = 0.0f64;
    for &v in path {
        if v > peak {
            peak = v;
        }
        if peak > 0.0 {
            worst = worst.max((peak - v) / peak);
        }
    }
    worst
}
