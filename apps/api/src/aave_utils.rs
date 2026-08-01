use ank_accounting::{TokenId, UserId};
use ank_engine::Engine;
use ank_exec::Tx;
use ank_math::mul_div_small;
use ank_protocol::Action;
use anyhow::{anyhow, Result};

/// Get AAVE token price in e18 format
pub fn aave_px_e18(engine: &Engine, aave_key: &str, token: u32) -> Option<u128> {
    let p = engine.protocols.get(aave_key)?;
    let m = p.view_market();
    m.get("reserves")
        .and_then(|r| r.get(token.to_string()))
        .and_then(|rv| rv.get("price_e18"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u128>().ok())
}

/// Division with ceiling (round up)
#[inline]
pub fn div_up(a: u128, b: u128) -> u128 {
    a.saturating_add(b.saturating_sub(1))
        .checked_div(b)
        .unwrap_or(0)
}

/// Calculate percentage in basis points
#[inline]
pub fn pct_bps(x: u128, bps: u64) -> u128 {
    mul_div_small(x, bps as u128, 10_000)
}

/// Simulate a token swap with fees using AAVE prices
pub fn wallet_swap_exact_in(
    engine: &mut Engine,
    user: UserId,
    aave_key: &str,
    token_in: u32,
    token_out: u32,
    amount_in: u128,
    fee_bps: u64, // e.g. 30 = 0.30%
) -> Result<u128> {
    if amount_in == 0 || token_in == token_out {
        return Ok(0);
    }

    let px_in = aave_px_e18(engine, aave_key, token_in)
        .ok_or_else(|| anyhow!("missing price for token_in {}", token_in))?;
    let px_out = aave_px_e18(engine, aave_key, token_out)
        .ok_or_else(|| anyhow!("missing price for token_out {}", token_out))?;
    if px_in == 0 || px_out == 0 {
        return Err(anyhow!("zero price for swap"));
    }

    // out = amount_in * price_in / price_out, then fee. The product overflows
    // u128 at ordinary sizes (10e18 * 3000e18 already does), so it cannot be
    // formed directly.
    let gross_out = mul_div_small(amount_in, px_in, px_out);
    let net_out = pct_bps(gross_out, 10_000 - fee_bps);

    let bals = engine
        .portfolios
        .get_mut(&user)
        .ok_or_else(|| anyhow!("user not found"))?;
    let bal_in = bals.get(TokenId(token_in));
    if bal_in < amount_in {
        return Err(anyhow!("insufficient balance of {}", token_in));
    }
    let bal_out = bals.get(TokenId(token_out));
    bals.set(TokenId(token_in), bal_in.saturating_sub(amount_in));
    bals.set(TokenId(token_out), bal_out.saturating_add(net_out));
    Ok(net_out)
}

/// Create a custom action
pub fn act(v: serde_json::Value) -> Action {
    Action::Custom(v)
}

/// Create a transaction
pub fn mk_tx(to: impl Into<String>, v: serde_json::Value) -> Tx {
    Tx {
        to: to.into(),
        action: act(v),
        gas_limit: Some(300_000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAD: u128 = 1_000_000_000_000_000_000;

    #[test]
    fn a_swap_conversion_survives_ordinary_sizes() {
        // 10 ETH at $3,000 into a $1 asset. Forming the product directly
        // overflows u128 (1e19 * 3e21), which would silently truncate the
        // output to a few hundred units.
        let out = mul_div_small(10 * WAD, 3_000 * WAD, WAD);
        assert_eq!(out, 30_000 * WAD);
    }

    #[test]
    fn a_swap_conversion_is_exact_at_scale() {
        // A whale-sized leg, well past where a naive product saturates.
        let out = mul_div_small(1_000_000 * WAD, 3_000 * WAD, WAD);
        assert_eq!(out, 3_000_000_000 * WAD);
    }

    #[test]
    fn basis_points_do_not_overflow_on_large_amounts() {
        assert_eq!(pct_bps(30_000 * WAD, 9_970), 29_910 * WAD);
        assert_eq!(pct_bps(u128::MAX / 2, 10_000), u128::MAX / 2);
        assert_eq!(pct_bps(1_000 * WAD, 0), 0);
    }
}

#[cfg(test)]
mod div_up_tests {
    use super::*;

    #[test]
    fn ceiling_division_rounds_up_and_survives_a_zero_divisor() {
        assert_eq!(div_up(10, 3), 4);
        assert_eq!(div_up(9, 3), 3, "an exact multiple must not round up");
        assert_eq!(div_up(0, 3), 0);
        assert_eq!(div_up(1, 1), 1);
        // A zero divisor is undefined; returning 0 beats panicking.
        assert_eq!(div_up(10, 0), 0);
        assert_eq!(div_up(u128::MAX, 1), u128::MAX);
    }
}
