//! Integration tests for the declarative market builder, driving the real
//! protocol implementations through [`Protocol`].

use ank_accounting::TokenId;
use ank_market::{Asset, Market, Pool, Reserve, Spoke, Staking, WAD};
use ank_protocol::Action;
use serde_json::json;

const LENDER: u64 = 1;
const BORROWER: u64 = 2;

/// A two-asset market with one V4 spoke that can borrow USDC.
fn v4_market() -> Market {
    Market::new()
        .asset("WETH", Asset::new(3_000 * WAD).risk_bps(0))
        .asset("USDC", Asset::new(WAD).risk_bps(0))
        .aave_v4(|a| {
            a.spoke(
                "core",
                Spoke::new()
                    .ltv_bps(8_000)
                    .liq_threshold_bps(8_500)
                    .credit_line("USDC", 1_000_000 * WAD),
            )
        })
}

fn err(market: Market) -> String {
    market
        .build()
        .err()
        .expect("build should have failed")
        .to_string()
}

// ------------------------------------------------------------------ happy path

#[test]
fn v4_market_is_registered_and_queryable() {
    let market = v4_market().build().expect("valid market");

    assert!(market.protocol("aave-v4").is_some());
    assert_eq!(market.protocol("aave-v4").unwrap().id(), "aave-v4");

    let weth = market.token("WETH").unwrap();
    let usdc = market.token("USDC").unwrap();
    let view = market.protocol("aave-v4").unwrap().view_market();

    assert_eq!(
        view["hub"][weth.0.to_string()]["price_e18"],
        json!((3_000 * WAD).to_string())
    );
    // Every hub asset is listed on the spoke, but only USDC has a credit line,
    // so WETH is collateral-only.
    let reserves = &view["spokes"]["core"]["reserves"];
    assert_eq!(
        reserves[usdc.0.to_string()]["credit_line_e18"],
        json!((1_000_000 * WAD).to_string())
    );
    assert_eq!(reserves[weth.0.to_string()]["credit_line_e18"], json!("0"));
    assert_eq!(reserves[weth.0.to_string()]["ltv_bps"], json!(8_000));
    assert_eq!(
        reserves[weth.0.to_string()]["liq_threshold_bps"],
        json!(8_500)
    );
}

#[test]
fn v3_market_is_registered_and_queryable() {
    let mut market = Market::new()
        .asset("WETH", Asset::new(3_000 * WAD))
        .asset("USDC", Asset::new(WAD))
        .aave_v3(|a| {
            a.reserve("WETH", Reserve::new().ltv_bps(8_000))
                .reserve("USDC", Reserve::new().ltv_bps(9_000))
        })
        .build()
        .expect("valid market");

    let weth = market.token("WETH").unwrap();
    let usdc = market.token("USDC").unwrap();
    let aave = market.protocol_mut("aave-v3").expect("aave-v3 registered");
    assert_eq!(aave.id(), "aave-v3");

    aave.execute(
        0,
        BORROWER,
        Action::Custom(
            json!({ "kind": "deposit", "token": weth.0, "amount": (10 * WAD).to_string() }),
        ),
    )
    .expect("deposit");
    let out = aave
        .execute(
            0,
            BORROWER,
            Action::Custom(
                json!({ "kind": "borrow", "token": usdc.0, "amount": (1_000 * WAD).to_string() }),
            ),
        )
        .expect("borrow");

    assert_eq!(out.delta.0.get(&usdc).copied(), Some((1_000 * WAD) as i128));
    let user = aave.view_user(BORROWER);
    assert_eq!(
        user["deposits"][weth.0.to_string()],
        json!((10 * WAD).to_string())
    );
    assert_eq!(
        user["debts"][usdc.0.to_string()],
        json!((1_000 * WAD).to_string())
    );
}

// ------------------------------------------------------------------ validation

#[test]
fn unknown_asset_in_spoke_credit_line_is_rejected() {
    let msg =
        err(v4_market().aave_v4(|a| a.spoke("isolated", Spoke::new().credit_line("DAI", WAD))));
    assert!(msg.contains("\"DAI\""), "{msg}");
    assert!(msg.contains("\"isolated\""), "{msg}");
}

#[test]
fn unknown_asset_in_v3_reserve_is_rejected() {
    let msg = err(Market::new()
        .asset("WETH", Asset::new(3_000 * WAD))
        .aave_v3(|a| a.reserve("DAI", Reserve::new())));
    assert!(msg.contains("\"DAI\""), "{msg}");
    assert!(msg.contains("aave-v3"), "{msg}");
}

#[test]
fn unknown_asset_in_hub_listing_is_rejected() {
    let msg = err(v4_market().aave_v4(|a| a.hub_asset("DAI")));
    assert!(msg.contains("\"DAI\""), "{msg}");
    assert!(msg.contains("hub"), "{msg}");
}

#[test]
fn unknown_asset_in_pool_is_rejected() {
    let msg = err(v4_market().uniswap_v3("WETH", "DAI", Pool::new()));
    assert!(msg.contains("\"DAI\""), "{msg}");
    assert!(msg.contains("uniswap-v3"), "{msg}");
}

#[test]
fn unknown_asset_in_staking_is_rejected() {
    let msg = err(v4_market().lido("WETH", "wstETH", Staking::new()));
    assert!(msg.contains("\"wstETH\""), "{msg}");
    assert!(msg.contains("lido"), "{msg}");
}

#[test]
fn duplicate_asset_name_is_rejected() {
    let msg = err(Market::new()
        .asset("WETH", Asset::new(3_000 * WAD))
        .asset("WETH", Asset::new(4_000 * WAD)));
    assert!(msg.contains("duplicate asset \"WETH\""), "{msg}");
}

#[test]
fn two_assets_may_not_share_a_token_id() {
    let msg = err(Market::new()
        .asset("WETH", Asset::new(3_000 * WAD).token_id(7))
        .asset("USDC", Asset::new(WAD).token_id(7)));
    assert!(msg.contains("\"WETH\""), "{msg}");
    assert!(msg.contains("\"USDC\""), "{msg}");
    assert!(msg.contains("token id 7"), "{msg}");
}

#[test]
fn spoke_may_not_credit_an_asset_the_hub_does_not_list() {
    // The hub is narrowed to WETH, so the spoke's USDC credit line is unbacked.
    let msg = err(v4_market().aave_v4(|a| a.hub_asset("WETH")));
    assert!(msg.contains("\"core\""), "{msg}");
    assert!(msg.contains("\"USDC\""), "{msg}");
    assert!(msg.contains("does not list"), "{msg}");
}

#[test]
fn asset_without_a_price_is_rejected() {
    let msg = err(Market::new()
        .asset("WETH", Asset::new(3_000 * WAD))
        .asset("USDC", Asset::new(0)));
    assert!(msg.contains("asset \"USDC\" has no price"), "{msg}");
}

// -------------------------------------------------------------- token mapping

#[test]
fn token_ids_are_stable_and_distinct() {
    let a = v4_market().build().unwrap();
    let b = v4_market().build().unwrap();

    assert_eq!(a.tokens, b.tokens);
    assert_ne!(a.token("WETH"), a.token("USDC"));
    assert_eq!(a.asset_name(a.token("WETH").unwrap()), Some("WETH"));
    assert_eq!(a.asset_name(TokenId(999)), None);
}

#[test]
fn auto_assigned_ids_avoid_pinned_ones() {
    let market = Market::new()
        .asset("WETH", Asset::new(3_000 * WAD))
        .asset("USDC", Asset::new(WAD).token_id(2))
        .asset("DAI", Asset::new(WAD))
        .build()
        .unwrap();

    assert_eq!(market.token("WETH"), Some(TokenId(1)));
    assert_eq!(market.token("USDC"), Some(TokenId(2)));
    assert_eq!(market.token("DAI"), Some(TokenId(3)));
}

// -------------------------------------------------------------------- defaults

#[test]
fn aave_v4_default_can_be_supplied_and_borrowed_against() {
    let mut market = Market::aave_v4_default().build().expect("valid market");
    let weth = market.token("WETH").unwrap();
    let usdc = market.token("USDC").unwrap();
    let aave = market.protocol_mut("aave-v4").expect("aave-v4 registered");

    let supply = |token: TokenId, amount: u128| {
        Action::Custom(
            json!({ "kind": "supply", "spoke": "core", "token": token.0, "amount": amount.to_string() }),
        )
    };

    // The hub only lends what someone has supplied.
    aave.execute(0, LENDER, supply(usdc, 100_000 * WAD))
        .expect("lender supplies USDC");
    aave.execute(0, BORROWER, supply(weth, 10 * WAD))
        .expect("borrower posts WETH");

    let out = aave
        .execute(
            0,
            BORROWER,
            Action::Custom(json!({
                "kind": "borrow",
                "spoke": "core",
                "token": usdc.0,
                "amount": (10_000 * WAD).to_string(),
            })),
        )
        .expect("borrow within LTV");

    assert_eq!(
        out.delta.0.get(&usdc).copied(),
        Some((10_000 * WAD) as i128)
    );

    let position = &aave.view_user(BORROWER)["spokes"]["core"];
    assert_eq!(
        position["base_debt"][usdc.0.to_string()],
        json!((10_000 * WAD).to_string())
    );
    assert_eq!(
        position["collateral_value_e18"],
        json!((30_000 * WAD).to_string())
    );
    // 30_000 * 8250bps / 10_000 debt = 2.475
    assert_eq!(position["hf_bps"], json!(24_750));
}

#[test]
fn aave_v3_default_reproduces_the_hardcoded_registry() {
    let market = Market::aave_v3_default().build().expect("valid market");

    assert_eq!(market.token("WETH"), Some(TokenId(1)));
    assert_eq!(market.token("USDC"), Some(TokenId(6)));
    assert_eq!(market.token("wstETH"), Some(TokenId(102)));

    let reserves = market.protocol("aave-v3").unwrap().view_market()["reserves"].clone();
    for token in ["1", "102"] {
        assert_eq!(reserves[token]["ltv_bps"], json!("8000"));
        assert_eq!(reserves[token]["liq_threshold_bps"], json!("8250"));
        assert_eq!(
            reserves[token]["price_e18"],
            json!((3_000 * WAD).to_string())
        );
        assert_eq!(reserves[token]["rate_ray_per_tick"], json!(WAD.to_string()));
        assert_eq!(reserves[token]["liq_close_factor_bps"], json!("5000"));
        assert_eq!(reserves[token]["liq_bonus_bps"], json!("500"));
        assert_eq!(reserves[token]["protocol_fee_bps"], json!("0"));
    }
    assert!(reserves.get("6").is_none(), "USDC is not a v3 reserve");

    let lido = market.protocol("lido").unwrap().view_market();
    assert_eq!(lido["token_in"], json!(1));
    assert_eq!(lido["token_out"], json!(102));
    assert_eq!(lido["reward_rate_ray_per_tick"], json!(WAD.to_string()));

    let pool = market.protocol("uniswap-v3").unwrap().view_market();
    assert_eq!(pool["token0"], json!(1));
    assert_eq!(pool["token1"], json!(6));
    assert_eq!(pool["fee_bps"], json!(30));
    assert_eq!(pool["tick_spacing"], json!(60));
    assert_ne!(pool["liquidity"], json!("0"), "pool is bootstrapped");

    let protocols = market.into_protocols();
    assert_eq!(
        protocols.keys().collect::<Vec<_>>(),
        vec!["aave-v3", "lido", "uniswap-v3"]
    );
}
