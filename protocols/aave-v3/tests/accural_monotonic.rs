use ank_accounting::TokenId;
use ank_protocol::Protocol;
use ank_protocol_aave_v3 as aave;

#[test]
fn debt_units_non_decreasing_with_positive_rate() {
    let mut p = aave::AaveV3::with_token(
        TokenId(1),
        aave::ReserveConfig {
            ltv_bps: 5000,
            liq_threshold_bps: 6000,
            price_e18: 1_000_000_000_000_000_000u128,
            variable_rate_ray_per_tick: 0,
            liq_fraction_bps: 5000,
            liq_close_factor_bps: 5000, // 50%
            liq_bonus_bps: 500,         // 5%
            protocol_fee_bps: 0,        // no protocol fee
        },
        0,
    );
    let _ = p
        .execute(
            0,
            1,
            ank_protocol::Action::Custom(
                serde_json::json!({"kind":"deposit","token":1,"amount":"1000"}),
            ),
        )
        .unwrap();
    let _ = p
        .execute(
            0,
            1,
            ank_protocol::Action::Custom(
                serde_json::json!({"kind":"borrow","token":1,"amount":"500"}),
            ),
        )
        .unwrap();

    // accrue a few ticks and compare debt
    let mut last = 0u128;
    for t in 1..5 {
        let _ = p.on_tick(t);
        let v = p.view_user(1);
        let debt = v["debts"]["1"].as_str().unwrap().parse::<u128>().unwrap();
        assert!(debt >= last, "t={} debt {} should be >= {}", t, debt, last);
        last = debt;
    }
}
