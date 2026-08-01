#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]

//! ank-opt: Hyper-parameter optimization for ank (pure Rust).
//!
//! Algorithms: grid, random, genetic (GA), differential evolution (DE), successive halving scheduler.
//!
//! ## Quickstart
//! ```rust
//! # use ank_opt::*;
//! # fn main() -> anyhow::Result<()> {
//! let space = Space::new()
//!     .real("ltv", 0.30, 0.70).log(false)
//!     .int("rebalance_secs", 60, 3600).step(60)
//!     .cat("fee_model", ["flat","prop"]);
//!
//! // Objective is your simulation: params -> score (higher is better).
//! struct MyObj;
//! impl Objective for MyObj {
//!     fn eval(&mut self, p: &Params, _resources: u64, seed: u64) -> anyhow::Result<f64> {
//!         let ltv = p["ltv"].as_f64();
//!         let reb = p["rebalance_secs"].as_i64() as f64;
//!         let fee = if p["fee_model"].as_cat_idx() == 0 { 0.001 } else { 0.0 };
//!         Ok(ltv * 2.0 - reb.log10() - fee * 10.0 + (seed as f64 * 0.0)) // placeholder
//!     }
//! }
//!
//! let mut opt = Optimizer::new(
//!     Algo::de(42).pop_size(20).f(0.7).cr(0.9),
//!     Some(Scheduler::sha( /*min_r*/100, /*max_r*/10_000, /*eta*/3)),
//! );
//! let res = opt.run(&mut MyObj, &space, Budget::trials(100).and_max_time_ms(10_000))?;
//! assert!(res.best.score.is_finite());
//! # Ok(())
//! # }
//! ```

use anyhow::Result;
use indexmap::IndexMap;
use rand::{rngs::StdRng, Rng, SeedableRng};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Parameter value.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Value {
    /// Real-valued parameter.
    Real(f64),
    /// Integer-valued parameter.
    Int(i64),
    /// Categorical parameter (index).
    Cat(usize),
}

impl Value {
    /// Convert to f64 (real, int, or categorical index as f64).
    pub fn as_f64(&self) -> f64 {
        match self {
            Value::Real(x) => *x,
            Value::Int(i) => *i as f64,
            Value::Cat(i) => *i as f64,
        }
    }
    /// Convert to i64 (real rounded, int, or categorical index as i64).
    pub fn as_i64(&self) -> i64 {
        match self {
            Value::Real(x) => *x as i64,
            Value::Int(i) => *i,
            Value::Cat(i) => *i as i64,
        }
    }
    /// Get categorical index.
    pub fn as_cat_idx(&self) -> usize {
        match self {
            Value::Cat(i) => *i,
            _ => panic!("not categorical"),
        }
    }
}

/// Named parameter set.
pub type Params = IndexMap<String, Value>;

/// Spec for one dimension.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Dim {
    /// Real-valued dimension.
    Real {
        /// Name of the dimension.
        name: String,
        /// Lower bound.
        low: f64,
        /// Upper bound.
        high: f64,
        /// Log scale.
        log: bool,
    },
    /// Integer-valued dimension.
    Int {
        /// Name of the dimension.
        name: String,
        /// Lower bound.
        low: i64,
        /// Upper bound.
        high: i64,
        /// Step size.
        step: i64,
    },
    /// Categorical dimension.
    Cat {
        /// Name of the dimension.
        name: String,
        /// Choices.
        choices: Vec<String>,
    },
}

impl Dim {
    /// Get the name of the dimension.
    pub fn name(&self) -> &str {
        match self {
            Dim::Real { name, .. } | Dim::Int { name, .. } | Dim::Cat { name, .. } => name,
        }
    }
}

/// Parameter space (Cartesian product of dims).
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Space {
    /// Dimensions of the space.
    pub dims: Vec<Dim>,
}

impl Space {
    /// Create a new parameter space.
    pub fn new() -> Self {
        Self { dims: vec![] }
    }
    /// Add a real-valued dimension.
    pub fn real(mut self, name: impl Into<String>, low: f64, high: f64) -> Self {
        self.dims.push(Dim::Real {
            name: name.into(),
            low,
            high,
            log: false,
        });
        self
    }
    /// Add an integer-valued dimension.
    pub fn int(mut self, name: impl Into<String>, low: i64, high: i64) -> Self {
        self.dims.push(Dim::Int {
            name: name.into(),
            low,
            high,
            step: 1,
        });
        self
    }
    /// Add a categorical dimension.
    pub fn cat(
        mut self,
        name: impl Into<String>,
        choices: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.dims.push(Dim::Cat {
            name: name.into(),
            choices: choices.into_iter().map(|s| s.into()).collect(),
        });
        self
    }
    /// Set log scale for the last real dimension.
    pub fn log(mut self, on: bool) -> Self {
        if let Some(Dim::Real { log, .. }) = self.dims.last_mut() {
            *log = on;
        }
        self
    }
    /// Set step size for the last integer dimension.
    pub fn step(mut self, s: i64) -> Self {
        if let Some(Dim::Int { step, .. }) = self.dims.last_mut() {
            *step = s.max(1);
        }
        self
    }
}

/// Trial result.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Trial {
    /// Trial ID.
    pub id: u64,
    /// Parameter set.
    pub params: Params,
    /// Score.
    pub score: f64,
    /// Resources used.
    pub resources: u64,
}

/// Overall result with leaderboard.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct OptResult {
    /// Best trial.
    pub best: Trial,
    /// All trials.
    pub history: Vec<Trial>,
}

/// Objective to optimize: higher score is better.
pub trait Objective {
    /// Evaluate a parameter setting with an optional resource budget (e.g., ticks) and a seed.
    fn eval(&mut self, params: &Params, resources: u64, seed: u64) -> Result<f64>;
}

/// Budget configuration: limit by trials and/or wall-clock (ms).
#[derive(Clone, Copy, Debug, Default)]
pub struct Budget {
    /// Number of trials.
    pub trials: u64,
    /// Maximum wall-clock time in ms.
    pub max_time_ms: Option<u128>,
}

impl Budget {
    /// Set number of trials.
    pub fn trials(n: u64) -> Self {
        Self {
            trials: n,
            max_time_ms: None,
        }
    }
    /// Set maximum wall-clock time in ms.
    pub fn and_max_time_ms(mut self, ms: u128) -> Self {
        self.max_time_ms = Some(ms);
        self
    }
}

/// Scheduler for multi-fidelity evaluation (Successive Halving).
#[derive(Clone, Copy, Debug)]
pub struct Scheduler {
    /// Minimum resources.
    pub min_r: u64,
    /// Maximum resources.
    pub max_r: u64,
    /// Halving factor.
    pub eta: u64,
}

impl Scheduler {
    /// Create SHA schedule. Example: min_r=100, max_r=10_000, eta=3.
    pub fn sha(min_r: u64, max_r: u64, eta: u64) -> Self {
        Self {
            min_r,
            max_r,
            eta: eta.max(2),
        }
    }
    /// Return resource ladder: [r0, r1, ..., rK].
    pub fn ladder(&self) -> Vec<u64> {
        let mut v = vec![];
        let mut r = self.min_r;
        while r < self.max_r {
            v.push(r);
            r *= self.eta;
        }
        v.push(self.max_r);
        v
    }
}

/// Sampling/optimization algorithms.
#[derive(Clone, Debug)]
pub enum Algo {
    /// Grid search.
    Grid(Grid),
    /// Uniform random search.
    Random(Random),
    /// Genetic algorithm.
    GA(GA),
    /// Differential evolution.
    DE(DE),
}

impl Algo {
    /// Create grid search.
    pub fn grid() -> Self {
        Self::Grid(Grid)
    }
    /// Create random search.
    pub fn random(seed: u64) -> Self {
        Self::Random(Random::new(seed))
    }
    /// Create genetic algorithm.
    pub fn ga(seed: u64) -> GA {
        GA::new(seed)
    }
    /// Create differential evolution.
    pub fn de(seed: u64) -> DE {
        DE::new(seed)
    }
    /// Convert builder to Algo.
    pub fn into(self) -> Self {
        self
    }
}

// `Algo::ga`/`Algo::de` hand back builders, and `Optimizer::new` takes
// `impl Into<Algo>` — without these the two algorithms cannot be passed to it.
impl From<GA> for Algo {
    fn from(g: GA) -> Self {
        Algo::GA(g)
    }
}

impl From<DE> for Algo {
    fn from(d: DE) -> Self {
        Algo::DE(d)
    }
}

/// Cartesian grid (finite).
#[derive(Clone, Debug, Default)]
pub struct Grid;

impl Grid {
    /// Enumerate all parameter combinations in the space.
    pub fn enumerate(&self, space: &Space) -> Vec<Params> {
        fn rec(acc: &mut Vec<Params>, dims: &[Dim], cur: Params) {
            if dims.is_empty() {
                acc.push(cur);
                return;
            }
            match &dims[0] {
                Dim::Real {
                    name,
                    low,
                    high,
                    log,
                } => {
                    // heuristic 10 bins
                    let bins = 10;
                    for i in 0..=bins {
                        let t = i as f64 / bins as f64;
                        let val = if *log {
                            let (a, b) = (low.max(1e-12), high);
                            (a.ln() + (b / a).ln() * t).exp()
                        } else {
                            low + (high - low) * t
                        };
                        let mut next = cur.clone();
                        next.insert(name.clone(), Value::Real(val));
                        rec(acc, &dims[1..], next);
                    }
                }
                Dim::Int {
                    name,
                    low,
                    high,
                    step,
                } => {
                    let mut i = *low;
                    while i <= *high {
                        let mut next = cur.clone();
                        next.insert(name.clone(), Value::Int(i));
                        rec(acc, &dims[1..], next);
                        i += *step;
                    }
                }
                Dim::Cat { name, choices } => {
                    for (idx, _) in choices.iter().enumerate() {
                        let mut next = cur.clone();
                        next.insert(name.clone(), Value::Cat(idx));
                        rec(acc, &dims[1..], next);
                    }
                }
            }
        }
        let mut out = vec![];
        rec(&mut out, &space.dims, IndexMap::new());
        out
    }
}

/// Uniform random sampler.
#[derive(Clone, Debug)]
pub struct Random {
    rng: StdRng,
}

impl Random {
    /// Create a new random sampler.
    pub fn new(seed: u64) -> Self {
        Self {
            rng: StdRng::seed_from_u64(seed),
        }
    }
    /// Sample one parameter set from the space.
    pub fn sample_one(&mut self, space: &Space) -> Params {
        let mut p = Params::new();
        for d in &space.dims {
            match d {
                Dim::Real {
                    name,
                    low,
                    high,
                    log,
                } => {
                    let x = if *log {
                        let lo = low.max(1e-12).ln();
                        let hi = high.ln();
                        (lo + self.rng.random::<f64>() * (hi - lo)).exp()
                    } else {
                        self.rng.random_range(*low..=*high)
                    };
                    p.insert(name.clone(), Value::Real(x));
                }
                Dim::Int {
                    name,
                    low,
                    high,
                    step,
                } => {
                    let nsteps = ((*high - *low) / *step).max(0) as u64;
                    let k = if nsteps > 0 {
                        self.rng.random_range(0..=nsteps)
                    } else {
                        0
                    };
                    p.insert(name.clone(), Value::Int(*low + (k as i64) * *step));
                }
                Dim::Cat { name, choices } => {
                    let k = if choices.is_empty() {
                        0
                    } else {
                        self.rng.random_range(0..choices.len())
                    };
                    p.insert(name.clone(), Value::Cat(k));
                }
            }
        }
        p
    }
}

/// Simple Genetic Algorithm (mixed spaces).
#[derive(Clone, Debug)]
pub struct GA {
    rng: StdRng,
    pop: usize,
    gens: usize,
    p_mut: f64,
    tournament_k: usize,
}

impl GA {
    /// Create a new genetic algorithm.
    pub fn new(seed: u64) -> Self {
        Self {
            rng: StdRng::seed_from_u64(seed),
            pop: 24,
            gens: 30,
            p_mut: 0.10,
            tournament_k: 3,
        }
    }
    /// Set population size.
    pub fn pop_size(mut self, n: usize) -> Self {
        self.pop = n.max(4);
        self
    }
    /// Set number of generations.
    pub fn gens(mut self, g: usize) -> Self {
        self.gens = g.max(1);
        self
    }
    /// Set mutation probability.
    pub fn p_mut(mut self, p: f64) -> Self {
        self.p_mut = p.clamp(0.0, 1.0);
        self
    }
    /// Mutate a parameter set.
    pub fn mutate(&mut self, space: &Space, p: &mut Params) {
        for d in &space.dims {
            if self.rng.random::<f64>() < self.p_mut {
                match d {
                    Dim::Real {
                        name,
                        low,
                        high,
                        log,
                    } => {
                        let cur = p[name].as_f64();
                        let noise = self.rng.random_range(-0.05..0.05) * (high - low);
                        let mut v = (cur + noise).clamp(*low, *high);
                        if *log {
                            v = v.max(1e-12);
                        }
                        p.insert(name.clone(), Value::Real(v));
                    }
                    Dim::Int {
                        name,
                        low,
                        high,
                        step,
                    } => {
                        let cur = p[name].as_i64();
                        let dir = if self.rng.random::<bool>() { 1 } else { -1 };
                        let v = (cur + dir * *step).clamp(*low, *high);
                        p.insert(name.clone(), Value::Int(v));
                    }
                    Dim::Cat { name, choices } => {
                        let k = if choices.is_empty() {
                            0
                        } else {
                            self.rng.random_range(0..choices.len())
                        };
                        p.insert(name.clone(), Value::Cat(k));
                    }
                }
            }
        }
    }
    /// Crossover two parameter sets.
    pub fn crossover(&mut self, a: &Params, b: &Params) -> Params {
        let mut c = a.clone();
        for (k, v) in b.iter() {
            if self.rng.random::<bool>() {
                c.insert(k.clone(), v.clone());
            }
        }
        c
    }
}

/// Differential Evolution (continuous dims primarily).
#[derive(Clone, Debug)]
pub struct DE {
    rng: StdRng,
    pop: usize,
    gens: usize,
    f: f64,
    cr: f64,
}

impl DE {
    /// Create a new differential evolution optimizer.
    pub fn new(seed: u64) -> Self {
        Self {
            rng: StdRng::seed_from_u64(seed),
            pop: 24,
            gens: 60,
            f: 0.7,
            cr: 0.9,
        }
    }
    /// Set population size.
    pub fn pop_size(mut self, n: usize) -> Self {
        self.pop = n.max(4);
        self
    }
    /// Set number of generations.
    pub fn gens(mut self, g: usize) -> Self {
        self.gens = g.max(1);
        self
    }
    /// Set mutation factor.
    pub fn f(mut self, v: f64) -> Self {
        self.f = v.clamp(0.1, 1.0);
        self
    }
    /// Set crossover rate.
    pub fn cr(mut self, v: f64) -> Self {
        self.cr = v.clamp(0.0, 1.0);
        self
    }
}

/// Optimizer for parameter search.
pub struct Optimizer {
    algo: Algo,
    sched: Option<Scheduler>,
}

impl Optimizer {
    /// Create a new optimizer.
    pub fn new(algo: impl Into<Algo>, sched: Option<Scheduler>) -> Self {
        Self {
            algo: algo.into(),
            sched,
        }
    }

    /// Run the optimization algorithm on the given objective function.
    ///
    /// Returns the best trial found and the complete history of all evaluations.
    pub fn run<O: Objective>(
        &mut self,
        obj: &mut O,
        space: &Space,
        budget: Budget,
    ) -> Result<OptResult> {
        use std::time::{Duration, Instant};
        let deadline = budget
            .max_time_ms
            .map(|ms: u128| Duration::from_millis(ms as u64))
            .map(|d| Instant::now() + d);

        let mut trials: Vec<Trial> = vec![];
        let mut id = 0u64;

        match &mut self.algo {
            Algo::Grid(g) => {
                let ladder = self.sched.map(|s| s.ladder()).unwrap_or_else(|| vec![0]);
                let rs = *ladder.last().unwrap_or(&0);
                for p in g.enumerate(space).into_iter().take(budget.trials as usize) {
                    if let Some(d) = deadline {
                        if Instant::now() > d {
                            break;
                        }
                    }
                    let score = obj.eval(&p, rs, id)?; // use max resources for grid
                    trials.push(Trial {
                        id,
                        params: p,
                        score,
                        resources: rs,
                    });
                    id += 1;
                }
            }
            Algo::Random(r) => {
                let ladder = self.sched.map(|s| s.ladder()).unwrap_or_else(|| vec![0]);
                for _ in 0..budget.trials {
                    if let Some(d) = deadline {
                        if Instant::now() > d {
                            break;
                        }
                    }
                    let p = r.sample_one(space);
                    let mut s_best = f64::NEG_INFINITY;
                    let mut r_used = 0;
                    for rs in &ladder {
                        let s = obj.eval(&p, *rs, id)?;
                        if s > s_best {
                            s_best = s;
                            r_used = *rs;
                        } else {
                            // early stop if not improving
                            break;
                        }
                    }
                    trials.push(Trial {
                        id,
                        params: p,
                        score: s_best,
                        resources: r_used,
                    });
                    id += 1;
                }
            }
            Algo::GA(ga) => {
                let mut rnd = Random::new(ga.rng.clone().random());
                let mut pop: Vec<(Params, f64, u64)> = (0..ga.pop)
                    .map(|_| {
                        let p = rnd.sample_one(space);
                        let s = obj
                            .eval(&p, self.sched.map(|s| s.min_r).unwrap_or(0), id)
                            .unwrap_or(f64::NEG_INFINITY);
                        (p, s, self.sched.map(|s| s.min_r).unwrap_or(0))
                    })
                    .collect();

                for (p, s, r_) in &pop {
                    trials.push(Trial {
                        id,
                        params: p.clone(),
                        score: *s,
                        resources: *r_,
                    });
                    id += 1;
                }

                for _ in 0..ga.gens {
                    if let Some(d) = deadline {
                        if Instant::now() > d {
                            break;
                        }
                    }
                    // tournament select 2 parents
                    let pick = |rng: &mut StdRng, pool: &Vec<(Params, f64, u64)>| -> usize {
                        let k = ga.tournament_k.min(pool.len()).max(1);
                        let mut best_idx = 0;
                        let mut best_score = f64::NEG_INFINITY;
                        for _ in 0..k {
                            let i = rng.random_range(0..pool.len());
                            if pool[i].1 > best_score {
                                best_score = pool[i].1;
                                best_idx = i;
                            }
                        }
                        best_idx
                    };
                    let (pa_idx, pb_idx) = (pick(&mut ga.rng, &pop), pick(&mut ga.rng, &pop));
                    let (pa, pb) = (&pop[pa_idx], &pop[pb_idx]);
                    let mut child = ga.crossover(&pa.0, &pb.0);
                    ga.mutate(space, &mut child);
                    let s = obj.eval(&child, self.sched.map(|s| s.min_r).unwrap_or(0), id)?;
                    trials.push(Trial {
                        id,
                        params: child.clone(),
                        score: s,
                        resources: self.sched.map(|s| s.min_r).unwrap_or(0),
                    });
                    id += 1;

                    // replace worst if child better
                    if let Some((wi, _)) = pop
                        .iter()
                        .enumerate()
                        .min_by(|a, b| a.1 .1.total_cmp(&b.1 .1))
                    {
                        if s > pop[wi].1 {
                            pop[wi] = (child, s, self.sched.map(|s| s.min_r).unwrap_or(0));
                        }
                    }
                }
            }
            Algo::DE(de) => {
                // Only uses Real/Int (Int mapped to Real during evolve, rounded back)
                let mut rnd = Random::new(de.rng.clone().random());
                let mut pop: Vec<(Params, f64)> = (0..de.pop)
                    .map(|_| {
                        let p = rnd.sample_one(space);
                        let s = obj
                            .eval(&p, self.sched.map(|s| s.min_r).unwrap_or(0), id)
                            .unwrap_or(f64::NEG_INFINITY);
                        (p, s)
                    })
                    .collect();
                for _ in 0..de.gens {
                    if let Some(d) = deadline {
                        if Instant::now() > d {
                            break;
                        }
                    }
                    for i in 0..pop.len() {
                        // pick a,b,c distinct
                        let (a, b, c) = {
                            let mut idx = vec![];
                            while idx.len() < 3 {
                                let j = de.rng.random_range(0..pop.len());
                                if j != i && !idx.contains(&j) {
                                    idx.push(j);
                                }
                            }
                            (idx[0], idx[1], idx[2])
                        };
                        // mutate & crossover per dim
                        let mut trial = pop[i].0.clone();
                        let keys: Vec<_> = trial.keys().cloned().collect();
                        for k in keys {
                            let val = match space.dims.iter().find(|d| d.name() == k).unwrap() {
                                Dim::Real { low, high, .. } => {
                                    let xa = pop[a].0[&k].as_f64();
                                    let xb = pop[b].0[&k].as_f64();
                                    let xc = pop[c].0[&k].as_f64();
                                    let mut v = xa + de.f * (xb - xc);
                                    v = v.clamp(*low, *high);
                                    if de.rng.random::<f64>() < de.cr {
                                        Value::Real(v)
                                    } else {
                                        pop[i].0[&k].clone()
                                    }
                                }
                                Dim::Int {
                                    low, high, step, ..
                                } => {
                                    let xa = pop[a].0[&k].as_i64();
                                    let xb = pop[b].0[&k].as_i64();
                                    let xc = pop[c].0[&k].as_i64();
                                    let v = xa as f64 + de.f * ((xb - xc) as f64);
                                    let mut v = (v.round() as i64).clamp(*low, *high);
                                    // snap to step
                                    v = *low + (((v - *low) / *step) * *step);
                                    if de.rng.random::<f64>() < de.cr {
                                        Value::Int(v)
                                    } else {
                                        pop[i].0[&k].clone()
                                    }
                                }
                                Dim::Cat { choices, .. } => {
                                    if de.rng.random::<f64>() < 0.2 && !choices.is_empty() {
                                        Value::Cat(de.rng.random_range(0..choices.len()))
                                    } else {
                                        pop[i].0[&k].clone()
                                    }
                                }
                            };
                            trial.insert(k, val);
                        }
                        let s = obj.eval(&trial, self.sched.map(|s| s.min_r).unwrap_or(0), id)?;
                        if s > pop[i].1 {
                            pop[i] = (trial.clone(), s);
                        }
                        trials.push(Trial {
                            id,
                            params: trial,
                            score: s,
                            resources: self.sched.map(|s| s.min_r).unwrap_or(0),
                        });
                        id += 1;
                        if trials.len() as u64 >= budget.trials {
                            break;
                        }
                    }
                    if trials.len() as u64 >= budget.trials {
                        break;
                    }
                }
            }
        }

        // A budget that permits no evaluations leaves nothing to report;
        // erroring beats panicking on a caller's degenerate input.
        let best = trials
            .iter()
            .cloned()
            .max_by(|a, b| a.score.total_cmp(&b.score))
            .ok_or_else(|| {
                anyhow::anyhow!("no trials were evaluated; the budget permitted none")
            })?;
        Ok(OptResult {
            best,
            history: trials,
        })
    }
}
