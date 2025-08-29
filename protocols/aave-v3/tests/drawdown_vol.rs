use ank_risk::RiskAccumulator;

#[test]
fn dd_and_vol() {
    let mut acc = RiskAccumulator::default();
    let series =
        [100, 120, 90, 95, 130, 80, 110].map(|x| (x as u128) * 1_000_000_000_000_000_000u128);
    for (i, x) in series.iter().enumerate() {
        let _ = acc.update(*x, 10_000);
        if i == 2 {
            assert_eq!(
                acc.last_drawdown_e18,
                (120 - 90) as u128 * 1_000_000_000_000_000_000u128
            );
        }
    }
    let s = acc.finalize();
    assert!(s.max_drawdown_e18 > 0);
    assert!(s.vol_e18 > 0.0);
}
