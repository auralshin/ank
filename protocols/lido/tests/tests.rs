use ank_accounting::{Timestamp, TokenId, UserId};
use ank_math::{ray_mul, RAY};
use ank_protocol::{Action, Protocol};
use ank_protocol_lido::{Lido, LidoConfig};
use serde_json::json;

fn cfg_default() -> LidoConfig {
    LidoConfig {
        token_in: TokenId(1),
        token_out: TokenId(2),
        // 1e24 ray ~= 0.001 per tick (0.1%) — large enough to see movement
        reward_rate_ray_per_tick: 1_000_000_000_000_000_000_000_000u128,
    }
}

fn u128_str(v: &serde_json::Value) -> u128 {
    v.as_str().unwrap().parse::<u128>().unwrap()
}

#[test]
fn id_and_initial_market_view() {
    let l = Lido::new(cfg_default());
    assert_eq!(l.id(), "lido");
    let m = l.view_market();
    assert_eq!(m["exchange_rate_ray"].as_str().unwrap(), RAY.to_string());
    assert_eq!(m["total_shares"].as_str().unwrap(), "0");
    assert_eq!(m["token_in"].as_u64().unwrap(), 1);
    assert_eq!(m["token_out"].as_u64().unwrap(), 2);
}

#[test]
fn basic_stake_unstake_and_rate_growth() {
    let mut l = Lido::new(cfg_default());
    let alice = 42 as UserId;

    // Stake 1000 underlying at ER=1.0 → 1000 shares.
    let out_stake = l
        .execute(
            0,
            alice,
            Action::Custom(json!({"kind":"stake","amount":"1000"})),
        )
        .unwrap();
    let minted = *out_stake.delta.0.get(&TokenId(2)).unwrap();
    assert_eq!(minted, 1000);

    // After one tick, ER should strictly increase (linear model).
    let rate = cfg_default().reward_rate_ray_per_tick;
    l.on_tick(1 as Timestamp).unwrap();

    let m1 = l.view_market();
    let er1 = u128_str(&m1["exchange_rate_ray"]);
    assert_eq!(er1, RAY + rate, "linear ER growth per tick");

    // Unstake 400 shares -> amount = 400 * ER / RAY
    let out_unstake = l
        .execute(
            1,
            alice,
            Action::Custom(json!({"kind":"unstake","shares":"400"})),
        )
        .unwrap();
    let got = *out_unstake.delta.0.get(&TokenId(1)).unwrap() as u128;
    let expected = ray_mul(400, er1);
    assert_eq!(got, expected);

    // Remaining shares = 600
    let u2 = l.view_user(alice);
    assert_eq!(u2["shares"].as_str().unwrap(), "600");
}

#[test]
fn linear_growth_over_many_ticks_matches_sum() {
    let mut l = Lido::new(cfg_default());
    let alice = 7 as UserId;

    // Stake to have non-zero position
    l.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"stake","amount":"1000000"})),
    )
    .unwrap();

    let n_ticks = 100u32;
    let rate = cfg_default().reward_rate_ray_per_tick;
    for _ in 0..n_ticks {
        l.on_tick(1).unwrap();
    }

    // Under linear model: ER = RAY + n * rate
    let expected_er = RAY + (rate.saturating_mul(n_ticks as u128));
    let m = l.view_market();
    let er_contract = u128_str(&m["exchange_rate_ray"]);
    assert_eq!(er_contract, expected_er);

    // Underlying equivalent = shares * ER / RAY
    let ustate = l.view_user(alice);
    let shares = u128_str(&ustate["shares"]);
    let eq = u128_str(&ustate["underlying_equiv_units"]);
    assert_eq!(eq, ray_mul(shares, expected_er));
    assert!(eq > 1_000_000, "value should grow after ticks");
}

#[test]
fn multiple_users_proportional_growth() {
    let mut l = Lido::new(cfg_default());
    let a = 1 as UserId;
    let b = 2 as UserId;

    l.execute(
        0,
        a,
        Action::Custom(json!({"kind":"stake","amount":"5000"})),
    )
    .unwrap();
    l.execute(
        0,
        b,
        Action::Custom(json!({"kind":"stake","amount":"15000"})),
    )
    .unwrap();

    let before_a = l.view_user(a);
    let eq_a0 = u128_str(&before_a["underlying_equiv_units"]);
    let before_b = l.view_user(b);
    let eq_b0 = u128_str(&before_b["underlying_equiv_units"]);

    // One tick
    l.on_tick(1).unwrap();

    let after_a = l.view_user(a);
    let eq_a1 = u128_str(&after_a["underlying_equiv_units"]);
    let after_b = l.view_user(b);
    let eq_b1 = u128_str(&after_b["underlying_equiv_units"]);

    // Proportions stay the same
    assert_eq!(eq_a1 * eq_b0, eq_b1 * eq_a0);
}

#[test]
fn historical_replay_stake_then_unstake_user_zero() {
    let mut l = Lido::new(cfg_default());
    let user0 = 0 as UserId;

    l.apply_historical(0, None, json!({"kind":"stake","amount":"1000"}))
        .unwrap();
    l.apply_historical(0, None, json!({"kind":"unstake","shares":"400"}))
        .unwrap();

    let u0 = l.view_user(user0);
    assert_eq!(u0["shares"].as_str().unwrap(), "600");
    let m = l.view_market();
    assert_eq!(m["total_shares"].as_str().unwrap(), "600");
}
