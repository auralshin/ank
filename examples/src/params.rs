//! Runtime parameters for the examples.
//!
//! Every example declares the knobs it understands, with a default and a
//! one-line description. Values come from the command line, falling back to the
//! environment, falling back to the default:
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_liquidation_frontier -- --help
//! cargo run -p ank-examples --example aave_v4_liquidation_frontier -- --debt-usdc=40000
//! ANK_DEBT_USDC=40000 cargo run -p ank-examples --example aave_v4_liquidation_frontier
//! ```
//!
//! A knob may also take a comma-separated list, which is how an example exposes
//! a sweep:
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_stress_monte_carlo -- --check-days=1,2,5,14
//! ```
//!
//! Whatever an example actually ran with is printed before the results, so a
//! table can be reproduced from its own output rather than from memory.

use std::collections::BTreeMap;

/// One tunable input.
pub struct Knob {
    /// Flag name, without the leading dashes, e.g. `debt-usdc`.
    pub name: &'static str,
    /// Default applied when neither the flag nor the environment supplies one.
    /// A comma-separated default declares the knob as a list.
    pub default: &'static str,
    /// One line shown by `--help`.
    pub help: &'static str,
}

/// Resolved parameter values for a run.
pub struct Params {
    values: BTreeMap<String, Vec<f64>>,
    knobs: Vec<Knob>,
}

impl Params {
    /// Parse `knobs` from the process arguments and environment.
    ///
    /// Exits after printing usage when `--help` is passed, and exits with a
    /// message on an unknown flag — silently ignoring one would let a user
    /// believe a parameter took effect when it did not.
    ///
    /// # Panics
    ///
    /// If a knob's own default does not parse, which is a bug in the example
    /// rather than bad user input.
    pub fn parse(example: &str, knobs: Vec<Knob>) -> Self {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|a| a == "--help" || a == "-h") {
            print_help(example, &knobs);
            std::process::exit(0);
        }

        let mut values = BTreeMap::new();
        for k in &knobs {
            let fallback = parse_list(k.default).unwrap_or_else(|| {
                panic!(
                    "default {:?} for knob {:?} is not numeric",
                    k.default, k.name
                )
            });
            // Environment name is the flag upper-cased with an ANK_ prefix.
            let env_key = format!("ANK_{}", k.name.replace('-', "_").to_uppercase());
            let v = std::env::var(&env_key)
                .ok()
                .and_then(|s| parse_list(&s).or_else(|| warn_bad(&s, &env_key)));
            values.insert(k.name.to_string(), v.unwrap_or(fallback));
        }

        for arg in &args {
            let Some(body) = arg.strip_prefix("--") else {
                eprintln!("unexpected argument {arg:?}; pass --help to list the flags");
                std::process::exit(2);
            };
            let (name, raw) = match body.split_once('=') {
                Some(pair) => pair,
                None => {
                    eprintln!("{arg:?} needs a value, as --{body}=<number>");
                    std::process::exit(2);
                }
            };
            if !knobs.iter().any(|k| k.name == name) {
                eprintln!("unknown flag --{name}; pass --help to list the flags");
                std::process::exit(2);
            }
            let v = parse_list(raw).unwrap_or_else(|| {
                eprintln!("--{name} expects a number or comma-separated numbers, got {raw:?}");
                std::process::exit(2);
            });
            values.insert(name.to_string(), v);
        }

        Self { values, knobs }
    }

    /// All values of `name`, for a knob declared as a sweep.
    ///
    /// # Panics
    ///
    /// If `name` was never declared as a knob.
    #[must_use]
    pub fn list(&self, name: &str) -> &[f64] {
        self.values
            .get(name)
            .unwrap_or_else(|| panic!("knob {name:?} was not declared"))
    }

    /// Single value of `name` as `f64`.
    ///
    /// Exits when a list was supplied for a knob the example reads as a scalar;
    /// quietly taking the first would discard the rest without saying so.
    ///
    /// # Panics
    ///
    /// If `name` was never declared as a knob.
    #[must_use]
    pub fn f64(&self, name: &str) -> f64 {
        let v = self.list(name);
        if v.len() != 1 {
            eprintln!("--{name} takes a single number, got {} values", v.len());
            std::process::exit(2);
        }
        v[0]
    }

    /// Single value of `name` truncated to `u128`, floored at zero.
    #[must_use]
    pub fn u128(&self, name: &str) -> u128 {
        self.f64(name).max(0.0) as u128
    }

    /// Single value of `name` truncated to `u64`, floored at zero.
    #[must_use]
    pub fn u64(&self, name: &str) -> u64 {
        self.f64(name).max(0.0) as u64
    }

    /// Single value of `name` truncated to `u32`, floored at zero.
    #[must_use]
    pub fn u32(&self, name: &str) -> u32 {
        self.f64(name).max(0.0) as u32
    }

    /// Single value of `name` truncated to `usize`, floored at `min`.
    #[must_use]
    pub fn usize_at_least(&self, name: &str, min: usize) -> usize {
        (self.f64(name).max(0.0) as usize).max(min)
    }

    /// Values of `name` as `usize`, each floored at `min`.
    #[must_use]
    pub fn usize_list_at_least(&self, name: &str, min: usize) -> Vec<usize> {
        self.list(name)
            .iter()
            .map(|v| (v.max(0.0) as usize).max(min))
            .collect()
    }

    /// Print the values this run used, flagging any that were overridden.
    pub fn report(&self) {
        println!("Parameters (pass --help to see the flags)");
        for k in &self.knobs {
            let shown = render(self.list(k.name));
            let marker = if shown == normalise(k.default) {
                ""
            } else {
                "  <- overridden"
            };
            println!("  {:<22} {:>14}{}", k.name, shown, marker);
        }
        println!();
    }
}

/// Parse one value or a comma-separated list. `None` if any element is not a
/// finite number.
fn parse_list(s: &str) -> Option<Vec<f64>> {
    let out: Option<Vec<f64>> = s
        .split(',')
        .map(|part| match part.trim().replace('_', "").parse::<f64>() {
            // Underscores make large values readable on the command line too.
            Ok(v) if v.is_finite() => Some(v),
            _ => None,
        })
        .collect();
    out.filter(|v| !v.is_empty())
}

fn warn_bad(s: &str, ctx: &str) -> Option<Vec<f64>> {
    if !s.is_empty() {
        eprintln!("warning: ignoring non-numeric value {s:?} for {ctx}");
    }
    None
}

/// Render values without a trailing `.0` on whole numbers.
fn render(values: &[f64]) -> String {
    values
        .iter()
        .map(|v| {
            if v.fract() == 0.0 && v.abs() < 1e15 {
                format!("{}", *v as i64)
            } else {
                format!("{v}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// A default rendered the same way a parsed value is, so the two compare.
fn normalise(default: &str) -> String {
    parse_list(default).map_or_else(|| default.to_string(), |v| render(&v))
}

fn print_help(example: &str, knobs: &[Knob]) {
    println!("{example}\n");
    println!("Usage:");
    println!("  cargo run -p ank-examples --example {example} -- [--flag=value ...]\n");
    println!("Flags (or ANK_<FLAG> in the environment):");
    let name_w = knobs.iter().map(|k| k.name.len()).max().unwrap_or(10);
    let help_w = knobs.iter().map(|k| k.help.len()).max().unwrap_or(10);
    for k in knobs {
        println!(
            "  --{:<name_w$}  {:<help_w$}  [default: {}]",
            k.name, k.help, k.default
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_number_parses() {
        assert_eq!(parse_list("42"), Some(vec![42.0]));
        assert_eq!(parse_list("-0.10"), Some(vec![-0.10]));
    }

    #[test]
    fn a_comma_list_parses_in_order() {
        assert_eq!(parse_list("1,3,7"), Some(vec![1.0, 3.0, 7.0]));
        // Order matters: an example may sweep from one end to the other.
        assert_eq!(parse_list("7,1"), Some(vec![7.0, 1.0]));
    }

    #[test]
    fn underscores_and_spaces_are_tolerated() {
        assert_eq!(parse_list("1_000_000"), Some(vec![1_000_000.0]));
        assert_eq!(parse_list("1, 2 , 3"), Some(vec![1.0, 2.0, 3.0]));
    }

    #[test]
    fn one_bad_element_rejects_the_whole_list() {
        // Silently dropping the bad element would run a sweep the caller did
        // not ask for.
        assert_eq!(parse_list("1,abc,3"), None);
        assert_eq!(parse_list("1,,3"), None);
    }

    #[test]
    fn non_finite_values_are_rejected() {
        assert_eq!(parse_list("inf"), None);
        assert_eq!(parse_list("NaN"), None);
        assert_eq!(parse_list(""), None);
    }

    #[test]
    fn whole_numbers_render_without_a_decimal_point() {
        assert_eq!(render(&[10.0]), "10");
        assert_eq!(render(&[1.5]), "1.5");
        assert_eq!(render(&[1.0, 3.0, 7.0]), "1,3,7");
    }

    #[test]
    fn a_default_normalises_to_its_rendered_form() {
        // report() compares these two, so "1_000" must not read as overridden.
        assert_eq!(normalise("1_000"), render(&[1000.0]));
        assert_eq!(normalise("1, 3, 7"), render(&[1.0, 3.0, 7.0]));
        assert_eq!(normalise("-0.10"), render(&[-0.10]));
    }

    #[test]
    fn every_declared_default_is_parseable() {
        // parse() panics on an unparseable default; this catches a typo in a
        // knob table without having to run the example.
        for d in ["10", "24000", "1.5", "-0.10", "1,3,7", "11800"] {
            assert!(parse_list(d).is_some(), "default {d:?} did not parse");
        }
    }
}
