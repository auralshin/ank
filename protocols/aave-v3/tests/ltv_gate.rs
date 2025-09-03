use ank_accounting::TokenId;
use ank_protocol::Protocol;
use ank_protocol_aave_v3 as aave;

#[test]
fn borrow_above_ltv_fails() {
    let mut p = aave::AaveV3::with_token(
        TokenId(1),
        aave::ReserveConfig {
            ltv_bps: 8000,
            liq_threshold_bps: 8250,
            price_e18: 1_000_000_000_000_000_000u128,
            variable_rate_ray_per_tick: 1_000_000_000_000_000_000_000u128, // 1e-6
            liq_fraction_bps: 5000,
            liq_close_factor_bps: 5000,
            liq_bonus_bps: 500,
            protocol_fee_bps: 0,
        },
        0,
    );

    // deposit 1000
    p.execute(
        0,
        1,
        ank_protocol::Action::Custom(
            serde_json::json!({"kind":"deposit","token":1,"amount":"1000"}),
        ),
    )
    .unwrap();

    // borrow 900 > 80% of 1000 (=800) -> should fail
    let err = p
        .execute(
            0,
            1,
            ank_protocol::Action::Custom(
                serde_json::json!({"kind":"borrow","token":1,"amount":"900"}),
            ),
        )
        .unwrap_err();

    assert!(err.to_string().contains("exceeds LTV"));
}
