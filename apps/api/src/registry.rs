use ank_accounting::{Timestamp, TokenId};
use ank_engine::{FeesConfig, GasPricePolicy, OnShortfall};
use ank_market::Market;
use ank_protocol::Protocol;
use ank_protocol_uniswap_v3 as uni;
use indexmap::IndexMap;
use serde_json::json;

pub fn build_fees_config() -> FeesConfig {
    FeesConfig {
        gas_token: TokenId(1), // ETH
        price: GasPricePolicy::FixedGwei(20),
        on_shortfall: OnShortfall::RejectTx,
    }
}

/// Default Uniswap V3 pool used when a caller does not specify one.
pub fn default_uni_pool() -> uni::PoolConfig {
    uni::PoolConfig {
        token0: TokenId(1), // WETH
        token1: TokenId(6), // USDC
        fee_bps: 30,        // 0.30%
        tick_spacing: 60,   // Standard for 0.30% pools
    }
}

/// Build the protocol registry.
///
/// The market itself is described declaratively by [`Market::aave_v3_default`];
/// see `ank-market` to build a different one.
///
/// `uni_pool` overrides the Uniswap V3 pool parameters; pass `None` for the
/// default 0.30% WETH/USDC pool. Callers that expose a pool fee tier to users
/// must pass it here — the pool's swap fee comes from this config and nowhere
/// else.
pub fn build_registry(uni_pool: Option<uni::PoolConfig>) -> IndexMap<String, Box<dyn Protocol>> {
    let mut protocols = Market::aave_v3_default()
        .build()
        .expect("the default market is statically valid")
        .into_protocols();

    // The request may name token ids the declarative market does not know, so
    // an explicit pool is constructed directly and replaces the default.
    if let Some(cfg) = uni_pool {
        protocols.insert("uniswap-v3".into(), Box::new(build_pool(cfg)));
    }

    protocols
}

/// A pool seeded with the same bootstrap liquidity as the default market.
fn build_pool(cfg: uni::PoolConfig) -> uni::Uniswapv3 {
    let (token0, token1) = (cfg.token0.0, cfg.token1.0);
    let mut pool = uni::Uniswapv3::new(cfg);
    pool.apply_historical(
        0 as Timestamp,
        None,
        json!({
          "kind": "add_liquidity",
          "token0": token0,
          "token1": token1,
          "amount0": "100000000000000000000",
          "amount1": "180000000000000000000"
        }),
    )
    .expect("bootstrap Uniswap liquidity");
    pool
}
