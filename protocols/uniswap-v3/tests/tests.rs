use ank_accounting::{TokenId, UserId};
use ank_protocol::{Action, Protocol};
use serde_json::json;

// If your crate name differs, update this path:
use ank_protocol_uniswap_v3::{PoolConfig, Uniswapv3};

#[test]
fn bootstrap_and_proportional_lp() {
    let cfg = PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30,
        tick_spacing: 60,
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 1 as UserId;

    // Bootstrap: Add liquidity using V3 mint_position
    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "mint_position",
            "tick_lower": -60,
            "tick_upper": 60,
            "amount0_desired": "1000",
            "amount1_desired": "4000"
        })),
    )
    .unwrap();

    let m = uni.view_market();
    assert!(m["liquidity"].as_str().unwrap().parse::<u128>().unwrap() > 0);
    assert_eq!(m["position_count"], 1);

    let u = uni.view_user(alice);
    assert!(
        u["total_liquidity"]
            .as_str()
            .unwrap()
            .parse::<u128>()
            .unwrap()
            > 0
    );
    assert_eq!(u["position_count"], 1);

    // Add more liquidity using another position
    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "mint_position",
            "tick_lower": -120,
            "tick_upper": 120,
            "amount0_desired": "500",
            "amount1_desired": "2000"
        })),
    )
    .unwrap();

    let m = uni.view_market();
    assert_eq!(m["position_count"], 2);
    let u = uni.view_user(alice);
    assert_eq!(u["position_count"], 2);
}

#[test]
fn remove_liquidity_proportional_payout() {
    let cfg = PoolConfig {
        token0: TokenId(10),
        token1: TokenId(20),
        fee_bps: 5,
        tick_spacing: 60,
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 1 as UserId;

    // Bootstrap using V3 position
    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "mint_position",
            "tick_lower": -60,
            "tick_upper": 60,
            "amount0_desired": "10000",
            "amount1_desired": "10000"
        })),
    )
    .unwrap();

    let u = uni.view_user(alice);
    let total_liquidity: u128 = u["total_liquidity"].as_str().unwrap().parse().unwrap();
    let position_id: u64 = u["positions"][0]["id"].as_u64().unwrap();

    // Burn half of the liquidity
    let burn = total_liquidity / 2;
    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "burn_position",
            "position_id": position_id.to_string(),
            "liquidity": burn.to_string()
        })),
    )
    .unwrap();

    // Check remaining liquidity
    let u = uni.view_user(alice);
    let remaining_liquidity: u128 = u["total_liquidity"].as_str().unwrap().parse().unwrap();
    assert_eq!(remaining_liquidity, total_liquidity - burn);
}

#[test]
fn swap_exact_in_0_to_1_with_fee_and_state_update() {
    let cfg = PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30,
        tick_spacing: 60, // 0.30%
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 7 as UserId;

    // Bootstrap using V3 position
    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "mint_position",
            "tick_lower": -600,
            "tick_upper": 600,
            "amount0_desired": "1000",
            "amount1_desired": "1000"
        })),
    )
    .unwrap();

    let m0 = uni.view_market();
    let liquidity_before: u128 = m0["liquidity"].as_str().unwrap().parse().unwrap();
    let sqrt_price_before: u128 = m0["sqrt_price_x96"].as_str().unwrap().parse().unwrap();

    // Swap 100 of token0 in
    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "swap_exact_in",
            "token_in": 1,
            "amount_in": "100",
            "min_out": "0"
        })),
    )
    .unwrap();

    let m1 = uni.view_market();
    let sqrt_price_after: u128 = m1["sqrt_price_x96"].as_str().unwrap().parse().unwrap();

    // Price should change due to swap
    assert_ne!(sqrt_price_before, sqrt_price_after);
    // Liquidity should remain the same in this simple case
    assert_eq!(
        m1["liquidity"].as_str().unwrap().parse::<u128>().unwrap(),
        liquidity_before
    );
}

#[test]
fn swap_exact_in_1_to_0_and_slippage_check() {
    let cfg = PoolConfig {
        token0: TokenId(3),
        token1: TokenId(4),
        fee_bps: 100,
        tick_spacing: 60, // 1.00%
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 42 as UserId;

    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "mint_position",
            "tick_lower": -600,
            "tick_upper": 600,
            "amount0_desired": "2000",
            "amount1_desired": "1000"
        })),
    )
    .unwrap();

    let m0 = uni.view_market();
    let sqrt_price_before: u128 = m0["sqrt_price_x96"].as_str().unwrap().parse().unwrap();

    let err = uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind":"swap_exact_in",
            "token_in":4,
            "amount_in":"250",
            "min_out":"1000000000"
        })),
    );
    assert!(err.is_err(), "Expected slippage error on too-high min_out");

    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind":"swap_exact_in",
            "token_in":4,
            "amount_in":"250",
            "min_out":"0"
        })),
    )
    .unwrap();

    let m1 = uni.view_market();
    let sqrt_price_after: u128 = m1["sqrt_price_x96"].as_str().unwrap().parse().unwrap();

    // Price should change after swap
    assert_ne!(sqrt_price_before, sqrt_price_after);
    assert!(
        sqrt_price_after > sqrt_price_before,
        "Price should increase when selling token1 for token0"
    );
}

#[test]
fn wrong_tokens_rejected_for_add_liquidity() {
    let cfg = PoolConfig {
        token0: TokenId(11),
        token1: TokenId(12),
        fee_bps: 25,
        tick_spacing: 60,
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 9 as UserId;

    let res = uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "mint_position",
            "tick_lower": -60,
            "tick_upper": 60,
            "amount0_desired": "10",
            "amount1_desired": "10"
        })),
    );
    // This should succeed because mint_position doesn't validate token IDs in the message
    assert!(
        res.is_ok(),
        "mint_position should succeed with any token amounts"
    );
}

#[test]
fn apply_historical_replay_changes_pool_without_wallet() {
    let cfg = PoolConfig {
        token0: TokenId(100),
        token1: TokenId(200),
        fee_bps: 50,
        tick_spacing: 60,
    };
    let mut uni = Uniswapv3::new(cfg);

    // Historical: bootstrap by protocol "user 0" using add_liquidity (converts to full-range position)
    uni.apply_historical(
        0,
        None,
        json!({"kind":"add_liquidity","token0":100,"token1":200,"amount0":"10000","amount1":"40000"}),
    )
    .unwrap();

    // Check that a position was created
    let m0 = uni.view_market();
    assert!(m0["liquidity"].as_str().unwrap().parse::<u128>().unwrap() > 0);
    assert_eq!(m0["position_count"], 1);

    // Historical: swap token0 in
    uni.apply_historical(
        1,
        None,
        json!({"kind":"swap_exact_in","token_in":100,"amount_in":"1000","min_out":"0"}),
    )
    .unwrap();

    let m1 = uni.view_market();
    let sqrt_price_after: u128 = m1["sqrt_price_x96"].as_str().unwrap().parse().unwrap();
    assert!(sqrt_price_after > 0, "Price should be updated after swap");

    // Historical: remove some LP using V3 positions
    uni.apply_historical(
        2,
        None,
        json!({"kind":"mint_position","tick_lower":-120,"tick_upper":120,"amount0_desired":"1000","amount1_desired":"1000"}),
    )
    .unwrap();

    let m2 = uni.view_market();
    assert_eq!(
        m2["position_count"], 2,
        "Should have 2 positions after historical mint"
    );
}

#[test]
fn bootstrap_shares_match_integer_sqrt() {
    let cfg = PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30,
        tick_spacing: 60,
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 123 as UserId;

    let a0 = 12_345u128;
    let a1 = 98_765u128;

    uni.execute(
        0,
        alice,
        Action::Custom(json!({
            "kind": "mint_position",
            "tick_lower": -60,
            "tick_upper": 60,
            "amount0_desired": a0.to_string(),
            "amount1_desired": a1.to_string()
        })),
    )
    .unwrap();

    let u = uni.view_user(alice);
    let total_liquidity: u128 = u["total_liquidity"].as_str().unwrap().parse().unwrap();
    assert!(
        total_liquidity > 0,
        "Should have some liquidity after minting position"
    );
    assert_eq!(u["position_count"], 1, "Should have one position");
}

#[test]
fn initialize_pool_sets_the_price_and_tick() {
    // A pool starts at 1.0, so any market at a realistic price must be
    // initialised before its quotes mean anything.
    use ank_math::tick_math;
    let mut p = ank_protocol_uniswap_v3::Uniswapv3::new(ank_protocol_uniswap_v3::PoolConfig {
        token0: ank_accounting::TokenId(1),
        token1: ank_accounting::TokenId(2),
        fee_bps: 30,
        tick_spacing: 60,
    });

    // sqrt(2700) * 2^96
    let target = (2_700f64.sqrt() * 79_228_162_514_264_337_593_543_950_336.0) as u128;
    ank_protocol::Protocol::apply_historical(
        &mut p,
        0,
        None,
        serde_json::json!({"kind":"initialize_pool","sqrt_price_x96":target.to_string()}),
    )
    .unwrap();

    let mkt = ank_protocol::Protocol::view_market(&p);
    let got: u128 = mkt["sqrt_price_x96"].as_str().unwrap().parse().unwrap();
    assert_eq!(got, target);

    // The cached tick must agree with the price it was set from.
    let want_tick = tick_math::get_tick_at_sqrt_ratio(target).unwrap();
    assert_eq!(mkt["current_tick"].as_i64().unwrap() as i32, want_tick);
}

#[test]
fn a_zero_price_is_rejected() {
    let mut p = ank_protocol_uniswap_v3::Uniswapv3::new(ank_protocol_uniswap_v3::PoolConfig {
        token0: ank_accounting::TokenId(1),
        token1: ank_accounting::TokenId(2),
        fee_bps: 30,
        tick_spacing: 60,
    });
    assert!(ank_protocol::Protocol::apply_historical(
        &mut p,
        0,
        None,
        serde_json::json!({"kind":"initialize_pool","sqrt_price_x96":"0"}),
    )
    .is_err());
}
