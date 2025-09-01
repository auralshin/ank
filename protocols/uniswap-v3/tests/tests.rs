use ank_accounting::{TokenId, UserId};
use ank_protocol::{Action, Protocol};
use serde_json::json;

// If your crate name differs, update this path:
use ank_protocol_uniswap_v3::{PoolConfig, Uniswapv3};

fn sqrt_floor(x: u128) -> u128 {
    // Helper to compute expected bootstrap shares
    if x == 0 {
        return 0;
    }
    let mut z = (x + 1) / 2;
    let mut y = x;
    while z < y {
        y = z;
        z = (x / z + z) / 2;
    }
    y
}

fn xyk_out(
    reserve_in: u128,
    reserve_out: u128,
    amount_in: u128,
    fee_bps: u16,
) -> (u128, u128, u128) {
    let fee_bps = fee_bps as u128;
    let net = amount_in.saturating_mul(10_000 - fee_bps) / 10_000;
    let x_new = reserve_in.saturating_add(net);
    let k = reserve_in.saturating_mul(reserve_out);
    let y_new = if x_new == 0 { 0 } else { k / x_new };
    let out = reserve_out.saturating_sub(y_new);
    (out, x_new, y_new)
}

#[test]
fn bootstrap_and_proportional_lp() {
    let cfg = PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30, // 0.30%
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 1 as UserId;

    // Bootstrap: 1_000 of token0 and 4_000 of token1 → shares = sqrt(1_000 * 4_000) = 2_000
    uni.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"add_liquidity","token0":1,"token1":2,"amount0":"1000","amount1":"4000"}),
        ),
    )
    .unwrap();

    let m = uni.view_market();
    assert_eq!(m["reserve0"].as_str().unwrap(), "1000");
    assert_eq!(m["reserve1"].as_str().unwrap(), "4000");
    assert_eq!(m["total_shares"].as_str().unwrap(), "2000");
    let u = uni.view_user(alice);
    assert_eq!(u["lp_shares"].as_str().unwrap(), "2000");

    // Proportional add: 500 / 2000 keeps price, shares minted = 2000 * 500 / 1000 = 1000
    uni.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"add_liquidity","token0":1,"token1":2,"amount0":"500","amount1":"2000"}),
        ),
    )
    .unwrap();

    let m = uni.view_market();
    assert_eq!(m["reserve0"].as_str().unwrap(), "1500");
    assert_eq!(m["reserve1"].as_str().unwrap(), "6000");
    assert_eq!(m["total_shares"].as_str().unwrap(), "3000");
    let u = uni.view_user(alice);
    assert_eq!(u["lp_shares"].as_str().unwrap(), "3000");
}

#[test]
fn remove_liquidity_proportional_payout() {
    let cfg = PoolConfig {
        token0: TokenId(10),
        token1: TokenId(20),
        fee_bps: 5, // 0.05%
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 1 as UserId;

    // Bootstrap 10_000 / 10_000
    uni.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"add_liquidity","token0":10,"token1":20,"amount0":"10000","amount1":"10000"})),
    )
    .unwrap();

    // Burn half of the shares
    let m = uni.view_market();
    let total_shares: u128 = m["total_shares"].as_str().unwrap().parse().unwrap();
    let burn = total_shares / 2;
    uni.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"remove_liquidity","shares": burn.to_string()})),
    )
    .unwrap();

    // Reserves halved
    let m = uni.view_market();
    assert_eq!(m["reserve0"].as_str().unwrap(), "5000");
    assert_eq!(m["reserve1"].as_str().unwrap(), "5000");
    // User shares halved
    let u = uni.view_user(alice);
    assert_eq!(
        u["lp_shares"].as_str().unwrap(),
        (total_shares - burn).to_string()
    );
}

#[test]
fn swap_exact_in_0_to_1_with_fee_and_state_update() {
    let cfg = PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30, // 0.30%
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 7 as UserId;

    // Bootstrap: 1000 / 1000 → shares = sqrt(1_000_000) = 1000
    uni.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"add_liquidity","token0":1,"token1":2,"amount0":"1000","amount1":"1000"}),
        ),
    )
    .unwrap();

    // Swap 100 of token0 in
    let m0 = uni.view_market();
    let r0: u128 = m0["reserve0"].as_str().unwrap().parse().unwrap();
    let r1: u128 = m0["reserve1"].as_str().unwrap().parse().unwrap();
    let (expected_out, x_new, y_new) = xyk_out(r0, r1, 100, cfg.fee_bps);
    uni.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"swap_exact_in","token_in":1,"amount_in":"100","min_out":"0"}),
        ),
    )
    .unwrap();

    let m1 = uni.view_market();
    assert_eq!(m1["reserve0"].as_str().unwrap(), x_new.to_string());
    assert_eq!(m1["reserve1"].as_str().unwrap(), y_new.to_string());

    // Should output exactly expected_out of token1
    // We can't directly read wallet from here; checking invariant: k should not increase (fee removed from curve).
    let k0 = r0.saturating_mul(r1);
    let k1 = x_new.saturating_mul(y_new);
    assert!(
        k1 <= k0,
        "Constant product should not increase after fee is taken"
    );
    assert!(expected_out > 0);
}

#[test]
fn swap_exact_in_1_to_0_and_slippage_check() {
    let cfg = PoolConfig {
        token0: TokenId(3),
        token1: TokenId(4),
        fee_bps: 100, // 1.00%
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 42 as UserId;

    uni.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"add_liquidity","token0":3,"token1":4,"amount0":"2000","amount1":"1000"}),
        ),
    )
    .unwrap();

    let m0 = uni.view_market();
    let r0_before: u128 = m0["reserve0"].as_str().unwrap().parse().unwrap();
    let r1_before: u128 = m0["reserve1"].as_str().unwrap().parse().unwrap();
    let k_before = r0_before.saturating_mul(r1_before);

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
    let r0_after: u128 = m1["reserve0"].as_str().unwrap().parse().unwrap();
    let r1_after: u128 = m1["reserve1"].as_str().unwrap().parse().unwrap();
    let k_after = r0_after.saturating_mul(r1_after);

    assert!(
        r1_after > r1_before,
        "token1 reserve should increase after 1->0 swap"
    );
    assert!(
        r0_after < r0_before,
        "token0 reserve should decrease after 1->0 swap"
    );
    assert!(
        k_after <= k_before,
        "k should not increase: k_after={} > k_before={}",
        k_after,
        k_before
    );

    let out_observed = r0_before.saturating_sub(r0_after);
    assert!(out_observed > 0, "swap should output some token0");
}

#[test]
fn wrong_tokens_rejected_for_add_liquidity() {
    let cfg = PoolConfig {
        token0: TokenId(11),
        token1: TokenId(12),
        fee_bps: 25,
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 9 as UserId;

    let res = uni.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"add_liquidity","token0":11,"token1":99,"amount0":"10","amount1":"10"}),
        ),
    );
    assert!(
        res.is_err(),
        "Adding liquidity with wrong token id should error"
    );
}

#[test]
fn apply_historical_replay_changes_pool_without_wallet() {
    let cfg = PoolConfig {
        token0: TokenId(100),
        token1: TokenId(200),
        fee_bps: 50,
    };
    let mut uni = Uniswapv3::new(cfg);

    // Historical: bootstrap by protocol "user 0"
    uni.apply_historical(
        0,
        None,
        json!({"kind":"add_liquidity","token0":100,"token1":200,"amount0":"10000","amount1":"40000"}),
    )
    .unwrap();

    // Historical: swap token0 in
    let m0 = uni.view_market();
    let r0: u128 = m0["reserve0"].as_str().unwrap().parse().unwrap();
    let r1: u128 = m0["reserve1"].as_str().unwrap().parse().unwrap();
    let (out_expected, x_new, y_new) = xyk_out(r0, r1, 1_000, cfg.fee_bps);

    uni.apply_historical(
        1,
        None,
        json!({"kind":"swap_exact_in","token_in":100,"amount_in":"1000","min_out":"0"}),
    )
    .unwrap();

    let m1 = uni.view_market();
    assert_eq!(m1["reserve0"].as_str().unwrap(), x_new.to_string());
    assert_eq!(m1["reserve1"].as_str().unwrap(), y_new.to_string());
    assert!(out_expected > 0);

    // Historical: remove some LP from "user 0" (will succeed if 0 has shares)
    // Burn 10% of total shares
    let ts: u128 = m1["total_shares"].as_str().unwrap().parse().unwrap();
    let burn = ts / 10;
    uni.apply_historical(
        2,
        None,
        json!({"kind":"remove_liquidity","shares": burn.to_string()}),
    )
    .unwrap();

    let m2 = uni.view_market();
    let ts2: u128 = m2["total_shares"].as_str().unwrap().parse().unwrap();
    assert_eq!(ts2, ts - burn, "Total shares should decrease after burn");
}

#[test]
fn bootstrap_shares_match_integer_sqrt() {
    let cfg = PoolConfig {
        token0: TokenId(1),
        token1: TokenId(2),
        fee_bps: 30,
    };
    let mut uni = Uniswapv3::new(cfg);
    let alice = 123 as UserId;

    let a0 = 12_345u128;
    let a1 = 98_765u128;
    let expected = sqrt_floor(a0.saturating_mul(a1));

    uni.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"add_liquidity","token0":1,"token1":2,"amount0":a0.to_string(),"amount1":a1.to_string()})),
    )
    .unwrap();

    let m = uni.view_market();
    assert_eq!(
        m["total_shares"].as_str().unwrap(),
        expected.to_string(),
        "Bootstrap shares should be floor(sqrt(a0*a1))"
    );
}
