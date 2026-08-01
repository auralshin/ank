//! Deterministic random numbers.
//!
//! Hand-rolled rather than pulled from a crate so that a seed reproduces the
//! same path on every platform and every toolchain version. Reproducibility is
//! the whole point: a stress result nobody can re-run is not evidence.

/// PCG-XSH-RR 64/32, a small deterministic generator with good statistical
/// properties.
///
/// Not cryptographically secure, and not meant to be.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
    inc: u64,
    /// Box–Muller produces two normals per call; the spare is kept here.
    spare_normal: Option<f64>,
}

impl Rng {
    /// A generator seeded deterministically.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let mut r = Self {
            state: 0,
            // Any odd increment gives a full-period stream.
            inc: (seed << 1) | 1,
            spare_normal: None,
        };
        r.next_u32();
        r.state = r.state.wrapping_add(seed);
        r.next_u32();
        r
    }

    /// Next raw 32 bits.
    pub fn next_u32(&mut self) -> u32 {
        let old = self.state;
        self.state = old
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(self.inc);
        let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
        let rot = (old >> 59) as u32;
        xorshifted.rotate_right(rot)
    }

    /// Uniform in `[0, 1)`.
    ///
    /// Built from 53 bits so the result has full `f64` mantissa resolution.
    pub fn uniform(&mut self) -> f64 {
        let hi = u64::from(self.next_u32()) >> 5; // 27 bits
        let lo = u64::from(self.next_u32()) >> 6; // 26 bits
        ((hi << 26) | lo) as f64 / (1u64 << 53) as f64
    }

    /// Standard normal via Box–Muller.
    ///
    /// The transform yields two independent normals; the second is cached so no
    /// draw is wasted.
    pub fn normal(&mut self) -> f64 {
        if let Some(z) = self.spare_normal.take() {
            return z;
        }
        // u1 must be strictly positive or ln blows up.
        let mut u1 = self.uniform();
        while u1 <= f64::MIN_POSITIVE {
            u1 = self.uniform();
        }
        let u2 = self.uniform();
        let r = (-2.0 * u1.ln()).sqrt();
        let theta = std::f64::consts::TAU * u2;
        self.spare_normal = Some(r * theta.sin());
        r * theta.cos()
    }

    /// Poisson draw with mean `lambda`, by Knuth's method.
    ///
    /// Fine for the small `lambda·dt` a per-step jump intensity produces; it
    /// costs `O(lambda)` so it is not meant for large means.
    pub fn poisson(&mut self, lambda: f64) -> u32 {
        if lambda <= 0.0 {
            return 0;
        }
        let l = (-lambda).exp();
        let mut k = 0u32;
        let mut p = 1.0;
        loop {
            p *= self.uniform();
            if p <= l {
                return k;
            }
            k += 1;
            // Guard against pathological lambda rather than spinning forever.
            if k > 10_000 {
                return k;
            }
        }
    }
}
