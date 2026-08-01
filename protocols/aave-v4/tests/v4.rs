//! Behavioural tests for the Aave V4 model: shared Hub liquidity, credit
//! lines, risk premiums, dual-stream accrual and target-HF liquidation.

use ank_accounting::{TokenId, UserId};
use ank_math::RAY;
use ank_protocol::Protocol;
use ank_protocol_aave_v4::*;

const WAD: u128 = 1_000_000_000_000_000_000;
const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const ALT: TokenId = TokenId(3);
const ALICE: UserId = 1;
const BOB: UserId = 2;
const LIQUIDATOR: UserId = 9;

/// 0.1% per tick, expressed as a RAY fraction.
const RATE: u128 = RAY / 1_000;

/// Hub with ETH (zero risk), USDC (zero risk) and ALT (200% risk), plus a
/// "main" spoke listing all three.
fn fixture() -> AaveV4 {
    let mut p = AaveV4::new();
    p.add_hub_asset(
        ETH,
        HubAssetConfig {
            price_e18: 3_000 * WAD,
            base_rate_ray_per_tick: RATE,
            collateral_risk_bps: 0,
        },
    )
    .unwrap();
    p.add_hub_asset(
        USDC,
        HubAssetConfig {
            price_e18: WAD,
            base_rate_ray_per_tick: RATE,
            collateral_risk_bps: 0,
        },
    )
    .unwrap();
    p.add_hub_asset(
        ALT,
        HubAssetConfig {
            price_e18: 10 * WAD,
            base_rate_ray_per_tick: RATE,
            collateral_risk_bps: 20_000, // 200%
        },
    )
    .unwrap();

    p.add_spoke("main", LiquidationConfig::default());
    for tok in [ETH, USDC, ALT] {
        p.add_spoke_reserve(
            "main",
            tok,
            SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: 8_500,
                credit_line_e18: 1_000_000 * WAD,
            },
        )
        .unwrap();
    }
    p
}

/// Deep Hub liquidity from an unrelated depositor, so borrow tests exercise the
/// gate under test rather than running the Hub dry.
fn funded() -> AaveV4 {
    let mut p = fixture();
    p.supply("main", 99, USDC, 10_000_000 * WAD).unwrap();
    p.supply("main", 99, ETH, 10_000 * WAD).unwrap();
    p
}

// -------------------------------------------------------------- shared liquidity

#[test]
fn liquidity_supplied_through_one_spoke_is_borrowable_from_another() {
    // This is the point of the Hub: capital is not siloed per market.
    let mut p = fixture();
    p.add_spoke("isolated", LiquidationConfig::default());
    p.add_spoke_reserve(
        "isolated",
        ETH,
        SpokeReserveConfig {
            ltv_bps: 5_000,
            liq_threshold_bps: 6_000,
            credit_line_e18: 100 * WAD,
        },
    )
    .unwrap();

    p.supply("main", ALICE, ETH, 100 * WAD).unwrap();
    assert_eq!(p.available_liquidity_e18(ETH), 100 * WAD);

    // Bob collateralises in the isolated spoke and draws Alice's liquidity.
    p.supply("isolated", BOB, ETH, 50 * WAD).unwrap();
    p.borrow("isolated", BOB, ETH, 10 * WAD).unwrap();

    assert_eq!(p.available_liquidity_e18(ETH), 140 * WAD);
}

#[test]
fn the_hub_cannot_lend_more_than_was_supplied() {
    let mut p = fixture();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap();
    // LTV would allow more, but the Hub only holds 10.
    let err = p
        .borrow("main", ALICE, ETH, 20 * WAD)
        .unwrap_err()
        .to_string();
    assert!(err.contains("available"), "got: {err}");
}

#[test]
fn a_spoke_cannot_draw_past_its_credit_line() {
    let mut p = fixture();
    p.add_spoke("capped", LiquidationConfig::default());
    p.add_spoke_reserve(
        "capped",
        ETH,
        SpokeReserveConfig {
            ltv_bps: 8_000,
            liq_threshold_bps: 8_500,
            credit_line_e18: 5 * WAD, // tight credit line
        },
    )
    .unwrap();

    p.supply("main", ALICE, ETH, 1_000 * WAD).unwrap();
    p.supply("capped", BOB, ETH, 100 * WAD).unwrap();

    p.borrow("capped", BOB, ETH, 4 * WAD).unwrap();
    let err = p
        .borrow("capped", BOB, ETH, 2 * WAD)
        .unwrap_err()
        .to_string();
    assert!(err.contains("credit line"), "got: {err}");

    // The same borrow succeeds through a spoke with a larger line.
    p.supply("main", BOB, ETH, 100 * WAD).unwrap();
    assert!(p.borrow("main", BOB, ETH, 2 * WAD).is_ok());
}

// ------------------------------------------------------------------ risk premium

#[test]
fn pristine_collateral_carries_no_premium() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap();
    p.borrow("main", ALICE, ETH, WAD).unwrap();
    let v = p.view_user(ALICE);
    assert_eq!(v["spokes"]["main"]["risk_premium_bps"], 0);
}

#[test]
fn risky_collateral_carries_that_assets_premium() {
    let mut p = fixture();
    p.supply("main", ALICE, ALT, 1_000 * WAD).unwrap();
    let v = p.view_user(ALICE);
    assert_eq!(v["spokes"]["main"]["risk_premium_bps"], 20_000);
}

#[test]
fn a_mixed_basket_is_weighted_by_value_not_by_count() {
    // $30,000 of ETH at 0% and $10,000 of ALT at 200%
    // => 20000 * 10000/40000 = 5000 bps.
    let mut p = fixture();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap(); // $30,000
    p.supply("main", ALICE, ALT, 1_000 * WAD).unwrap(); // $10,000
    let v = p.view_user(ALICE);
    assert_eq!(v["spokes"]["main"]["risk_premium_bps"], 5_000);
}

#[test]
fn a_price_move_reprices_risk_on_the_next_risk_increasing_action() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap();
    p.supply("main", ALICE, ALT, 1_000 * WAD).unwrap();
    assert_eq!(
        p.view_user(ALICE)["spokes"]["main"]["risk_premium_bps"],
        5_000
    );

    // ALT triples in value, so the basket gets riskier.
    p.set_price(ALT, 30 * WAD).unwrap();
    p.borrow("main", ALICE, ETH, WAD).unwrap(); // borrow refreshes
    let rp = p.view_user(ALICE)["spokes"]["main"]["risk_premium_bps"]
        .as_u64()
        .unwrap();
    assert_eq!(rp, 10_000, "30k ETH @0% + 30k ALT @200% => 100%");
}

#[test]
fn repaying_does_not_refresh_the_premium_but_borrowing_does() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 20 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 1_000 * WAD).unwrap();
    assert_eq!(p.view_user(ALICE)["spokes"]["main"]["risk_premium_bps"], 0);

    // Add risky collateral; premium is refreshed by the supply itself.
    p.supply("main", ALICE, ALT, 6_000 * WAD).unwrap();
    let after_supply = p.view_user(ALICE)["spokes"]["main"]["risk_premium_bps"]
        .as_u64()
        .unwrap();
    assert!(after_supply > 0);

    // Repay: risk-reducing, so the premium is deliberately left alone.
    p.set_price(ALT, WAD).unwrap(); // would lower the premium if refreshed
    p.repay("main", ALICE, USDC, 100 * WAD).unwrap();
    assert_eq!(
        p.view_user(ALICE)["spokes"]["main"]["risk_premium_bps"]
            .as_u64()
            .unwrap(),
        after_supply,
        "repay must not recompute the premium"
    );
}

#[test]
fn the_spoke_premium_is_the_debt_weighted_mean_of_its_users() {
    let mut p = funded();
    // Alice: clean collateral, $2000 debt.
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 2_000 * WAD).unwrap();
    // Bob: all-risky collateral, $2000 debt.
    p.supply("main", BOB, ALT, 1_000 * WAD).unwrap();
    p.borrow("main", BOB, USDC, 2_000 * WAD).unwrap();

    // Equal debt, premiums 0 and 20000 => 10000.
    assert_eq!(p.spoke_risk_premium_bps("main"), 10_000);
}

// ------------------------------------------------------------- dual-stream accrual

#[test]
fn base_debt_accrues_and_clean_collateral_owes_no_premium() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 100 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 1_000 * WAD).unwrap();

    for t in 0..10 {
        p.on_tick(t).unwrap();
    }

    let v = p.view_user(ALICE);
    let base: u128 = v["spokes"]["main"]["base_debt"]["2"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let premium: u128 = v["spokes"]["main"]["premium_debt"]
        .get("2")
        .and_then(|x| x.as_str())
        .map(|s| s.parse().unwrap())
        .unwrap_or(0);
    assert!(base > 1_000 * WAD, "base debt should grow");
    assert_eq!(premium, 0, "zero-risk collateral owes no premium");
}

#[test]
fn risky_collateral_accrues_premium_on_top_of_the_same_base_rate() {
    let mut p = funded();
    // Alice: clean collateral. Bob: risky collateral. Same debt, same rate.
    p.supply("main", ALICE, ETH, 100 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 1_000 * WAD).unwrap();
    p.supply("main", BOB, ALT, 30_000 * WAD).unwrap();
    p.borrow("main", BOB, USDC, 1_000 * WAD).unwrap();

    for t in 0..20 {
        p.on_tick(t).unwrap();
    }

    let a = p.debt_value_e18("main", ALICE);
    let b = p.debt_value_e18("main", BOB);
    assert!(b > a, "200% premium must cost more: alice {a}, bob {b}");

    // Premium accrues at RP × the base interest, so with RP = 200% the premium
    // stream should be about twice the base interest.
    let base_interest = a - 1_000 * WAD;
    let v = p.view_user(BOB);
    let premium: u128 = v["spokes"]["main"]["premium_debt"]["2"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let ratio = (premium * 100) / base_interest.max(1);
    assert!(
        (190..=210).contains(&ratio),
        "premium/base should be ~2x, got {ratio}%"
    );
}

#[test]
fn premium_debt_is_settled_before_principal() {
    let mut p = funded();
    p.supply("main", ALICE, ALT, 30_000 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 1_000 * WAD).unwrap();
    for t in 0..20 {
        p.on_tick(t).unwrap();
    }

    let v = p.view_user(ALICE);
    let premium_before: u128 = v["spokes"]["main"]["premium_debt"]["2"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(premium_before > 0);

    // Repay exactly the premium; principal should be untouched.
    p.repay("main", ALICE, USDC, premium_before).unwrap();
    let v = p.view_user(ALICE);
    let premium_after: u128 = v["spokes"]["main"]["premium_debt"]["2"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(premium_after, 0, "premium clears first");
}

// -------------------------------------------------------------------- lending gates

#[test]
fn borrowing_beyond_ltv_is_refused() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, WAD).unwrap(); // $3000, 80% LTV => $2400
    let err = p
        .borrow("main", ALICE, USDC, 2_500 * WAD)
        .unwrap_err()
        .to_string();
    assert!(err.contains("LTV"), "got: {err}");
    assert!(p.borrow("main", ALICE, USDC, 2_000 * WAD).is_ok());
}

#[test]
fn a_withdrawal_that_would_break_the_health_factor_is_refused_and_reverted() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 20_000 * WAD).unwrap();

    let before = p.collateral_value_e18("main", ALICE);
    assert!(p.withdraw("main", ALICE, ETH, 9 * WAD).is_err());
    assert_eq!(
        p.collateral_value_e18("main", ALICE),
        before,
        "a refused withdrawal must leave the position untouched"
    );
}

#[test]
fn no_debt_means_an_infinite_health_factor() {
    let mut p = fixture();
    p.supply("main", ALICE, ETH, WAD).unwrap();
    assert_eq!(p.health_factor_bps("main", ALICE), INFINITE_HF_BPS);
}

// --------------------------------------------------------------------- liquidation

#[test]
fn a_healthy_position_cannot_be_liquidated() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 1_000 * WAD).unwrap();
    let err = p
        .liquidate("main", LIQUIDATOR, ALICE, USDC, ETH, u128::MAX)
        .unwrap_err()
        .to_string();
    assert!(err.contains("healthy"), "got: {err}");
}

#[test]
fn the_bonus_widens_as_the_health_factor_falls() {
    let p = fixture();
    let at_1 = p.liquidation_bonus_bps("main", 10_000);
    let mid = p.liquidation_bonus_bps("main", 9_800);
    let at_max = p.liquidation_bonus_bps("main", 9_500);
    let below = p.liquidation_bonus_bps("main", 8_000);

    assert!(at_1 < mid, "bonus should grow as HF drops: {at_1} -> {mid}");
    assert!(mid < at_max, "{mid} -> {at_max}");
    assert_eq!(at_max, 11_000, "max bonus at the configured HF");
    assert_eq!(below, 11_000, "and stays capped below it");
    assert_eq!(at_1, 10_500, "floor is half of the 1000bps max");
}

#[test]
fn liquidation_repays_toward_the_target_health_factor() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap(); // $30,000
    p.borrow("main", ALICE, USDC, 24_000 * WAD).unwrap();

    // Crash ETH so HF drops below 1, but keep collateral/debt above the
    // liquidation bonus — past that point seizing at a bonus lowers HF instead
    // of raising it (see `AaveV4::liquidate`).
    p.set_price(ETH, 2_760 * WAD).unwrap();
    let hf_before = p.health_factor_bps("main", ALICE);
    assert!(hf_before < 10_000, "expected unhealthy, got {hf_before}");

    let (_d, repaid, seized) = p
        .liquidate("main", LIQUIDATOR, ALICE, USDC, ETH, u128::MAX)
        .unwrap();
    assert!(repaid > 0 && seized > 0);

    let hf_after = p.health_factor_bps("main", ALICE);
    assert!(
        hf_after > hf_before,
        "liquidation must improve health: {hf_before} -> {hf_after}"
    );
}

#[test]
fn a_liquidator_cannot_seize_more_collateral_than_exists() {
    let mut p = funded();
    p.supply("main", ALICE, ETH, 10 * WAD).unwrap();
    p.borrow("main", ALICE, USDC, 24_000 * WAD).unwrap();
    p.set_price(ETH, 1_000 * WAD).unwrap(); // deeply underwater

    let (_d, _repaid, seized) = p
        .liquidate("main", LIQUIDATOR, ALICE, USDC, ETH, u128::MAX)
        .unwrap();
    assert!(
        seized <= 10 * WAD,
        "seized {seized} exceeds posted collateral"
    );
}

// ------------------------------------------------------------------ config guards

#[test]
fn collateral_risk_is_bounded() {
    let mut p = AaveV4::new();
    let err = p
        .add_hub_asset(
            ETH,
            HubAssetConfig {
                price_e18: WAD,
                base_rate_ray_per_tick: RAY,
                collateral_risk_bps: MAX_COLLATERAL_RISK_BPS + 1,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("exceeds max"), "got: {err}");
}

#[test]
fn a_spoke_cannot_list_an_asset_the_hub_does_not_hold() {
    let mut p = fixture();
    p.add_spoke("s2", LiquidationConfig::default());
    assert!(p
        .add_spoke_reserve(
            "s2",
            TokenId(99),
            SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: 8_500,
                credit_line_e18: WAD,
            },
        )
        .is_err());
}

#[test]
fn supplying_to_an_unlisted_spoke_asset_is_refused() {
    let mut p = fixture();
    p.add_spoke("empty", LiquidationConfig::default());
    assert!(p.supply("empty", ALICE, ETH, WAD).is_err());
}

// ------------------------------------------------------------------- json surface

#[test]
fn the_json_action_surface_drives_a_full_position() {
    use ank_protocol::Action;
    use serde_json::json;

    let mut p = AaveV4::new();
    p.apply_historical(
        0,
        None,
        json!([
            {"kind":"add_hub_asset","token":1,"price_e18":"3000000000000000000000",
             "base_rate_ray_per_tick":"1000000000000000000000000","collateral_risk_bps":0},
            {"kind":"add_hub_asset","token":2,"price_e18":"1000000000000000000",
             "base_rate_ray_per_tick":"1000000000000000000000000","collateral_risk_bps":0},
            {"kind":"add_spoke","spoke":"main"},
            {"kind":"add_spoke_reserve","spoke":"main","token":1,"ltv_bps":8000,
             "liq_threshold_bps":8500,"credit_line_e18":"1000000000000000000000000"},
            {"kind":"add_spoke_reserve","spoke":"main","token":2,"ltv_bps":8000,
             "liq_threshold_bps":8500,"credit_line_e18":"1000000000000000000000000"}
        ]),
    )
    .unwrap();

    // Someone has to supply the USDC that Alice will borrow.
    p.execute(
        0,
        99,
        Action::Custom(
            json!({"kind":"supply","spoke":"main","token":2,"amount":"100000000000000000000000"}),
        ),
    )
    .unwrap();

    p.execute(
        0,
        ALICE,
        Action::Custom(
            json!({"kind":"supply","spoke":"main","token":1,"amount":"10000000000000000000"}),
        ),
    )
    .unwrap();
    let out = p
        .execute(
            0,
            ALICE,
            Action::Custom(
                json!({"kind":"borrow","spoke":"main","token":2,"amount":"1000000000000000000000"}),
            ),
        )
        .unwrap();

    // Borrow credits the wallet.
    assert_eq!(out.delta.0.get(&USDC), Some(&(1_000 * WAD as i128)));
    assert!(p.health_factor_bps("main", ALICE) > 10_000);

    let mkt = p.view_market();
    assert_eq!(
        mkt["hub"]["2"]["total_drawn_e18"],
        (1_000 * WAD).to_string()
    );
    assert_eq!(
        mkt["spokes"]["main"]["reserves"]["2"]["drawn_e18"],
        (1_000 * WAD).to_string()
    );
}
