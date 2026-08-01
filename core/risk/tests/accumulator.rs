//! Behavioural tests for the risk accumulator.

use ank_risk::RiskAccumulator;

const WAD: u128 = 1_000_000_000_000_000_000;
const HOUR: u64 = 3_600;

/// Feed an equity path at hourly timestamps with a constant health factor.
fn feed(path: &[u128], hf_bps: u64) -> RiskAccumulator {
    let mut acc = RiskAccumulator::default();
    for (i, net) in path.iter().enumerate() {
        let _ = acc.update(1_704_067_200 + i as u64 * HOUR, *net, hf_bps);
    }
    acc
}

// -------------------------------------------------------------- drawdown

#[test]
fn first_update_seeds_the_baseline_with_no_drawdown() {
    let mut acc = RiskAccumulator::default();
    let dd = acc.update(1_000, 100 * WAD, 20_000);
    assert_eq!(dd, 0);
    assert_eq!(acc.n, 1);
    assert_eq!(acc.max_drawdown_e18, 0);
}

#[test]
fn a_monotonically_rising_equity_curve_has_no_drawdown() {
    let acc = feed(&[100 * WAD, 110 * WAD, 120 * WAD, 130 * WAD], 20_000);
    assert_eq!(acc.max_drawdown_e18, 0);
    assert_eq!(acc.last_drawdown_e18, 0);
}

#[test]
fn drawdown_is_measured_from_the_running_peak() {
    // Peak 120, trough 90 => drawdown 30.
    let acc = feed(&[100 * WAD, 120 * WAD, 90 * WAD], 20_000);
    assert_eq!(acc.max_drawdown_e18, 30 * WAD);
    assert_eq!(acc.last_drawdown_e18, 30 * WAD);
}

#[test]
fn max_drawdown_survives_a_recovery() {
    // Dips to 90 (dd 30 from peak 120), then recovers past the old peak.
    let acc = feed(&[100 * WAD, 120 * WAD, 90 * WAD, 150 * WAD], 20_000);
    assert_eq!(acc.max_drawdown_e18, 30 * WAD, "worst dip must be retained");
    assert_eq!(acc.last_drawdown_e18, 0, "current drawdown is back to zero");
}

#[test]
fn deepest_of_several_dips_wins() {
    let acc = feed(
        &[
            100 * WAD,
            95 * WAD,
            100 * WAD,
            60 * WAD,
            100 * WAD,
            80 * WAD,
        ],
        20_000,
    );
    assert_eq!(acc.max_drawdown_e18, 40 * WAD);
}

#[test]
fn update_returns_the_current_drawdown() {
    let mut acc = RiskAccumulator::default();
    assert_eq!(acc.update(0, 100 * WAD, 20_000), 0);
    assert_eq!(acc.update(HOUR, 120 * WAD, 20_000), 0);
    assert_eq!(acc.update(2 * HOUR, 90 * WAD, 20_000), 30 * WAD);
    assert_eq!(acc.update(3 * HOUR, 110 * WAD, 20_000), 10 * WAD);
}

// -------------------------------------------------------------- health factor

#[test]
fn health_factor_bounds_track_min_and_max() {
    let mut acc = RiskAccumulator::default();
    for (i, hf) in [15_000u64, 12_000, 30_000, 9_000, 11_000]
        .iter()
        .enumerate()
    {
        let _ = acc.update(i as u64 * HOUR, 100 * WAD, *hf);
    }
    assert_eq!(acc.min_hf_bps, 9_000);
    assert_eq!(acc.max_hf_bps, 30_000);
}

#[test]
fn a_single_observation_sets_both_bounds() {
    // Seeding min from a zero-initialised field would wrongly pin it at 0.
    let mut acc = RiskAccumulator::default();
    let _ = acc.update(0, 100 * WAD, 17_500);
    assert_eq!(acc.min_hf_bps, 17_500);
    assert_eq!(acc.max_hf_bps, 17_500);
}

// -------------------------------------------------------------- summary

#[test]
fn flat_equity_has_zero_volatility_and_zero_return() {
    let acc = feed(&[100 * WAD; 10], 20_000);
    let s = acc.finalize();
    assert_eq!(s.ticks.0, 10);
    assert_eq!(s.max_drawdown_e18.0, 0);
    assert_eq!(s.total_pnl_e18.0, 0);
    assert_eq!(s.vol_annual, 0.0);
    assert_eq!(s.total_return, 0.0);
    assert_eq!(s.terminal_net_e18.0, s.initial_net_e18.0);
}

#[test]
fn total_return_and_pnl_match_the_equity_endpoints() {
    let acc = feed(&[100 * WAD, 110 * WAD, 125 * WAD], 20_000);
    let s = acc.finalize();
    assert_eq!(s.initial_net_e18.0, 100 * WAD);
    assert_eq!(s.terminal_net_e18.0, 125 * WAD);
    assert_eq!(s.total_pnl_e18.0, 25 * WAD as i128);
    assert!(
        (s.total_return - 0.25).abs() < 1e-12,
        "got {}",
        s.total_return
    );
}

#[test]
fn a_losing_run_reports_negative_pnl() {
    let acc = feed(&[100 * WAD, 80 * WAD], 20_000);
    let s = acc.finalize();
    assert_eq!(s.total_pnl_e18.0, -(20 * WAD as i128));
    assert!(s.total_return < 0.0);
}

#[test]
fn wins_and_losses_partition_the_return_ticks() {
    // 4 transitions: up, down, up, down.
    let acc = feed(
        &[100 * WAD, 110 * WAD, 105 * WAD, 120 * WAD, 90 * WAD],
        20_000,
    );
    let s = acc.finalize();
    assert_eq!(s.wins.0 + s.losses.0, 4, "one return per transition");
    assert_eq!(s.losses.0, 2);
    assert_eq!(s.wins.0, 2);
    assert!((s.win_rate - 0.5).abs() < 1e-12);
}

#[test]
fn volatility_is_positive_for_a_choppy_curve_and_ordered_by_choppiness() {
    let calm = feed(&[100 * WAD, 101 * WAD, 100 * WAD, 101 * WAD], 20_000).finalize();
    let wild = feed(&[100 * WAD, 150 * WAD, 70 * WAD, 160 * WAD], 20_000).finalize();
    assert!(calm.vol_annual > 0.0);
    assert!(
        wild.vol_annual > calm.vol_annual,
        "wild {} should exceed calm {}",
        wild.vol_annual,
        calm.vol_annual
    );
}

#[test]
fn sharpe_is_zero_when_volatility_is_zero() {
    let s = feed(&[100 * WAD; 5], 20_000).finalize();
    assert_eq!(s.vol_annual, 0.0);
    assert_eq!(s.sharpe, 0.0, "must not divide by zero");
}

#[test]
fn millisecond_timestamps_are_normalised_to_seconds() {
    // The same path at ms and s timestamps must annualize identically.
    let mut ms = RiskAccumulator::default();
    let mut sec = RiskAccumulator::default();
    for i in 0..8u64 {
        let net = (100 + i as u128) * WAD;
        let t = 1_704_067_200 + i * HOUR;
        let _ = ms.update(t * 1_000, net, 20_000);
        let _ = sec.update(t, net, 20_000);
    }
    let (a, b) = (ms.finalize(), sec.finalize());
    assert!((a.apr - b.apr).abs() < 1e-9, "ms {} vs s {}", a.apr, b.apr);
    assert!((a.vol_annual - b.vol_annual).abs() < 1e-9);
}

#[test]
fn an_empty_accumulator_finalizes_without_panicking() {
    let s = RiskAccumulator::default().finalize();
    assert_eq!(s.ticks.0, 0);
    assert_eq!(s.max_drawdown_e18.0, 0);
    assert!(s.vol_annual.is_finite());
    assert!(s.sharpe.is_finite());
    assert!(s.sortino.is_finite());
    assert!(s.apr.is_finite());
    assert!(s.apy.is_finite());
}

#[test]
fn zero_equity_does_not_produce_nan_returns() {
    // A wipeout to zero then flat: returns must stay finite.
    let s = feed(&[100 * WAD, 0, 0], 20_000).finalize();
    assert!(s.vol_annual.is_finite(), "vol became {}", s.vol_annual);
    assert!(s.total_return.is_finite());
    assert_eq!(s.max_drawdown_e18.0, 100 * WAD);
}

// ------------------------------------------------------- no-debt health factor

#[test]
fn a_debt_free_tick_does_not_define_the_health_factor_bounds() {
    // An infinite health factor is not an observation about risk; folding it in
    // would make max_hf_bps report u64::MAX for any run that was ever
    // debt-free.
    use ank_risk::NO_DEBT_HF_BPS;
    let mut acc = RiskAccumulator::default();
    let _ = acc.update(0, 100 * WAD, NO_DEBT_HF_BPS);
    let _ = acc.update(HOUR, 100 * WAD, 15_000);
    let _ = acc.update(2 * HOUR, 100 * WAD, 12_000);
    let _ = acc.update(3 * HOUR, 100 * WAD, NO_DEBT_HF_BPS);

    assert_eq!(acc.min_hf_bps, 12_000);
    assert_eq!(
        acc.max_hf_bps, 15_000,
        "the sentinel must not become the max"
    );
}

#[test]
fn a_run_with_no_debt_at_all_reports_zero_bounds() {
    use ank_risk::NO_DEBT_HF_BPS;
    let mut acc = RiskAccumulator::default();
    for i in 0..5 {
        let _ = acc.update(i * HOUR, 100 * WAD, NO_DEBT_HF_BPS);
    }
    let s = acc.finalize();
    assert_eq!(s.ticks.0, 5, "equity is still tracked");
    assert_eq!(s.max_hf_bps.0, 0, "no health factor was ever observed");
}
