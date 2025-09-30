use ank_accounting::TokenId;
use ank_protocol::Protocol;
use ank_protocol_aave_v3 as aave;

#[test]
fn debug_ray_indices() {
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

    println!("=== BEFORE TICK ===");
    let _ = p.on_tick(1);
    println!("=== AFTER TICK 1 ===");
    let _ = p.on_tick(2);
    println!("=== AFTER TICK 2 ===");
}
