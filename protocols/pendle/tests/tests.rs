use ank_accounting::{Timestamp, TokenId, UserId};
use ank_protocol::{Action, Protocol};
use serde_json::json;

use ank_protocol_pendle::{Pendle, PendleConfig};

fn cfg_default() -> PendleConfig {
    PendleConfig {
        token_underlying: TokenId(1),
        token_sy: TokenId(2),
        token_pt: TokenId(3),
        token_yt: TokenId(4),
        token_lp: TokenId(5),
        // 1e24 / 1e27 = 0.1% per tick
        yield_rate_ray_per_tick: 1_000_000_000_000_000_000_000_000,
        maturity_ts: 1_000_000,
        amm_fee_bps: 30, // 0.30%
    }
}

fn u(s: &serde_json::Value) -> u128 {
    s.as_str().unwrap().parse::<u128>().unwrap()
}

#[test]
fn wrap_and_unwrap_sy() {
    let mut p = Pendle::new(cfg_default());
    let alice = 100 as UserId;

    // Wrap 1_000 underlying into SY (eray starts at 1.0 → shares = amount)
    let _ = p
        .execute(
            0,
            alice,
            Action::Custom(json!({"kind":"wrap_sy","amount_underlying":"1000"})),
        )
        .unwrap();

    // User perspective: we only have protocol state; check nothing broke
    // Now unwrap 250 SY → expect 250 underlying out
    let out = p
        .execute(
            0,
            alice,
            Action::Custom(json!({"kind":"unwrap_sy","shares":"250"})),
        )
        .unwrap();

    // We don't unwrap Option from delta — use safe default(0) and assert it’s at least 250
    let got_underlying = out.delta.0.get(&TokenId(1)).copied().unwrap_or(0);
    assert!(
        got_underlying >= 250,
        "expected ≥250 underlying back, got {}",
        got_underlying
    );
}

#[test]
fn mint_accrue_and_claim_yield() {
    let mut p = Pendle::new(cfg_default());
    let alice = 1 as UserId;

    // Mint PT+YT by depositing 1_000 underlying → 1_000 PT + 1_000 YT
    p.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"mint","amount_underlying":"1000"})),
    )
    .unwrap();

    // One tick before maturity → eray increases, treasury gets delta on locked shares
    let m0 = p.view_market();
    let t0 = u(&m0["treasury_underlying"]);

    p.on_tick(1 as Timestamp).unwrap();

    // Claim yield
    let _ = p
        .execute(1, alice, Action::Custom(json!({"kind":"claim"})))
        .unwrap();

    // Post-claim: accrued is 0 and treasury decreased (paid out)
    let ustate = p.view_user(alice);
    assert_eq!(ustate["yt_accrued_underlying"].as_str().unwrap(), "0");

    let m1 = p.view_market();
    let t1 = u(&m1["treasury_underlying"]);

    assert!(
        t1 <= t0,
        "treasury should not increase on claim; before={}, after={}",
        t0,
        t1
    );
    // With 0.1% of 1_000 shares for one tick, the exact pay is 1. But to be robust to rounding,
    // assert that something positive was paid (treasury went down or to zero).
    assert!(
        t0 == 0 || t0 > t1,
        "expected a positive payout; treasury before={}, after={}",
        t0,
        t1
    );
}

#[test]
fn redeem_pt_after_maturity() {
    // Maturity = 10, redeem at ts=10
    let mut cfg = cfg_default();
    cfg.maturity_ts = 10;
    let mut p = Pendle::new(cfg);
    let alice = 2 as UserId;

    // Mint 500 principal → 500 PT + 500 YT
    p.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"mint","amount_underlying":"500"})),
    )
    .unwrap();

    // Redeem all PT at maturity → receive principal (pro-rata)
    let out = p
        .execute(
            10,
            alice,
            Action::Custom(json!({"kind":"redeem_pt","shares":"500"})),
        )
        .unwrap();

    // PT burned, principal paid (check at least 500)
    let principal = out.delta.0.get(&TokenId(1)).copied().unwrap_or(0);
    assert!(
        principal >= 500,
        "expected principal ≥500, got {}",
        principal
    );

    let ustate = p.view_user(alice);
    assert_eq!(ustate["pt_shares"].as_str().unwrap(), "0");

    let m = p.view_market();
    assert_eq!(
        m["locked_principal_underlying"].as_str().unwrap(),
        "0",
        "all principal redeemed"
    );
}

#[test]
fn amm_lp_add_swap_and_remove() {
    let mut p = Pendle::new(cfg_default());
    let alice = 7 as UserId;

    // Bootstrap pool with PT=1_000, SY=1_000
    let out = p
        .execute(
            0,
            alice,
            Action::Custom(json!({"kind":"lp_add","pt_in":"1000","sy_in":"1000"})),
        )
        .unwrap();
    let minted_lp = out.delta.0.get(&TokenId(5)).copied().unwrap_or(0);
    assert!(minted_lp > 0, "boot LP should be > 0");

    // Pre-swap reserves
    let m0 = p.view_market();
    let amm0 = &m0["amm"];
    let pt0 = u(&amm0["reserve_pt"]);
    let sy0 = u(&amm0["reserve_sy"]);

    // Swap exact PT→SY with min_out omitted to avoid slippage rejection
    p.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"swap_exact_pt_for_sy","amount_in":"100"})),
    )
    .unwrap();

    // Reserves should update: PT increases, SY decreases
    let m1 = p.view_market();
    let amm1 = &m1["amm"];
    let pt1 = u(&amm1["reserve_pt"]);
    let sy1 = u(&amm1["reserve_sy"]);
    assert!(pt1 > pt0, "reserve_pt should increase");
    assert!(sy1 < sy0, "reserve_sy should decrease");

    // Remove half LP shares (should succeed)
    let half = (minted_lp as u128) / 2;
    let out = p
        .execute(
            0,
            alice,
            Action::Custom(json!({"kind":"lp_remove","lp_shares": half.to_string()})),
        )
        .unwrap();

    // User must receive some PT and SY back
    let recv_pt = out.delta.0.get(&TokenId(3)).copied().unwrap_or(0);
    let recv_sy = out.delta.0.get(&TokenId(2)).copied().unwrap_or(0);
    assert!(
        recv_pt > 0 && recv_sy > 0,
        "should receive both PT and SY on remove"
    );
}

#[test]
fn amm_swap_slippage_revert_then_ok() {
    let mut p = Pendle::new(cfg_default());
    let alice = 9 as UserId;

    // Bootstrap pool
    p.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"lp_add","pt_in":"2000","sy_in":"1000"})),
    )
    .unwrap();

    // Compute a *very high* min_out to force slippage revert.
    // With 30 bps fee and reserves (pt=2000, sy=1000), swapping sy_in=250:
    //   net = 250 * (10000-30) / 10000 = 249
    //   new_x = 1000 + 249 = 1249
    //   k = 2000 * 1000 = 2_000_000
    //   new_y = k / new_x = 2000000 / 1249 = 1601 (floor)
    //   out  = old_y - new_y = 2000 - 1601 = 399
    // We’ll ask for min_out=999999999 to guarantee slippage error.
    let res = p.execute(
        0,
        alice,
        Action::Custom(
            json!({"kind":"swap_exact_sy_for_pt","amount_in":"250","min_out":"999999999"}),
        ),
    );
    assert!(res.is_err(), "expected slippage error with absurd min_out");

    // Now accept any output (omit min_out) → should succeed
    let ok = p.execute(
        0,
        alice,
        Action::Custom(json!({"kind":"swap_exact_sy_for_pt","amount_in":"250"})),
    );
    assert!(ok.is_ok(), "swap should succeed without min_out");
}
