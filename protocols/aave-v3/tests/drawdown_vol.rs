use ank_common::num_str::U128S;
use ank_risk::RiskAccumulator;

#[test]
fn dd_and_vol() {
    let mut acc = RiskAccumulator::default();
    let wad: u128 = 1_000_000_000_000_000_000u128;

    // 100, 120, 90, 95, 130, 80, 110  (peaks at 120 then 130 → max DD = 50)
    let series = [100u128, 120, 90, 95, 130, 80, 110].map(|x| x * wad);

    for (i, x) in series.iter().enumerate() {
        let ts = i as u64;
        let net_value_e18 = *x;
        let hf_bps = 10_000;

        let _ = acc.update(ts, net_value_e18, hf_bps);
        if i == 2 {
            // peak was 120, now 90 → DD = 30
            assert_eq!(acc.last_drawdown_e18, (120 - 90) as u128 * wad);
        }
    }

    let s = acc.finalize();

    // Max DD from peak 130 down to 80 → 50
    assert!(s.max_drawdown_e18 > U128S(0));
    // Annualized volatility of returns should be > 0 for a varying series
    assert!(s.vol_annual > 0.0);
    // Sharpe should be finite (not NaN/inf) for a varying series
    assert!(s.sharpe.is_finite());
}
