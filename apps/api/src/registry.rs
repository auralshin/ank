use ank_accounting::{Timestamp, TokenId};
use ank_engine::{FeesConfig, GasPricePolicy, OnShortfall};
use ank_protocol::Protocol;
use ank_protocol_aave_v3 as aave;
use ank_protocol_lido as lido;
use ank_protocol_uniswap_v3 as uni;
use indexmap::IndexMap;
use serde_json::json;

pub fn build_fees_config() -> FeesConfig {
    FeesConfig {
        gas_token: TokenId(1),                // ETH
        price: GasPricePolicy::FixedGwei(20), // 20 gwei
        on_shortfall: OnShortfall::RejectTx,
    }
}

pub fn build_registry() -> IndexMap<String, Box<dyn Protocol>> {
    let mut r: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    let now = 0 as Timestamp;

    let eth_cfg = aave::ReserveConfig {
        ltv_bps: 8000,
        liq_threshold_bps: 8250,
        price_e18: 3_000_000_000_000_000_000u128, // ~$3000
        variable_rate_ray_per_tick: 1_000_000_000_000_000_000u128, // tiny per-tick growth
        liq_fraction_bps: 5000,
        liq_close_factor_bps: 5000,
        liq_bonus_bps: 500,
        protocol_fee_bps: 0,
    };
    let mut aave_v3 = aave::AaveV3::with_token(TokenId(1), eth_cfg, now);

    // wstETH(102)
    let wsteth_cfg = aave::ReserveConfig {
        ltv_bps: 8000,
        liq_threshold_bps: 8250,
        price_e18: 3_000_000_000_000_000_000u128, // align initial price to ETH for demo
        variable_rate_ray_per_tick: 1_000_000_000_000_000_000u128,
        liq_fraction_bps: 5000,
        liq_close_factor_bps: 5000,
        liq_bonus_bps: 500,
        protocol_fee_bps: 0,
    };
    aave_v3.add_token(TokenId(102), wsteth_cfg, now);

    r.insert("aave-v3".to_string(), Box::new(aave_v3));

    // -------- LIDO (stake ETH -> wstETH) --------
    let lido_cfg = lido::LidoConfig {
        token_in: TokenId(1),    // ETH in
        token_out: TokenId(102), // wstETH out (non-rebasing shares)
        // Very small additive per-tick reward; tune as you like
        reward_rate_ray_per_tick: 1_000_000_000_000_000_000u128, // 1e18
    };
    r.insert("lido".into(), Box::new(lido::Lido::new(lido_cfg)));

    let uni_cfg = uni::PoolConfig {
        token0: TokenId(1), // WETH
        token1: TokenId(6), // USDC
        fee_bps: 30,        // 0.30%
        tick_spacing: 60,   // Standard for 0.30% pools
    };
    let mut univ3 = uni::Uniswapv3::new(uni_cfg);

    univ3
        .apply_historical(
            now,
            None,
            json!({
              "kind": "add_liquidity",
              "token0": 1,
              "token1": 6,
              "amount0": "100000000000000000000",
              "amount1": "180000000000000000000"
            }),
        )
        .expect("bootstrap Uniswap liquidity");

    r.insert("uniswap-v3".into(), Box::new(univ3));

    r
}
