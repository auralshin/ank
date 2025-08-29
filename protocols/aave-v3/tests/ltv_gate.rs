use ank_accounting::TokenId;
use ank_protocol::Protocol;
use ank_protocol_aave_v3 as aave;

#[test]
fn borrow_above_ltv_fails() {
    let mut p = aave::AaveV3::with_token(
        TokenId(1),
        aave::ReserveConfig {
            ltv_bps: 5000,
            liq_threshold_bps: 6000,
            price_e18: 1_000_000_000_000_000_000u128,
            variable_rate_ray_per_tick: 0,
            liq_fraction_bps: 5000,
        },
    );
    // deposit 1000
    let _ = p
        .execute(
            0,
            1,
            ank_protocol::Action::Custom(
                serde_json::json!({"kind":"deposit","token":1,"amount":"1000"}),
            ),
        )
        .unwrap();
    // try to borrow 600 (> LTV 50% of 1000 = 500)
    let err = p
        .execute(
            0,
            1,
            ank_protocol::Action::Custom(
                serde_json::json!({"kind":"borrow","token":1,"amount":"600"}),
            ),
        )
        .unwrap_err();
    assert!(err.to_string().contains("exceeds LTV"));
}
