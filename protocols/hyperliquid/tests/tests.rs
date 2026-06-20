use ank_accounting::{TokenId, UserId};
use ank_math::WAD;
use ank_protocol::{Action, Protocol};
use ank_protocol_hyperliquid::{HyperConfig, Hyperliquid};
use serde_json::json;

#[test]
fn test_basic_deposit_withdraw() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500, // 5%
            liq_fee_bps: 50,       // 0.5%
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId;

    // Test deposit
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["margin_e18"].as_str().unwrap(),
        "1000000000000000000000"
    );
    assert_eq!(alice_view["pos_base_e18"].as_str().unwrap(), "0");

    // Test partial withdraw
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"withdraw","amount_e18":"500000000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["margin_e18"].as_str().unwrap(),
        "500000000000000000000"
    );

    // Test withdraw more than available should fail
    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"withdraw","amount_e18":"600000000000000000000"})),
    );
    assert!(result.is_err());
}

#[test]
fn test_market_orders_and_position_tracking() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,      // 0.05%
            maint_margin_bps: 500, // 5%
            liq_fee_bps: 50,       // 0.5%
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId;

    // Deposit margin
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();

    // Test long position
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"500000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "500000000000000000"
    );
    assert_eq!(
        alice_view["entry_price_e18"].as_str().unwrap(),
        "3000000000000000000000"
    );

    // Test increasing long position
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"300000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "800000000000000000"
    );

    // Test reducing position
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-200000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "600000000000000000"
    );

    // Test flipping to short
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-1000000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "-400000000000000000"
    );
    assert_eq!(
        alice_view["entry_price_e18"].as_str().unwrap(),
        "3000000000000000000000"
    );
}

#[test]
fn test_close_position() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500,
            liq_fee_bps: 50,
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId;

    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();

    // Open position
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"500000000000000000"})),
    )
    .unwrap();

    // Partial close
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"close","size_e18":"200000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "300000000000000000"
    );

    // Full close (size larger than remaining)
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"close","size_e18":"500000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(alice_view["pos_base_e18"].as_str().unwrap(), "0");
}

#[test]
fn test_funding_mechanism() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500,
            liq_fee_bps: 50,
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId; // Long
    let bob = 2 as UserId; // Short

    // Setup positions
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();

    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"500000000000000000"})),
    )
    .unwrap();
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-500000000000000000"})),
    )
    .unwrap();

    // Set positive funding rate (longs pay shorts)
    hl.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"set_funding","funding_rate_ray_per_tick":"1000000000000000000000000"}),
        ),
    )
    .unwrap();

    let alice_before = hl.view_user(alice);
    let bob_before = hl.view_user(bob);

    // Tick to apply funding
    hl.on_tick(1).unwrap();

    let alice_after = hl.view_user(alice);
    let bob_after = hl.view_user(bob);

    // Alice (long) should have less margin, Bob (short) should have more
    let alice_margin_before: u128 = alice_before["margin_e18"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let alice_margin_after: u128 = alice_after["margin_e18"].as_str().unwrap().parse().unwrap();
    let bob_margin_before: u128 = bob_before["margin_e18"].as_str().unwrap().parse().unwrap();
    let bob_margin_after: u128 = bob_after["margin_e18"].as_str().unwrap().parse().unwrap();

    assert!(
        alice_margin_after < alice_margin_before,
        "Long should pay funding"
    );
    assert!(
        bob_margin_after > bob_margin_before,
        "Short should receive funding"
    );

    // Test negative funding rate (shorts pay, longs receive)
    hl.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"set_funding","funding_rate_ray_per_tick":"-1000000000000000000000000"}),
        ),
    )
    .unwrap();

    let alice_before2 = hl.view_user(alice);
    hl.on_tick(2).unwrap();
    let alice_after2 = hl.view_user(alice);

    let a2_before: u128 = alice_before2["margin_e18"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let a2_after: u128 = alice_after2["margin_e18"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        a2_after > a2_before,
        "Long should receive when funding is negative"
    );

    // Test zero funding rate
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_funding","funding_rate_ray_per_tick":"0"})),
    )
    .unwrap();

    let alice_before = hl.view_user(alice);
    let bob_before = hl.view_user(bob);

    hl.on_tick(3).unwrap();

    let alice_after = hl.view_user(alice);
    let bob_after = hl.view_user(bob);

    let alice_margin_before: u128 = alice_before["margin_e18"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let alice_margin_after: u128 = alice_after["margin_e18"].as_str().unwrap().parse().unwrap();
    let bob_margin_before: u128 = bob_before["margin_e18"].as_str().unwrap().parse().unwrap();
    let bob_margin_after: u128 = bob_after["margin_e18"].as_str().unwrap().parse().unwrap();

    // With zero funding, margins should not change due to funding
    assert_eq!(
        alice_margin_after, alice_margin_before,
        "No funding should be applied"
    );
    assert_eq!(
        bob_margin_after, bob_margin_before,
        "No funding should be applied"
    );
}

#[test]
fn test_liquidation_edge_cases() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500, // 5%
            liq_fee_bps: 50,       // 0.5%
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId;
    let bob = 2 as UserId;

    // Setup positions
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"deposit","amount_e18":"200000000000000000000"})), // More margin
    )
    .unwrap();

    // Bob opens short position
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-300000000000000000"})),
    )
    .unwrap();

    // Liquidation attempt when not eligible
    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"liquidate","target":2})),
    );
    assert!(
        result.is_err(),
        "Liquidation should fail when position is healthy"
    );

    // Move price up slightly - Bob should still be safe
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_price","price_e18":"3300000000000000000000"})),
    )
    .unwrap();

    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"liquidate","target":2})),
    );
    assert!(result.is_err(), "Should still be safe at 3300");

    // Push price much higher to make Bob liquidatable
    // At 4000: Loss = (4000-3000)*0.3 = 300, Margin = 200-300 = -100
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_price","price_e18":"4000000000000000000000"})),
    )
    .unwrap();

    // Now liquidation should succeed
    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"liquidate","target":2})),
    );
    assert!(
        result.is_ok(),
        "Liquidation should succeed when heavily underwater"
    );

    // Verify position is closed
    let bob_view = hl.view_user(bob);
    assert_eq!(bob_view["pos_base_e18"].as_str().unwrap(), "0");

    // Test liquidation of non-existent user
    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"liquidate","target":999})),
    );
    assert!(
        result.is_err(),
        "Should fail to liquidate non-existent user"
    );
}

#[test]
fn test_extreme_price_movements_and_overflow_protection() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500,
            liq_fee_bps: 50,
        },
        1_000u128 * WAD, // Start at 1000
    );

    let alice = 1 as UserId;
    let bob = 2 as UserId;

    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();

    // Open positions
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"1000000000000000000"})),
    )
    .unwrap();
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-1000000000000000000"})),
    )
    .unwrap();

    // Extreme price increase
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_price","price_e18":"100000000000000000000000"})), // 100k
    )
    .unwrap();

    // Alice long unchanged size, Bob should be liquidatable
    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "1000000000000000000"
    );

    // Liquidate Bob
    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"liquidate","target":2})),
    );
    assert!(
        result.is_ok(),
        "Should be able to liquidate at extreme price"
    );

    // Extreme price decrease
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_price","price_e18":"1000000000000000000"})), // price = 1
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "1000000000000000000"
    );
}

#[test]
fn test_parameter_changes() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500,
            liq_fee_bps: 50,
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId;

    // Fee change
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_fees","taker_fee_bps":10})),
    )
    .unwrap();

    // Maintenance margin change
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_maint","maint_margin_bps":1000})), // 10%
    )
    .unwrap();

    // Open position and ensure requirement positive
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();

    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"500000000000000000"})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    let maint_required: u128 = alice_view["maint_required_e18"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        maint_required > 0,
        "Maintenance requirement should be positive"
    );
}

#[test]
fn test_reduce_only_orders() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500,
            liq_fee_bps: 50,
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId;

    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000000000000000000000"})),
    )
    .unwrap();

    // Open long position
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"500000000000000000"})),
    )
    .unwrap();

    // Reduce-only order that reduces position
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-200000000000000000","reduce_only":true})),
    )
    .unwrap();

    let alice_view = hl.view_user(alice);
    assert_eq!(
        alice_view["pos_base_e18"].as_str().unwrap(),
        "300000000000000000"
    );

    // Reduce-only order that would increase position should be rejected
    let result = hl.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"market_order","base_delta_e18":"200000000000000000","reduce_only":true}),
        ),
    );
    assert!(
        result.is_err(),
        "Reduce-only order should reject increasing position size"
    );

    // Crossing reduce-only order should close to flat (no flip)
    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-1000000000000000000","reduce_only":true})),
    );
    assert!(result.is_ok());
    let alice_view = hl.view_user(alice);
    assert_eq!(alice_view["pos_base_e18"].as_str().unwrap(), "0");
}

#[test]
fn test_insufficient_margin_scenarios() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500, // 5%
            liq_fee_bps: 50,
        },
        3_000u128 * WAD,
    );

    let alice = 1 as UserId;

    // Small deposit
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"50000000000000000000"})), // 50
    )
    .unwrap();

    // Try to open big position (likely fails due to maintenance check)
    let result = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"1000000000000000000"})), // 1.0
    );

    if result.is_ok() {
        let alice_view = hl.view_user(alice);
        let margin_ratio: u32 = alice_view["margin_ratio_bps"].as_u64().unwrap() as u32;
        assert!(margin_ratio > 0, "Should have positive margin ratio");
    } else {
        // Rejected for insufficient post-trade margin: the order must have left
        // no position behind, otherwise the failure was not atomic.
        let alice_view = hl.view_user(alice);
        assert_eq!(
            alice_view["pos_base_e18"].as_str().unwrap(),
            "0",
            "a rejected order must not open a position"
        );
    }

    // Withdrawal that would violate margin requirements should fail if a position exists
    if hl.view_user(alice)["pos_base_e18"].as_str().unwrap() != "0" {
        let result = hl.execute(
            0,
            alice,
            Action::Custom(json!({"kind":"withdraw","amount_e18":"40000000000000000000"})),
        );
        assert!(
            result.is_err(),
            "Should not be able to withdraw and violate margin requirements"
        );
    }
}

#[test]
fn end_to_end_long_short_funding_liquidation() {
    let mut hl = Hyperliquid::new(
        HyperConfig {
            token_quote: TokenId(1),
            taker_fee_bps: 5,
            maint_margin_bps: 500, // 5%
            liq_fee_bps: 50,       // 0.5%
        },
        3_000u128 * WAD, // price = 3000
    );

    let alice = 1 as UserId;
    let bob = 2 as UserId;

    // deposits
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000_000000000000000000"})),
    )
    .unwrap();
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"deposit","amount_e18":"1000_000000000000000000"})),
    )
    .unwrap();

    // open long(0.5) and short(0.5)
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"500_000000000000000"})),
    )
    .unwrap();
    hl.execute(
        0,
        bob,
        Action::Custom(json!({"kind":"market_order","base_delta_e18":"-500_000000000000000"})),
    )
    .unwrap();

    // set positive funding (longs pay shorts), tick
    hl.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"set_funding","funding_rate_ray_per_tick":"1000000000000000"}),
        ),
    )
    .unwrap();
    let m_before = hl.view_user(alice);
    hl.on_tick(1).unwrap();
    let m_after = hl.view_user(alice);
    assert!(m_after["margin_e18"].as_str().unwrap() < m_before["margin_e18"].as_str().unwrap());

    // price jumps -> short becomes under-maintained, liquidate bob
    hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"set_price","price_e18":"10000000000000000000000"})), // 10000
    )
    .unwrap();

    let res = hl.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"liquidate","target":2})),
    );
    assert!(res.is_ok(), "Expected liquidation to succeed at 10k price");

    let bob_view = hl.view_user(bob);
    assert_eq!(bob_view["pos_base_e18"].as_str().unwrap(), "0");
}
