//! Tests that check the processes against their closed forms, not just against
//! themselves. A simulator that is internally consistent but wrong is the
//! failure mode worth guarding against.

use ank_stochastic::*;

const DAILY: f64 = 1.0 / 365.0;

// --------------------------------------------------------------------- rng

#[test]
fn a_seed_reproduces_the_stream_exactly() {
    let a: Vec<f64> = (0..64).map(|_| Rng::new(7).uniform()).collect();
    let mut r1 = Rng::new(7);
    let mut r2 = Rng::new(7);
    for _ in 0..64 {
        assert_eq!(r1.uniform(), r2.uniform());
    }
    assert!(a.iter().all(|v| (0.0..1.0).contains(v)));
}

#[test]
fn different_seeds_give_different_streams() {
    let mut a = Rng::new(1);
    let mut b = Rng::new(2);
    let diff = (0..32).filter(|_| a.uniform() != b.uniform()).count();
    assert!(diff > 28, "streams should differ, only {diff}/32 did");
}

#[test]
fn uniforms_look_uniform() {
    let mut rng = Rng::new(99);
    let n = 200_000;
    let mut sum = 0.0;
    let mut buckets = [0usize; 10];
    for _ in 0..n {
        let u = rng.uniform();
        sum += u;
        buckets[(u * 10.0) as usize % 10] += 1;
    }
    assert!(
        (sum / n as f64 - 0.5).abs() < 0.01,
        "mean {}",
        sum / n as f64
    );
    for (i, b) in buckets.iter().enumerate() {
        let share = *b as f64 / n as f64;
        assert!((share - 0.1).abs() < 0.01, "bucket {i} share {share}");
    }
}

#[test]
fn normals_have_the_right_moments() {
    let mut rng = Rng::new(4);
    let n = 200_000;
    let xs: Vec<f64> = (0..n).map(|_| rng.normal()).collect();
    let d = Distribution::new(xs).unwrap();

    assert!(d.mean().abs() < 0.01, "mean {}", d.mean());
    assert!((d.stddev() - 1.0).abs() < 0.01, "stddev {}", d.stddev());
    // A normal has zero excess kurtosis; this is the baseline the jump model
    // must beat.
    assert!(
        d.excess_kurtosis().abs() < 0.1,
        "excess kurtosis {}",
        d.excess_kurtosis()
    );
}

#[test]
fn poisson_has_the_requested_mean() {
    let mut rng = Rng::new(11);
    let n = 100_000;
    let total: u64 = (0..n).map(|_| u64::from(rng.poisson(0.3))).sum();
    let mean = total as f64 / n as f64;
    assert!((mean - 0.3).abs() < 0.01, "mean {mean}");
    assert_eq!(rng.poisson(0.0), 0, "zero intensity means no events");
}

// --------------------------------------------------------------------- gbm

#[test]
fn gbm_matches_its_closed_form_mean() {
    // E[S(T)] = S0 * exp(mu * T). Dropping the -sigma^2/2 term in the
    // exponent would bias this upward by exp(sigma^2 T / 2) ~ 8% here.
    let model = Gbm::new(0.10, 0.40).unwrap();
    let out = MonteCarlo::new(40_000, 365, DAILY)
        .seed(1)
        .run(&model, 100.0, |p| *p.last().unwrap())
        .unwrap();

    let expected = 100.0 * (0.10f64).exp();
    let drift = (out.mean() - expected).abs() / expected;
    assert!(
        drift < 0.02,
        "mean {} vs closed form {expected}",
        out.mean()
    );
}

#[test]
fn gbm_log_returns_have_the_requested_volatility() {
    let sigma = 0.60;
    let model = Gbm::new(0.0, sigma).unwrap();
    let mut rng = Rng::new(5);
    let path = model.path(100.0, 200_000, DAILY, &mut rng);

    let rets: Vec<f64> = path.windows(2).map(|w| (w[1] / w[0]).ln()).collect();
    let d = Distribution::new(rets).unwrap();
    // Per-step sd should be sigma * sqrt(dt).
    let expected = sigma * DAILY.sqrt();
    assert!(
        (d.stddev() - expected).abs() / expected < 0.02,
        "per-step sd {} vs {expected}",
        d.stddev()
    );
}

#[test]
fn volatility_is_invariant_to_step_size() {
    // The point of dt scaling: the same annual vol at any resolution. A
    // per-step sigma with no time basis would fail this outright.
    let model = Gbm::new(0.0, 0.50).unwrap();
    let terminal = |steps: usize, dt: f64, seed: u64| {
        MonteCarlo::new(20_000, steps, dt)
            .seed(seed)
            .run(&model, 100.0, |p| (p.last().unwrap() / 100.0f64).ln())
            .unwrap()
            .stddev()
    };

    let daily = terminal(365, DAILY, 3);
    let hourly = terminal(365 * 24, dt_from_secs(3_600), 3);
    assert!(
        (daily - hourly).abs() / daily < 0.05,
        "daily {daily} vs hourly {hourly}"
    );
    // Both should be about sigma * sqrt(1 year).
    assert!((daily - 0.50).abs() < 0.02, "annual sd {daily}");
}

#[test]
fn gbm_never_goes_negative() {
    // Exponential form guarantees positivity; an arithmetic walk would need
    // clamping, which truncates the left tail a stress test depends on.
    let model = Gbm::new(-2.0, 3.0).unwrap();
    let mut rng = Rng::new(8);
    let path = model.path(100.0, 50_000, DAILY, &mut rng);
    assert!(path.iter().all(|v| *v > 0.0), "a price went non-positive");
}

#[test]
fn zero_volatility_is_deterministic_growth() {
    let model = Gbm::new(0.10, 0.0).unwrap();
    let mut rng = Rng::new(1);
    let path = model.path(100.0, 365, DAILY, &mut rng);
    let expected = 100.0 * (0.10f64).exp();
    assert!((path.last().unwrap() - expected).abs() < 0.5);
}

#[test]
fn a_negative_volatility_is_rejected() {
    assert!(Gbm::new(0.0, -0.1).is_err());
}

// ---------------------------------------------------------- jump diffusion

#[test]
fn jumps_produce_genuine_excess_kurtosis() {
    // The property that matters: fatter tails than a normal, not merely a
    // wider one. Scaling a normal draw by a constant does not achieve this.
    let base = Gbm::new(0.0, 0.40).unwrap();
    let jumpy = JumpDiffusion::new(base, 20.0, -0.03, 0.10).unwrap();

    let log_returns = |model: &dyn PriceModel, seed: u64| {
        let mut rng = Rng::new(seed);
        let path = model.path(100.0, 100_000, DAILY, &mut rng);
        Distribution::new(
            path.windows(2)
                .map(|w| (w[1] / w[0]).ln())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };

    let plain = log_returns(&base, 2);
    let jumped = log_returns(&jumpy, 2);

    assert!(
        plain.excess_kurtosis().abs() < 0.2,
        "plain GBM should be near-normal, got {}",
        plain.excess_kurtosis()
    );
    assert!(
        jumped.excess_kurtosis() > 1.0,
        "jump diffusion should have fat tails, got {}",
        jumped.excess_kurtosis()
    );
}

#[test]
fn the_jump_compensator_keeps_the_mean_put() {
    // Adding jumps should change the shape of the distribution, not its mean.
    let base = Gbm::new(0.05, 0.30).unwrap();
    let jumpy = JumpDiffusion::new(base, 10.0, -0.05, 0.15).unwrap();

    let mc = MonteCarlo::new(40_000, 365, DAILY).seed(6);
    let a = mc.run(&base, 100.0, |p| *p.last().unwrap()).unwrap();
    let b = mc.run(&jumpy, 100.0, |p| *p.last().unwrap()).unwrap();

    let rel = (a.mean() - b.mean()).abs() / a.mean();
    assert!(rel < 0.03, "means diverged: {} vs {}", a.mean(), b.mean());
}

#[test]
fn zero_intensity_reduces_to_plain_gbm() {
    let base = Gbm::new(0.05, 0.30).unwrap();
    let jumpy = JumpDiffusion::new(base, 0.0, -0.05, 0.15).unwrap();
    let mut r1 = Rng::new(3);
    let mut r2 = Rng::new(3);
    // Same draws, and with no jumps the paths must coincide exactly.
    let a = base.path(100.0, 100, DAILY, &mut r1);
    let b = jumpy.path(100.0, 100, DAILY, &mut r2);
    for (x, y) in a.iter().zip(&b) {
        assert!((x - y).abs() < 1e-9, "{x} vs {y}");
    }
}

#[test]
fn a_negative_intensity_is_rejected() {
    let base = Gbm::new(0.0, 0.3).unwrap();
    assert!(JumpDiffusion::new(base, -1.0, 0.0, 0.1).is_err());
    assert!(JumpDiffusion::new(base, 1.0, 0.0, -0.1).is_err());
}

// ------------------------------------------------------------- correlation

#[test]
fn correlated_paths_realise_the_requested_correlation() {
    let assets = vec![Gbm::new(0.0, 0.5).unwrap(), Gbm::new(0.0, 0.5).unwrap()];
    for target in [-0.7, 0.0, 0.5, 0.9] {
        let corr = vec![vec![1.0, target], vec![target, 1.0]];
        let m = CorrelatedGbm::new(assets.clone(), &corr).unwrap();
        let mut rng = Rng::new(12);
        let paths = m.paths(&[100.0, 100.0], 100_000, DAILY, &mut rng).unwrap();

        let r: Vec<Vec<f64>> = paths
            .iter()
            .map(|p| p.windows(2).map(|w| (w[1] / w[0]).ln()).collect())
            .collect();
        let observed = pearson(&r[0], &r[1]);
        assert!(
            (observed - target).abs() < 0.02,
            "target {target}, observed {observed}"
        );
    }
}

#[test]
fn an_impossible_correlation_matrix_is_rejected() {
    // A and B strongly positive, A and C strongly positive, but B and C
    // strongly negative cannot all hold at once.
    let corr = vec![
        vec![1.0, 0.9, 0.9],
        vec![0.9, 1.0, -0.9],
        vec![0.9, -0.9, 1.0],
    ];
    let err = Cholesky::new(&corr).unwrap_err().to_string();
    assert!(err.contains("positive definite"), "got: {err}");
}

#[test]
fn a_malformed_correlation_matrix_names_the_problem() {
    assert!(Cholesky::new(&[vec![1.0, 0.5]])
        .unwrap_err()
        .to_string()
        .contains("square"));
    assert!(Cholesky::new(&[vec![0.9, 0.0], vec![0.0, 1.0]])
        .unwrap_err()
        .to_string()
        .contains("diagonal"));
    assert!(Cholesky::new(&[vec![1.0, 1.5], vec![1.5, 1.0]])
        .unwrap_err()
        .to_string()
        .contains("outside"));
    assert!(Cholesky::new(&[vec![1.0, 0.2], vec![0.4, 1.0]])
        .unwrap_err()
        .to_string()
        .contains("symmetric"));
}

#[test]
fn asset_count_must_match_the_matrix() {
    let assets = vec![Gbm::new(0.0, 0.5).unwrap()];
    let corr = vec![vec![1.0, 0.5], vec![0.5, 1.0]];
    assert!(CorrelatedGbm::new(assets, &corr).is_err());
}

fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len() as f64;
    let ma = a.iter().sum::<f64>() / n;
    let mb = b.iter().sum::<f64>() / n;
    let cov: f64 = a.iter().zip(b).map(|(x, y)| (x - ma) * (y - mb)).sum();
    let sa: f64 = a.iter().map(|x| (x - ma).powi(2)).sum::<f64>().sqrt();
    let sb: f64 = b.iter().map(|y| (y - mb).powi(2)).sum::<f64>().sqrt();
    cov / (sa * sb)
}

// ------------------------------------------------------------- distribution

#[test]
fn quantiles_match_a_known_sample() {
    let d = Distribution::new((1..=101).map(f64::from)).unwrap();
    assert_eq!(d.min(), 1.0);
    assert_eq!(d.max(), 101.0);
    assert_eq!(d.percentile(50.0).unwrap(), 51.0);
    assert_eq!(d.percentile(0.0).unwrap(), 1.0);
    assert_eq!(d.percentile(100.0).unwrap(), 101.0);
    assert!((d.percentile(5.0).unwrap() - 6.0).abs() < 1e-9);
}

#[test]
fn var_is_the_lower_tail_and_expected_shortfall_is_worse() {
    let d = Distribution::new((1..=1000).map(f64::from)).unwrap();
    let var = d.value_at_risk(0.95).unwrap();
    let es = d.expected_shortfall(0.95).unwrap();

    // 95% VaR is the 5th percentile of a larger-is-better sample.
    assert!((var - 50.95).abs() < 1.0, "var {var}");
    assert!(es < var, "ES {es} must be at least as bad as VaR {var}");
    // The tail mean of 1..=50 is about 25.5.
    assert!((es - 25.5).abs() < 1.5, "es {es}");
}

#[test]
fn losses_stay_negative_rather_than_being_sign_flipped() {
    let d = Distribution::new([-100.0, -50.0, -10.0, 5.0, 20.0]).unwrap();
    let var = d.value_at_risk(0.90).unwrap();
    assert!(var < 0.0, "a loss must come back negative, got {var}");
}

#[test]
fn probability_below_counts_the_left_tail() {
    let d = Distribution::new((1..=100).map(f64::from)).unwrap();
    assert!((d.probability_below(51.0) - 0.50).abs() < 1e-9);
    assert_eq!(d.probability_below(0.0), 0.0);
    assert_eq!(d.probability_below(1_000.0), 1.0);
}

#[test]
fn a_degenerate_or_invalid_sample_is_rejected() {
    assert!(Distribution::new(Vec::<f64>::new()).is_err());
    assert!(Distribution::new([1.0, f64::NAN]).is_err());
    assert!(Distribution::new([1.0, f64::INFINITY]).is_err());
}

#[test]
fn a_single_sample_still_answers() {
    let d = Distribution::new([42.0]).unwrap();
    assert_eq!(d.mean(), 42.0);
    assert_eq!(d.stddev(), 0.0);
    assert_eq!(d.percentile(50.0).unwrap(), 42.0);
}

#[test]
fn out_of_range_quantiles_are_rejected() {
    let d = Distribution::new([1.0, 2.0]).unwrap();
    assert!(d.quantile(-0.1).is_err());
    assert!(d.quantile(1.1).is_err());
    assert!(d.value_at_risk(0.0).is_err());
    assert!(d.value_at_risk(1.0).is_err());
}

// ------------------------------------------------------------- monte carlo

#[test]
fn a_seeded_run_is_reproducible() {
    let model = Gbm::new(0.05, 0.4).unwrap();
    let mc = MonteCarlo::new(500, 100, DAILY).seed(77);
    let a = mc.run(&model, 100.0, |p| *p.last().unwrap()).unwrap();
    let b = mc.run(&model, 100.0, |p| *p.last().unwrap()).unwrap();
    assert_eq!(a.samples(), b.samples());
}

#[test]
fn a_path_result_does_not_depend_on_how_many_paths_run() {
    // Per-path streams, so growing the run does not perturb earlier results.
    let model = Gbm::new(0.0, 0.4).unwrap();
    let small = MonteCarlo::new(10, 50, DAILY)
        .seed(5)
        .run(&model, 100.0, |p| *p.last().unwrap())
        .unwrap();
    let large = MonteCarlo::new(100, 50, DAILY)
        .seed(5)
        .run(&model, 100.0, |p| *p.last().unwrap())
        .unwrap();
    // The 10 smallest of the large run must contain every value of the small
    // run, since both sorted samples share the first 10 streams.
    for v in small.samples() {
        assert!(
            large.samples().contains(v),
            "value {v} vanished when the run grew"
        );
    }
}

#[test]
fn the_measurement_closure_decides_what_is_measured() {
    let model = Gbm::new(0.0, 0.8).unwrap();
    let mc = MonteCarlo::new(2_000, 365, DAILY).seed(9);

    let terminal = mc.run(&model, 100.0, |p| *p.last().unwrap()).unwrap();
    let drawdown = mc.run(&model, 100.0, max_drawdown).unwrap();

    assert!(terminal.min() > 0.0);
    assert!((0.0..=1.0).contains(&drawdown.mean()));
    assert!(
        drawdown.percentile(95.0).unwrap() > drawdown.percentile(50.0).unwrap(),
        "drawdown should have a right tail"
    );
}

#[test]
fn max_drawdown_measures_peak_to_trough() {
    assert_eq!(max_drawdown(&[100.0, 200.0, 100.0]), 0.5);
    assert_eq!(max_drawdown(&[100.0, 110.0, 120.0]), 0.0);
    // The worst dip is retained even after a full recovery.
    assert!((max_drawdown(&[100.0, 50.0, 300.0]) - 0.5).abs() < 1e-9);
    assert_eq!(max_drawdown(&[]), 0.0);
}

#[test]
fn correlated_runs_measure_both_assets() {
    let assets = vec![Gbm::new(0.0, 0.5).unwrap(), Gbm::new(0.0, 0.3).unwrap()];
    let corr = vec![vec![1.0, 0.8], vec![0.8, 1.0]];
    let m = CorrelatedGbm::new(assets, &corr).unwrap();

    // Measure the ratio, which is what a collateral/debt pair cares about.
    let out = MonteCarlo::new(2_000, 90, DAILY)
        .seed(21)
        .run_correlated(&m, &[3_000.0, 1.0], |paths| {
            paths[0].last().unwrap() / paths[1].last().unwrap()
        })
        .unwrap();

    assert_eq!(out.len(), 2_000);
    assert!(out.min() > 0.0);
}
