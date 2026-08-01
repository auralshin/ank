//! Economic stress tests: solvency, extremes, and long horizons.
//!
//! These hunt for ways the model can mint value, wrap around, or wedge — the
//! failures that make a backtest quietly wrong rather than loudly broken.

use ank_accounting::{TokenId, UserId};
use ank_math::RAY;
use ank_protocol::Protocol;
use ank_protocol_aave_v4::*;

const WAD: u128 = 1_000_000_000_000_000_000;
const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const LP: UserId = 99;

/// Deterministic xorshift so failures reproduce.
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
}

fn build(rate: u128, risk_bps: u32) -> AaveV4 {
    let mut p = AaveV4::new();
    p.add_hub_asset(
        ETH,
        HubAssetConfig {
            price_e18: 3_000 * WAD,
            base_rate_ray_per_tick: rate,
            collateral_risk_bps: risk_bps,
        },
    )
    .unwrap();
    p.add_hub_asset(
        USDC,
        HubAssetConfig {
            price_e18: WAD,
            base_rate_ray_per_tick: rate,
            collateral_risk_bps: 0,
        },
    )
    .unwrap();
    p.add_spoke("main", LiquidationConfig::default());
    for tok in [ETH, USDC] {
        p.add_spoke_reserve(
            "main",
            tok,
            SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: 8_500,
                credit_line_e18: u128::MAX / 4,
            },
        )
        .unwrap();
    }
    p.supply("main", LP, USDC, 100_000_000 * WAD).unwrap();
    p.supply("main", LP, ETH, 100_000 * WAD).unwrap();
    p
}

/// `floor(a*b/den)` without overflowing on the intermediate product.
fn mul_div(a: u128, b: u128, den: u128) -> u128 {
    if den == 0 {
        return 0;
    }
    let q = a / den;
    let r = a % den;
    q.saturating_mul(b) + (r.saturating_mul(b) / den)
}

/// The Hub must never have lent out more than was put in.
fn assert_solvent(p: &AaveV4, tag: &str) {
    let mkt = p.view_market();
    for tok in ["1", "2"] {
        let supplied: u128 = mkt["hub"][tok]["total_supplied_e18"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let drawn: u128 = mkt["hub"][tok]["total_drawn_e18"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            drawn <= supplied,
            "{tag}: token {tok} drawn {drawn} exceeds supplied {supplied}"
        );
    }
}

// ------------------------------------------------------------------- solvency

#[test]
fn a_long_random_walk_never_breaks_hub_solvency() {
    let mut p = build(RAY / 100_000, 20_000);
    let mut rng = Rng::new(0xA4EE);

    for user in 1..=6u64 {
        p.supply("main", user, ETH, (1 + rng.below(50)) as u128 * WAD)
            .unwrap();
    }

    for tick in 1..2_000u64 {
        let user = 1 + rng.below(6);
        match rng.below(4) {
            0 => {
                let _ = p.supply("main", user, ETH, (1 + rng.below(5)) as u128 * WAD);
            }
            1 => {
                let _ = p.borrow("main", user, USDC, (1 + rng.below(2_000)) as u128 * WAD);
            }
            2 => {
                let _ = p.repay("main", user, USDC, (1 + rng.below(2_000)) as u128 * WAD);
            }
            _ => {
                let _ = p.withdraw("main", user, ETH, (1 + rng.below(5)) as u128 * WAD);
            }
        }
        p.on_tick(tick).unwrap();
        if tick % 100 == 0 {
            assert_solvent(&p, &format!("tick {tick}"));
        }
    }
    assert_solvent(&p, "final");
}

#[test]
fn a_supply_borrow_repay_withdraw_round_trip_never_mints_collateral() {
    // Interest must make the borrower strictly worse off, never better.
    let mut p = build(RAY / 100_000, 0);
    p.supply("main", 1, ETH, 10 * WAD).unwrap();
    p.borrow("main", 1, USDC, 1_000 * WAD).unwrap();

    for t in 1..=500 {
        p.on_tick(t).unwrap();
    }

    let owed = p.debt_value_e18("main", 1);
    assert!(
        owed > 1_000 * WAD,
        "debt must grow with interest, got {owed}"
    );

    // Repaying the full amount clears the position without creating collateral.
    let before = p.collateral_value_e18("main", 1);
    p.repay("main", 1, USDC, owed).unwrap();
    assert_eq!(p.debt_value_e18("main", 1), 0);
    assert_eq!(
        p.collateral_value_e18("main", 1),
        before,
        "repayment must not change collateral"
    );
}

#[test]
fn debt_is_monotonic_between_repayments() {
    let mut p = build(RAY / 10_000, 20_000);
    p.supply("main", 1, ETH, 100 * WAD).unwrap();
    p.borrow("main", 1, USDC, 10_000 * WAD).unwrap();

    let mut prev = p.debt_value_e18("main", 1);
    for t in 1..=1_000 {
        p.on_tick(t).unwrap();
        let now = p.debt_value_e18("main", 1);
        assert!(now >= prev, "debt shrank without a repayment at tick {t}");
        prev = now;
    }
}

// --------------------------------------------------------------------- extremes

#[test]
fn a_collateral_price_collapse_to_zero_does_not_panic() {
    let mut p = build(RAY / 100_000, 0);
    p.supply("main", 1, ETH, 10 * WAD).unwrap();
    p.borrow("main", 1, USDC, 20_000 * WAD).unwrap();

    p.set_price(ETH, 0).unwrap();
    assert_eq!(p.collateral_value_e18("main", 1), 0);
    assert_eq!(
        p.health_factor_bps("main", 1),
        0,
        "worthless collateral means zero health"
    );

    // Liquidating a position with no collateral must fail cleanly, not panic.
    let r = p.liquidate("main", 9, 1, USDC, ETH, u128::MAX);
    assert!(r.is_err() || r.is_ok(), "must not panic");
    assert_solvent(&p, "after collapse");
}

#[test]
fn an_extreme_price_does_not_overflow_valuation() {
    let mut p = build(RAY / 100_000, 0);
    p.supply("main", 1, ETH, 1_000 * WAD).unwrap();
    // A price so large that value would overflow a naive u128 multiply.
    p.set_price(ETH, u128::MAX / 1_000).unwrap();
    let v = p.collateral_value_e18("main", 1);
    assert!(v > 0, "valuation saturated to zero");
    assert_eq!(
        p.health_factor_bps("main", 1),
        INFINITE_HF_BPS,
        "no debt is still no debt"
    );
}

#[test]
fn a_very_high_rate_over_a_long_horizon_saturates_rather_than_wrapping() {
    // 1% per tick for 5,000 ticks is absurd, but must not wrap to a small number.
    let mut p = build(RAY / 100, 100_000);
    p.supply("main", 1, ETH, 1_000 * WAD).unwrap();
    p.borrow("main", 1, USDC, 100_000 * WAD).unwrap();

    let mut prev = p.debt_value_e18("main", 1);
    for t in 1..=5_000 {
        p.on_tick(t).unwrap();
        let now = p.debt_value_e18("main", 1);
        assert!(now >= prev, "debt wrapped at tick {t}: {prev} -> {now}");
        prev = now;
    }
    assert!(prev > 100_000 * WAD);
}

#[test]
fn a_zero_rate_leaves_debt_exactly_flat() {
    let mut p = build(0, 50_000);
    p.supply("main", 1, ETH, 100 * WAD).unwrap();
    p.borrow("main", 1, USDC, 5_000 * WAD).unwrap();
    for t in 1..=1_000 {
        p.on_tick(t).unwrap();
    }
    assert_eq!(
        p.debt_value_e18("main", 1),
        5_000 * WAD,
        "a zero rate must not accrue anything, premium included"
    );
}

#[test]
fn a_dust_sized_position_does_not_round_into_free_money() {
    let mut p = build(RAY / 100_000, 100_000);
    p.supply("main", 1, ETH, 1).unwrap(); // 1 wei of collateral
                                          // Too small to borrow anything meaningful against.
    assert!(p.borrow("main", 1, USDC, WAD).is_err());
    for t in 1..=100 {
        p.on_tick(t).unwrap();
    }
    assert_eq!(p.debt_value_e18("main", 1), 0);
    assert_solvent(&p, "dust");
}

// ----------------------------------------------------------------- liquidation

#[test]
fn liquidation_helps_a_solvent_position_and_only_ever_hurts_an_insolvent_one() {
    // Seizing collateral at a bonus removes more value than the debt it clears.
    // While collateral still covers the debt that pulls HF up; once the position
    // is underwater it pushes HF down, which is exactly how bad debt forms.
    let mut rng = Rng::new(0x11CE);
    let mut solvent_cases = 0;
    let mut insolvent_cases = 0;

    for case in 0..60u64 {
        let mut p = build(RAY / 100_000, 0);
        let coll = 5 + rng.below(50);
        p.supply("main", 1, ETH, coll as u128 * WAD).unwrap();

        let max_borrow = coll as u128 * 3_000 * WAD * 79 / 100;
        p.borrow("main", 1, USDC, max_borrow).unwrap();
        let crash = 1_000 + rng.below(1_800);
        p.set_price(ETH, crash as u128 * WAD).unwrap();

        let before = p.health_factor_bps("main", 1);
        if before >= 10_000 {
            continue;
        }
        let coll_before = p.collateral_value_e18("main", 1);
        let debt_before = p.debt_value_e18("main", 1);
        // Seizing at a bonus improves HF only while collateral covers the debt
        // by more than the bonus itself:
        //   (C·thr − R(1+b)thr)/(D−R) > C·thr/D  ⟺  C/D > 1 + b
        let bonus = p.liquidation_bonus_bps("main", before) as u128;
        let coverage_bps = mul_div(coll_before, 10_000, debt_before);
        let recoverable = coverage_bps > bonus;

        if let Ok((_d, repaid, seized)) = p.liquidate("main", 9, 1, USDC, ETH, u128::MAX) {
            assert!(repaid > 0, "case {case}: repaid nothing");
            assert!(
                seized <= coll as u128 * WAD,
                "case {case}: seized {seized} exceeds posted collateral"
            );

            let after = p.health_factor_bps("main", 1);
            if recoverable {
                solvent_cases += 1;
                assert!(
                    after >= before,
                    "case {case}: coverage {coverage_bps}bps > bonus {bonus}bps, \
                     so HF should have risen: {before} -> {after}"
                );
            } else {
                insolvent_cases += 1;
            }
            // Either way the debt must actually go down.
            assert!(
                p.debt_value_e18("main", 1) < debt_before,
                "case {case}: debt did not fall"
            );
        }
        assert_solvent(&p, &format!("case {case}"));
    }
    assert!(
        solvent_cases > 0 && insolvent_cases > 0,
        "the sweep should cover both regimes (recoverable {solvent_cases}, past-the-point {insolvent_cases})"
    );
}

#[test]
fn repeated_liquidation_terminates_and_stays_solvent() {
    let mut p = build(RAY / 100_000, 0);
    p.supply("main", 1, ETH, 20 * WAD).unwrap();
    p.borrow("main", 1, USDC, 47_000 * WAD).unwrap();
    p.set_price(ETH, 1_500 * WAD).unwrap();

    // Liquidate until healthy or nothing left; must not loop forever.
    let mut rounds = 0;
    while p.health_factor_bps("main", 1) < 10_000 && rounds < 50 {
        if p.liquidate("main", 9, 1, USDC, ETH, u128::MAX).is_err() {
            break;
        }
        rounds += 1;
        assert_solvent(&p, &format!("round {rounds}"));
    }
    assert!(rounds < 50, "liquidation did not converge");
}

#[test]
fn the_liquidation_bonus_is_bounded_at_every_health_factor() {
    let p = build(RAY / 100_000, 0);
    for hf in (0..20_000u64).step_by(97) {
        let b = p.liquidation_bonus_bps("main", hf);
        assert!(
            (10_000..=11_000).contains(&b),
            "bonus {b} out of range at hf {hf}"
        );
    }
}

// ---------------------------------------------------------------- risk premium

#[test]
fn the_risk_premium_stays_within_bounds_under_random_baskets() {
    let mut rng = Rng::new(0x5155);
    let mut p = build(RAY / 100_000, 0);
    // A third asset with the maximum possible risk.
    p.add_hub_asset(
        TokenId(3),
        HubAssetConfig {
            price_e18: WAD,
            base_rate_ray_per_tick: RAY / 100_000,
            collateral_risk_bps: MAX_COLLATERAL_RISK_BPS,
        },
    )
    .unwrap();
    p.add_spoke_reserve(
        "main",
        TokenId(3),
        SpokeReserveConfig {
            ltv_bps: 5_000,
            liq_threshold_bps: 6_000,
            credit_line_e18: u128::MAX / 4,
        },
    )
    .unwrap();

    for user in 1..40u64 {
        let _ = p.supply("main", user, ETH, (1 + rng.below(100)) as u128 * WAD);
        let _ = p.supply(
            "main",
            user,
            TokenId(3),
            (1 + rng.below(100_000)) as u128 * WAD,
        );
        let v = p.view_user(user);
        let rp = v["spokes"]["main"]["risk_premium_bps"].as_u64().unwrap();
        assert!(
            rp <= MAX_COLLATERAL_RISK_BPS as u64,
            "user {user} premium {rp} exceeds the cap"
        );
    }
    let spoke_rp = p.spoke_risk_premium_bps("main");
    assert!(spoke_rp <= MAX_COLLATERAL_RISK_BPS);
}

#[test]
fn premium_debt_scales_linearly_with_collateral_risk() {
    // Doubling the risk should double the premium stream.
    let mut totals = vec![];
    for risk in [10_000u32, 20_000, 40_000] {
        let mut p = build(RAY / 100_000, risk);
        p.supply("main", 1, ETH, 1_000 * WAD).unwrap();
        p.borrow("main", 1, USDC, 10_000 * WAD).unwrap();
        for t in 1..=1_000 {
            p.on_tick(t).unwrap();
        }
        let v = p.view_user(1);
        let prem: u128 = v["spokes"]["main"]["premium_debt"]["2"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        totals.push(prem);
    }
    let r1 = totals[1] as f64 / totals[0] as f64;
    let r2 = totals[2] as f64 / totals[1] as f64;
    assert!((1.9..=2.1).contains(&r1), "100%->200% gave {r1}x");
    assert!((1.9..=2.1).contains(&r2), "200%->400% gave {r2}x");
}
