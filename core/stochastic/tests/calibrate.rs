//! Calibration tests.
//!
//! The decisive check is round-trip recovery: simulate from known parameters,
//! fit, and see whether the estimator returns them. An estimator that cannot
//! recover parameters it generated itself will not recover anything from real
//! data either.

use ank_stochastic::*;

const DAILY: f64 = 1.0 / 365.0;

fn simulate(model: &dyn PriceModel, steps: usize, seed: u64) -> Vec<f64> {
    let mut rng = Rng::new(seed);
    model.path(100.0, steps, DAILY, &mut rng)
}

// -------------------------------------------------------------- log returns

#[test]
fn log_returns_need_two_positive_prices() {
    assert!(log_returns(&[100.0]).is_err());
    assert!(log_returns(&[100.0, 0.0]).is_err());
    assert!(log_returns(&[100.0, -5.0]).is_err());
    assert!(log_returns(&[100.0, f64::NAN]).is_err());
    let r = log_returns(&[100.0, 110.0]).unwrap();
    assert!((r[0] - (1.1f64).ln()).abs() < 1e-12);
}

// ---------------------------------------------------------------- plain gbm

#[test]
fn gbm_volatility_round_trips() {
    for sigma in [0.20, 0.55, 1.20] {
        let truth = Gbm::new(0.0, sigma).unwrap();
        let prices = simulate(&truth, 60_000, 3);
        let (fit, _) = fit_gbm(&log_returns(&prices).unwrap(), DAILY).unwrap();
        let err = (fit.sigma - sigma).abs() / sigma;
        assert!(err < 0.02, "sigma {sigma} recovered as {}", fit.sigma);
    }
}

#[test]
fn gbm_drift_round_trips() {
    let truth = Gbm::new(0.15, 0.30).unwrap();
    let prices = simulate(&truth, 200_000, 9);
    let (fit, _) = fit_gbm(&log_returns(&prices).unwrap(), DAILY).unwrap();
    assert!((fit.mu - 0.15).abs() < 0.03, "mu recovered as {}", fit.mu);
}

// ----------------------------------------------------- jump diffusion fit

#[test]
fn jump_parameters_round_trip() {
    // The headline claim: parameters in, same parameters out.
    // Jumps must clear the detection threshold to be recoverable; -15% at a
    // 40% vol daily series is comfortably separable.
    let truth = JumpDiffusion::new(Gbm::new(0.0, 0.40).unwrap(), 12.0, -0.15, 0.05).unwrap();
    let prices = simulate(&truth, 120_000, 11);
    let fit =
        fit_jump_diffusion(&log_returns(&prices).unwrap(), DAILY, FitOptions::default()).unwrap();

    let m = fit.model;
    assert!(
        (m.gbm.sigma - 0.40).abs() / 0.40 < 0.10,
        "sigma {} vs 0.40",
        m.gbm.sigma
    );
    assert!(
        (m.intensity - 12.0).abs() / 12.0 < 0.20,
        "intensity {} vs 12",
        m.intensity
    );
    assert!(
        m.jump_mean < 0.0,
        "jump mean should stay negative, got {}",
        m.jump_mean
    );
}

#[test]
fn diffusion_is_not_inflated_by_the_jumps() {
    // The reason to separate at all: naively pooling everything attributes
    // jump variance to diffusion and overstates sigma.
    let truth = JumpDiffusion::new(Gbm::new(0.0, 0.30).unwrap(), 15.0, -0.14, 0.04).unwrap();
    let prices = simulate(&truth, 120_000, 13);
    let rets = log_returns(&prices).unwrap();

    let naive = fit_gbm(&rets, DAILY).unwrap().0.sigma;
    let separated = fit_jump_diffusion(&rets, DAILY, FitOptions::default())
        .unwrap()
        .model
        .gbm
        .sigma;

    assert!(
        naive > separated,
        "pooling should overstate sigma: naive {naive}, separated {separated}"
    );
    assert!(
        (separated - 0.30).abs() / 0.30 < 0.12,
        "separated sigma {separated} vs truth 0.30"
    );
}

#[test]
fn a_pure_diffusion_series_yields_almost_no_jumps() {
    // Degrades to GBM when there is nothing to find, rather than inventing
    // jumps out of ordinary tail draws.
    let truth = Gbm::new(0.0, 0.50).unwrap();
    let prices = simulate(&truth, 60_000, 17);
    let fit =
        fit_jump_diffusion(&log_returns(&prices).unwrap(), DAILY, FitOptions::default()).unwrap();

    let share = fit.jumps_detected as f64 / fit.sample.n as f64;
    assert!(share < 0.005, "flagged {:.3}% as jumps", share * 100.0);
    assert!(
        (fit.model.gbm.sigma - 0.50).abs() / 0.50 < 0.05,
        "sigma {} vs 0.50",
        fit.model.gbm.sigma
    );
}

#[test]
fn the_truncation_correction_prevents_a_downward_bias() {
    // Without the correction, estimating sigma from returns that survived a
    // k-sigma cut understates it systematically. A tight threshold makes the
    // bias large, so this is where it shows.
    let truth = Gbm::new(0.0, 0.60).unwrap();
    let prices = simulate(&truth, 80_000, 19);
    let rets = log_returns(&prices).unwrap();

    let tight = FitOptions {
        threshold_sigmas: 2.5,
        ..Default::default()
    };
    let fit = fit_jump_diffusion(&rets, DAILY, tight).unwrap();
    assert!(
        (fit.model.gbm.sigma - 0.60).abs() / 0.60 < 0.08,
        "sigma {} vs 0.60 at a 2.5-sigma threshold",
        fit.model.gbm.sigma
    );
}

// ------------------------------------------------------------- diagnostics

#[test]
fn the_fit_reproduces_the_moments_it_was_estimated_from() {
    let truth = JumpDiffusion::new(Gbm::new(0.0, 0.35).unwrap(), 25.0, -0.06, 0.07).unwrap();
    let prices = simulate(&truth, 120_000, 23);
    let fit =
        fit_jump_diffusion(&log_returns(&prices).unwrap(), DAILY, FitOptions::default()).unwrap();

    assert!(fit.sd_error() < 0.10, "sd error {}", fit.sd_error());
    assert!(
        fit.implied.excess_kurtosis > 0.0,
        "a jump fit should imply fat tails, got {}",
        fit.implied.excess_kurtosis
    );
    assert!(fit.is_plausible(), "fit reported implausible: {fit:?}");
}

#[test]
fn a_fitted_model_regenerates_the_original_shape() {
    // End to end: fit, simulate from the fit, and check the simulated series
    // has the volatility and fat tails of the original.
    let truth = JumpDiffusion::new(Gbm::new(0.0, 0.45).unwrap(), 20.0, -0.07, 0.08).unwrap();
    let original = simulate(&truth, 100_000, 29);
    let fit = fit_jump_diffusion(
        &log_returns(&original).unwrap(),
        DAILY,
        FitOptions::default(),
    )
    .unwrap();

    let regenerated = simulate(&fit.model, 100_000, 31);
    let a = Moments::of(&log_returns(&original).unwrap(), DAILY).unwrap();
    let b = Moments::of(&log_returns(&regenerated).unwrap(), DAILY).unwrap();

    assert!(
        (a.annual_vol - b.annual_vol).abs() / a.annual_vol < 0.10,
        "vol {} vs regenerated {}",
        a.annual_vol,
        b.annual_vol
    );
    assert!(
        b.excess_kurtosis > 0.5,
        "regenerated series lost its fat tails: {}",
        b.excess_kurtosis
    );
}

#[test]
fn moments_match_a_known_series() {
    let rets = vec![0.01, -0.01, 0.02, -0.02, 0.0];
    let m = Moments::of(&rets, DAILY).unwrap();
    assert_eq!(m.n, 5);
    assert!(m.mean.abs() < 1e-12);
    assert!((m.annual_vol - m.sd / DAILY.sqrt()).abs() < 1e-12);
    assert!(m.skew.abs() < 1e-9, "symmetric input, skew {}", m.skew);
}

// -------------------------------------------------------------- guardrails

#[test]
fn too_few_returns_is_refused() {
    let rets = vec![0.01; 10];
    let err = fit_jump_diffusion(&rets, DAILY, FitOptions::default())
        .unwrap_err()
        .to_string();
    assert!(err.contains("at least 30"), "got: {err}");
}

#[test]
fn a_nonsense_threshold_is_refused() {
    let rets = vec![0.01; 100];
    let opts = FitOptions {
        threshold_sigmas: 0.0,
        ..Default::default()
    };
    assert!(fit_jump_diffusion(&rets, DAILY, opts).is_err());
}

#[test]
fn a_bad_dt_is_refused() {
    let rets = vec![0.01, -0.01, 0.02];
    assert!(Moments::of(&rets, 0.0).is_err());
    assert!(Moments::of(&rets, -1.0).is_err());
}

#[test]
fn a_flat_series_fits_without_dividing_by_zero() {
    let rets = vec![0.0; 100];
    let fit = fit_jump_diffusion(&rets, DAILY, FitOptions::default()).unwrap();
    assert_eq!(fit.model.gbm.sigma, 0.0);
    assert_eq!(fit.jumps_detected, 0);
    assert!(fit.implied.excess_kurtosis.is_finite());
}

#[test]
fn moderately_small_jumps_inflate_sigma_yet_still_carry_the_tail() {
    // A nuance worth knowing: jumps near the threshold are only partly
    // detected, so sigma absorbs the missed ones — but because kurtosis is a
    // fourth moment, the few largest jumps carry most of the tail. The split is
    // wrong while the tail is roughly right.
    let truth = JumpDiffusion::new(Gbm::new(0.0, 0.40).unwrap(), 30.0, -0.04, 0.03).unwrap();
    let prices = simulate(&truth, 80_000, 37);
    let fit =
        fit_jump_diffusion(&log_returns(&prices).unwrap(), DAILY, FitOptions::default()).unwrap();

    assert!(
        fit.model.gbm.sigma > 0.40,
        "sigma {} should be inflated by absorbed jumps",
        fit.model.gbm.sigma
    );
    assert!(
        fit.kurtosis_captured > 0.5,
        "the largest jumps should still carry the tail, captured {}",
        fit.kurtosis_captured
    );
    assert!(fit.sd_error() < 0.10, "total variance still matches");
}

#[test]
fn the_kurtosis_diagnostic_tracks_how_visible_the_jumps_are() {
    // The robust property is the ordering, not any particular cutoff: the
    // harder jumps are to see, the less of the sample's tail the fit accounts
    // for. That is what makes the number worth reporting.
    let captured = |intensity: f64, m: f64, v: f64, seed: u64| {
        let truth = JumpDiffusion::new(Gbm::new(0.0, 0.40).unwrap(), intensity, m, v).unwrap();
        let prices = simulate(&truth, 80_000, seed);
        fit_jump_diffusion(&log_returns(&prices).unwrap(), DAILY, FitOptions::default())
            .unwrap()
            .kurtosis_captured
    };

    let clear = captured(12.0, -0.15, 0.05, 43); // well above the threshold
    let marginal = captured(30.0, -0.04, 0.03, 43); // straddling it
    let invisible = captured(200.0, -0.02, 0.02, 43); // well below it

    assert!(
        clear > marginal && marginal > invisible,
        "diagnostic should decrease with visibility: {clear} / {marginal} / {invisible}"
    );
}

#[test]
fn finer_sampling_makes_the_same_jumps_separable() {
    // The correct remedy is more frequent data, not a lower threshold: the
    // threshold scales with sqrt(dt), so shrinking dt shrinks it.
    let truth = JumpDiffusion::new(Gbm::new(0.0, 0.40).unwrap(), 30.0, -0.04, 0.03).unwrap();
    let hourly_dt = dt_from_secs(3_600);

    let mut rng = Rng::new(41);
    let prices = truth.path(100.0, 80_000, hourly_dt, &mut rng);
    let fit = fit_jump_diffusion(
        &log_returns(&prices).unwrap(),
        hourly_dt,
        FitOptions::default(),
    )
    .unwrap();

    // Finer sampling shrinks the threshold, so more of the tail is accounted
    // for than the same process sampled daily.
    let mut daily_rng = Rng::new(41);
    let daily_prices = truth.path(100.0, 80_000, DAILY, &mut daily_rng);
    let daily = fit_jump_diffusion(
        &log_returns(&daily_prices).unwrap(),
        DAILY,
        FitOptions::default(),
    )
    .unwrap();

    assert!(
        fit.kurtosis_captured > daily.kurtosis_captured,
        "hourly {} should beat daily {}",
        fit.kurtosis_captured,
        daily.kurtosis_captured
    );
}
