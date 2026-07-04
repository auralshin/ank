//! Summarising a set of simulated outcomes.
//!
//! A Monte Carlo run answers a distributional question, so the output is a
//! distribution rather than a single number. Reporting only the mean of a
//! stress simulation discards the part that matters.

use anyhow::{bail, Result};

/// A sorted sample of outcomes.
///
/// Values are whatever the caller measured per path — a terminal price, a
/// return, a deficit in USD. The risk statistics below assume **larger is
/// better**, so losses should be negative.
#[derive(Clone, Debug)]
pub struct Distribution {
    sorted: Vec<f64>,
}

impl Distribution {
    /// Build from unsorted samples, dropping nothing.
    ///
    /// # Errors
    ///
    /// Rejects an empty sample and any non-finite value — a `NaN` would make
    /// the ordering, and therefore every quantile, meaningless.
    pub fn new(samples: impl IntoIterator<Item = f64>) -> Result<Self> {
        let mut sorted: Vec<f64> = samples.into_iter().collect();
        if sorted.is_empty() {
            bail!("distribution needs at least one sample");
        }
        if let Some(bad) = sorted.iter().find(|v| !v.is_finite()) {
            bail!("sample contains a non-finite value ({bad})");
        }
        sorted.sort_by(|a, b| a.partial_cmp(b).expect("finiteness checked above"));
        Ok(Self { sorted })
    }

    /// Number of samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sorted.len()
    }

    /// Whether the sample is empty. Never true — construction rejects it.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sorted.is_empty()
    }

    /// Sorted samples, smallest first.
    #[must_use]
    pub fn samples(&self) -> &[f64] {
        &self.sorted
    }

    /// Arithmetic mean.
    #[must_use]
    pub fn mean(&self) -> f64 {
        self.sorted.iter().sum::<f64>() / self.len() as f64
    }

    /// Sample standard deviation, with Bessel's correction.
    #[must_use]
    pub fn stddev(&self) -> f64 {
        if self.len() < 2 {
            return 0.0;
        }
        let m = self.mean();
        let var =
            self.sorted.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (self.len() - 1) as f64;
        var.sqrt()
    }

    /// Smallest sample.
    #[must_use]
    pub fn min(&self) -> f64 {
        self.sorted[0]
    }

    /// Largest sample.
    #[must_use]
    pub fn max(&self) -> f64 {
        self.sorted[self.len() - 1]
    }

    /// Quantile at `p` in `[0, 1]`, linearly interpolated between order
    /// statistics.
    ///
    /// # Errors
    ///
    /// `p` must lie in `[0, 1]`.
    pub fn quantile(&self, p: f64) -> Result<f64> {
        if !(0.0..=1.0).contains(&p) {
            bail!("quantile p must be in [0, 1], got {p}");
        }
        if self.len() == 1 {
            return Ok(self.sorted[0]);
        }
        let pos = p * (self.len() - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = pos.ceil() as usize;
        if lo == hi {
            return Ok(self.sorted[lo]);
        }
        let w = pos - lo as f64;
        Ok(self.sorted[lo] * (1.0 - w) + self.sorted[hi] * w)
    }

    /// Percentile, a convenience wrapper over [`Distribution::quantile`].
    ///
    /// # Errors
    ///
    /// `p` must lie in `[0, 100]`.
    pub fn percentile(&self, p: f64) -> Result<f64> {
        self.quantile(p / 100.0)
    }

    /// Value at Risk at `confidence` (e.g. `0.95`).
    ///
    /// Returned in the sample's own units and sign: with larger-is-better
    /// samples, VaR(95%) is the 5th percentile, so a loss comes back negative.
    /// It is deliberately not sign-flipped — the caller decides how to present
    /// it, and a silent flip is a classic source of sign errors.
    ///
    /// # Errors
    ///
    /// `confidence` must lie in `(0, 1)`.
    pub fn value_at_risk(&self, confidence: f64) -> Result<f64> {
        if !(0.0..1.0).contains(&confidence) || confidence <= 0.0 {
            bail!("confidence must be in (0, 1), got {confidence}");
        }
        self.quantile(1.0 - confidence)
    }

    /// Expected shortfall: the mean of outcomes at or below the VaR threshold.
    ///
    /// Answers "when it goes wrong, how bad on average", which VaR alone does
    /// not — VaR is a threshold and says nothing about the tail beyond it.
    ///
    /// # Errors
    ///
    /// `confidence` must lie in `(0, 1)`.
    pub fn expected_shortfall(&self, confidence: f64) -> Result<f64> {
        let threshold = self.value_at_risk(confidence)?;
        let tail: Vec<f64> = self
            .sorted
            .iter()
            .copied()
            .filter(|v| *v <= threshold)
            .collect();
        if tail.is_empty() {
            // Can only happen when every sample sits above the interpolated
            // threshold; the worst observation is the honest answer.
            return Ok(self.min());
        }
        Ok(tail.iter().sum::<f64>() / tail.len() as f64)
    }

    /// Share of samples strictly below `threshold`.
    #[must_use]
    pub fn probability_below(&self, threshold: f64) -> f64 {
        let n = self.sorted.partition_point(|v| *v < threshold);
        n as f64 / self.len() as f64
    }

    /// Excess kurtosis, using the population estimator.
    ///
    /// Zero for a normal distribution. Positive means fatter tails, which is
    /// the property a jump process is added to obtain.
    #[must_use]
    pub fn excess_kurtosis(&self) -> f64 {
        let n = self.len() as f64;
        if n < 4.0 {
            return 0.0;
        }
        let m = self.mean();
        let m2 = self.sorted.iter().map(|v| (v - m).powi(2)).sum::<f64>() / n;
        let m4 = self.sorted.iter().map(|v| (v - m).powi(4)).sum::<f64>() / n;
        if m2 == 0.0 {
            return 0.0;
        }
        m4 / (m2 * m2) - 3.0
    }
}
