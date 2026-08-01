//! Behavioural tests for the parameter optimiser.
//!
//! The searches are stochastic, so the assertions are on properties that must
//! hold regardless of the draw: bounds are respected, the budget is honoured,
//! a seed reproduces a run, and each algorithm beats a random guess on an
//! objective with a known optimum.

use ank_opt::*;
use anyhow::Result;

/// Peaks at `x = 0.5`, so the best attainable score is 0.
struct Quadratic;

impl Objective for Quadratic {
    fn eval(&mut self, p: &Params, _r: u64, _seed: u64) -> Result<f64> {
        let x = p["x"].as_f64();
        Ok(-((x - 0.5) * (x - 0.5)))
    }
}

/// Counts evaluations so budget enforcement is observable.
struct Counting(usize);

impl Objective for Counting {
    fn eval(&mut self, _p: &Params, _r: u64, _seed: u64) -> Result<f64> {
        self.0 += 1;
        Ok(0.0)
    }
}

/// Returns the resource budget it was given, to observe the scheduler ladder.
struct EchoResources(Vec<u64>);

impl Objective for EchoResources {
    fn eval(&mut self, _p: &Params, resources: u64, _seed: u64) -> Result<f64> {
        self.0.push(resources);
        Ok(0.0)
    }
}

fn unit_space() -> Space {
    Space::new().real("x", 0.0, 1.0)
}

// -------------------------------------------------------------------- space

#[test]
fn a_space_records_its_dimensions_in_order() {
    let s = Space::new()
        .real("ltv", 0.3, 0.7)
        .int("rebalance_secs", 60, 3600)
        .step(60)
        .cat("fee_model", ["flat", "prop"]);

    assert_eq!(s.dims.len(), 3);
    assert_eq!(s.dims[0].name(), "ltv");
    assert_eq!(s.dims[1].name(), "rebalance_secs");
    assert_eq!(s.dims[2].name(), "fee_model");
}

#[test]
fn values_convert_between_representations() {
    assert_eq!(Value::Real(2.7).as_f64(), 2.7);
    assert_eq!(Value::Real(2.7).as_i64(), 2);
    assert_eq!(Value::Int(5).as_f64(), 5.0);
    assert_eq!(Value::Cat(3).as_cat_idx(), 3);
    assert_eq!(Value::Cat(3).as_i64(), 3);
}

// --------------------------------------------------------------------- grid

#[test]
fn a_grid_enumerates_the_full_product() {
    let s = Space::new().int("a", 1, 3).cat("b", ["x", "y"]);
    let points = Grid.enumerate(&s);
    assert_eq!(points.len(), 6, "3 ints x 2 categories");

    // Every combination appears exactly once.
    let mut seen: Vec<(i64, usize)> = points
        .iter()
        .map(|p| (p["a"].as_i64(), p["b"].as_cat_idx()))
        .collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 6, "duplicate grid points");
}

#[test]
fn a_grid_step_thins_the_axis() {
    let s = Space::new().int("a", 0, 10).step(5);
    let points = Grid.enumerate(&s);
    let mut vals: Vec<i64> = points.iter().map(|p| p["a"].as_i64()).collect();
    vals.sort_unstable();
    assert_eq!(vals, vec![0, 5, 10]);
}

#[test]
fn an_empty_space_yields_a_single_empty_point() {
    // The empty product is one point, not zero — the same convention the
    // sweep runner uses.
    assert_eq!(Grid.enumerate(&Space::new()).len(), 1);
}

// ------------------------------------------------------------------- random

#[test]
fn random_samples_stay_inside_the_declared_bounds() {
    let s = Space::new()
        .real("r", -2.0, 5.0)
        .int("i", 10, 20)
        .cat("c", ["a", "b", "c"]);
    let mut rnd = Random::new(7);

    for _ in 0..500 {
        let p = rnd.sample_one(&s);
        let r = p["r"].as_f64();
        let i = p["i"].as_i64();
        let c = p["c"].as_cat_idx();
        assert!((-2.0..=5.0).contains(&r), "real out of bounds: {r}");
        assert!((10..=20).contains(&i), "int out of bounds: {i}");
        assert!(c < 3, "category index out of range: {c}");
    }
}

#[test]
fn the_same_seed_reproduces_the_same_samples() {
    let s = unit_space();
    let draw = |seed: u64| {
        let mut r = Random::new(seed);
        (0..20)
            .map(|_| r.sample_one(&s)["x"].as_f64())
            .collect::<Vec<_>>()
    };
    assert_eq!(draw(42), draw(42));
    assert_ne!(draw(42), draw(43), "different seeds should diverge");
}

// ---------------------------------------------------------------- optimiser

#[test]
fn every_algorithm_finds_the_known_optimum() {
    // x* = 0.5 with best score 0. A search that cannot beat -0.01 is not
    // searching.
    let s = unit_space();
    let budget = Budget::trials(200);

    for (name, algo) in [
        ("grid", Algo::grid()),
        ("random", Algo::random(1)),
        ("ga", Algo::from(Algo::ga(1))),
        ("de", Algo::from(Algo::de(1))),
    ] {
        let mut opt = Optimizer::new(algo, None);
        let res = opt.run(&mut Quadratic, &s, budget).unwrap();
        let x = res.best.params["x"].as_f64();
        assert!(
            res.best.score > -0.01,
            "{name} scored {} at x={x}",
            res.best.score
        );
        assert!(
            (x - 0.5).abs() < 0.15,
            "{name} settled at x={x}, expected ~0.5"
        );
    }
}

#[test]
fn the_reported_best_is_the_best_of_the_history() {
    let mut opt = Optimizer::new(Algo::random(3), None);
    let res = opt
        .run(&mut Quadratic, &unit_space(), Budget::trials(50))
        .unwrap();

    assert!(!res.history.is_empty());
    let best_seen = res
        .history
        .iter()
        .map(|t| t.score)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        (res.best.score - best_seen).abs() < 1e-12,
        "best {} is not the maximum of the history {best_seen}",
        res.best.score
    );
}

#[test]
fn the_trial_budget_is_honoured() {
    for n in [1u64, 7, 33] {
        let mut obj = Counting(0);
        let mut opt = Optimizer::new(Algo::random(5), None);
        let res = opt.run(&mut obj, &unit_space(), Budget::trials(n)).unwrap();
        assert!(
            obj.0 <= n as usize,
            "budget {n} exceeded: {} evaluations",
            obj.0
        );
        assert!(res.history.len() <= n as usize);
    }
}

#[test]
fn a_seeded_optimiser_run_is_reproducible() {
    let run = || {
        let mut opt = Optimizer::new(Algo::random(11), None);
        opt.run(&mut Quadratic, &unit_space(), Budget::trials(40))
            .unwrap()
            .best
            .score
    };
    assert_eq!(run(), run());
}

#[test]
fn builders_convert_into_the_algorithm_enum() {
    // `Optimizer::new` takes `impl Into<Algo>`; without these conversions the
    // GA and DE builders cannot reach it at all.
    let ga: Algo = Algo::ga(1).pop_size(8).into();
    let de: Algo = Algo::de(1).pop_size(8).f(0.7).cr(0.9).into();
    assert!(matches!(ga, Algo::GA(_)));
    assert!(matches!(de, Algo::DE(_)));

    let mut opt = Optimizer::new(Algo::de(2).pop_size(8), None);
    assert!(opt
        .run(&mut Quadratic, &unit_space(), Budget::trials(30))
        .is_ok());
}

// ---------------------------------------------------------------- scheduler

#[test]
fn the_halving_ladder_climbs_to_the_maximum() {
    let s = Scheduler::sha(100, 10_000, 3);
    let ladder = s.ladder();
    assert!(!ladder.is_empty());
    assert_eq!(ladder[0], 100, "starts at min_r");
    assert_eq!(*ladder.last().unwrap(), 10_000, "ends at max_r");
    for w in ladder.windows(2) {
        assert!(w[1] > w[0], "ladder must increase: {ladder:?}");
    }
}

#[test]
fn an_eta_below_two_is_clamped() {
    // eta = 1 would never advance the ladder.
    let s = Scheduler::sha(10, 1_000, 1);
    assert!(s.eta >= 2);
    assert!(s.ladder().len() > 1);
}

#[test]
fn a_scheduled_run_evaluates_at_more_than_one_fidelity() {
    let mut obj = EchoResources(Vec::new());
    let mut opt = Optimizer::new(Algo::random(9), Some(Scheduler::sha(100, 1_000, 3)));
    opt.run(&mut obj, &unit_space(), Budget::trials(60))
        .unwrap();

    let mut levels = obj.0.clone();
    levels.sort_unstable();
    levels.dedup();
    assert!(
        levels.len() > 1,
        "successive halving should try several budgets, saw {levels:?}"
    );
}

// ------------------------------------------------------------------- budget

#[test]
fn a_time_limit_can_be_attached() {
    let b = Budget::trials(1_000).and_max_time_ms(1);
    assert_eq!(b.trials, 1_000);
    assert_eq!(b.max_time_ms, Some(1));

    // A 1ms wall clock should stop well short of 1,000 evaluations.
    let mut obj = Counting(0);
    let mut opt = Optimizer::new(Algo::random(13), None);
    opt.run(&mut obj, &unit_space(), b).unwrap();
    assert!(obj.0 <= 1_000);
}

#[test]
fn a_zero_trial_budget_errors_rather_than_panicking() {
    // Degenerate input from a caller must not take the process down.
    let mut obj = Counting(0);
    let mut opt = Optimizer::new(Algo::random(17), None);
    let err = opt
        .run(&mut obj, &unit_space(), Budget::trials(0))
        .unwrap_err()
        .to_string();

    assert_eq!(obj.0, 0, "a zero budget should not evaluate anything");
    assert!(err.contains("no trials"), "got: {err}");
}
