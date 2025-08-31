use ank_accounting::{Timestamp, TokenId, UserId};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};
use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/uniswap/PoolConfig.d.ts")
)]
pub struct PoolConfig {
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token0: TokenId,
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token1: TokenId,
    pub fee_bps: u16, // e.g. 30 = 0.30%
}

#[derive(Clone, Debug, Default)]
struct Pool {
    cfg: PoolConfig,
    reserve0: u128,
    reserve1: u128,
    total_shares: u128,                  // LP supply
    user_shares: IndexMap<UserId, u128>, // LP balances
}

impl Pool {
    fn new(cfg: PoolConfig) -> Self {
        Self {
            cfg,
            ..Default::default()
        }
    }

    fn mint_shares(&mut self, user: UserId, a0: u128, a1: u128) -> Result<(u128, u128, u128)> {
        // returns (used0, used1, shares_minted)
        if self.total_shares == 0 {
            // bootstrap: geometric mean (approx)
            let shares = integer_sqrt(a0.saturating_mul(a1));
            self.reserve0 = self.reserve0.saturating_add(a0);
            self.reserve1 = self.reserve1.saturating_add(a1);
            self.total_shares = shares;
            *self.user_shares.entry(user).or_default() = shares;
            Ok((a0, a1, shares))
        } else {
            // proportional to existing reserves
            let needed0 = (a1.saturating_mul(self.reserve0) + self.reserve1 - 1) / self.reserve1; // ceil
            let needed1 = (a0.saturating_mul(self.reserve1) + self.reserve0 - 1) / self.reserve0; // ceil
                                                                                                  // take the limiting side
            let (use0, use1) = if needed0 <= a0 {
                (needed0, a1)
            } else {
                (a0, needed1)
            };
            let shares0 = (use0.saturating_mul(self.total_shares)) / self.reserve0;
            let shares1 = (use1.saturating_mul(self.total_shares)) / self.reserve1;
            let shares = shares0.min(shares1);
            self.reserve0 = self.reserve0.saturating_add(use0);
            self.reserve1 = self.reserve1.saturating_add(use1);
            self.total_shares = self.total_shares.saturating_add(shares);
            *self.user_shares.entry(user).or_default() = self
                .user_shares
                .get(&user)
                .copied()
                .unwrap_or(0)
                .saturating_add(shares);
            Ok((use0, use1, shares))
        }
    }

    fn burn_shares(&mut self, user: UserId, shares: u128) -> Result<(u128, u128)> {
        let bal = self.user_shares.get(&user).copied().unwrap_or(0);
        if shares == 0 || shares > bal {
            bail!("not enough LP shares");
        }
        let amt0 = (self.reserve0.saturating_mul(shares)) / self.total_shares;
        let amt1 = (self.reserve1.saturating_mul(shares)) / self.total_shares;
        self.reserve0 -= amt0;
        self.reserve1 -= amt1;
        self.total_shares -= shares;
        self.user_shares.insert(user, bal - shares);
        Ok((amt0, amt1))
    }

    fn swap_exact_in(&mut self, token_in: TokenId, amount_in: u128) -> Result<u128> {
        if amount_in == 0 {
            return Ok(0);
        }
        let fee_bps = self.cfg.fee_bps as u128;
        let amount_in_after_fee = amount_in.saturating_mul(10_000 - fee_bps) / 10_000;

        if token_in == self.cfg.token0 {
            // x = reserve0, y = reserve1
            let x_new = self.reserve0.saturating_add(amount_in_after_fee);
            if x_new == 0 || self.reserve0 == 0 || self.reserve1 == 0 {
                bail!("pool empty");
            }
            let k = (self.reserve0 as u128).saturating_mul(self.reserve1 as u128);
            let y_new = k / x_new;
            let out = self.reserve1.saturating_sub(y_new);
            self.reserve0 = x_new;
            self.reserve1 = y_new;
            Ok(out)
        } else if token_in == self.cfg.token1 {
            let y_new = self.reserve1.saturating_add(amount_in_after_fee);
            if y_new == 0 || self.reserve0 == 0 || self.reserve1 == 0 {
                bail!("pool empty");
            }
            let k = (self.reserve0 as u128).saturating_mul(self.reserve1 as u128);
            let x_new = k / y_new;
            let out = self.reserve0.saturating_sub(x_new);
            self.reserve1 = y_new;
            self.reserve0 = x_new;
            Ok(out)
        } else {
            bail!("token not in pool");
        }
    }
}

fn integer_sqrt(x: u128) -> u128 {
    // Simple integer sqrt (Newton)
    if x == 0 {
        return 0;
    }
    let mut z = (x + 1) / 2;
    let mut y = x;
    while z < y {
        y = z;
        z = (x / z + z) / 2;
    }
    y
}

// ------- Protocol wrapper

#[derive(Default)]
pub struct Uniswapv3 {
    pool: Option<Pool>,
}

impl Uniswapv3 {
    pub fn new(cfg: PoolConfig) -> Self {
        Self {
            pool: Some(Pool::new(cfg)),
        }
    }
    fn pool_mut(&mut self) -> Result<&mut Pool> {
        self.pool.as_mut().ok_or_else(|| anyhow::anyhow!("no pool"))
    }
    fn pool(&self) -> Result<&Pool> {
        self.pool.as_ref().ok_or_else(|| anyhow::anyhow!("no pool"))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/uniswap/UniswapAction.d.ts")
)]
pub enum UniMsg {
    #[serde(rename = "add_liquidity")]
    AddLiquidity {
        token0: u32,
        token1: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount0: u128,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount1: u128,
    },
    #[serde(rename = "remove_liquidity")]
    RemoveLiquidity {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        shares: u128,
    },
    #[serde(rename = "swap_exact_in")]
    SwapExactIn {
        token_in: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount_in: u128,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        min_out: u128,
    },
}

// Allow string or number for u128 fields
use serde::de::{Deserializer, Error as DeError, Visitor};
use std::fmt;
fn de_u128_any<'de, D>(d: D) -> Result<u128, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = u128;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("u128 or stringified u128")
        }
        fn visit_u64<E>(self, v: u64) -> Result<u128, E> {
            Ok(v as u128)
        }
        fn visit_str<E>(self, v: &str) -> Result<u128, E>
        where
            E: DeError,
        {
            v.replace('_', "").parse::<u128>().map_err(E::custom)
        }
        fn visit_string<E>(self, v: String) -> Result<u128, E>
        where
            E: DeError,
        {
            v.replace('_', "").parse::<u128>().map_err(E::custom)
        }
    }
    d.deserialize_any(V)
}

impl Protocol for Uniswapv3 {
    fn id(&self) -> &'static str {
        "uniswap-v3"
    }

    fn execute(&mut self, _ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome> {
        let mut out = ExecOutcome::default();
        match action {
            Action::Noop => {
                out.events.push(Event::Info("noop".into()));
                Ok(out)
            }
            Action::Custom(v) => {
                let msg: UniMsg = serde_json::from_value(v)?;
                match msg {
                    UniMsg::AddLiquidity {
                        token0,
                        token1,
                        amount0,
                        amount1,
                    } => {
                        let p = self.pool_mut()?;
                        if (TokenId(token0), TokenId(token1)) != (p.cfg.token0, p.cfg.token1) {
                            bail!("wrong pool tokens");
                        }
                        // take tokens from user wallet
                        out.delta.0.insert(p.cfg.token0, -(amount0 as i128));
                        out.delta.0.insert(p.cfg.token1, -(amount1 as i128));
                        let (_u0, _u1, minted) = p.mint_shares(user, amount0, amount1)?;
                        out.events
                            .push(Event::Info(format!("mint_lp shares {}", minted)));
                        Ok(out)
                    }
                    UniMsg::RemoveLiquidity { shares } => {
                        let p = self.pool_mut()?;
                        let (amt0, amt1) = p.burn_shares(user, shares)?;
                        // give tokens to user wallet
                        out.delta.0.insert(p.cfg.token0, amt0 as i128);
                        out.delta.0.insert(p.cfg.token1, amt1 as i128);
                        out.events
                            .push(Event::Info(format!("burn_lp shares {}", shares)));
                        Ok(out)
                    }
                    UniMsg::SwapExactIn {
                        token_in,
                        amount_in,
                        min_out,
                    } => {
                        let p = self.pool_mut()?;
                        let token_in = TokenId(token_in);
                        // take input from user wallet
                        out.delta.0.insert(token_in, -(amount_in as i128));
                        let out_amt = p.swap_exact_in(token_in, amount_in)?;
                        let token_out = if token_in == p.cfg.token0 {
                            p.cfg.token1
                        } else {
                            p.cfg.token0
                        };
                        if out_amt < min_out {
                            bail!("slippage: out={} < min_out={}", out_amt, min_out);
                        }
                        out.delta.0.insert(token_out, out_amt as i128);
                        out.events
                            .push(Event::Info(format!("swap out {}", out_amt)));
                        Ok(out)
                    }
                }
            }
        }
    }

    fn view_user(&self, user: UserId) -> serde_json::Value {
        if let Ok(p) = self.pool() {
            let shares = p.user_shares.get(&user).copied().unwrap_or(0);
            serde_json::json!({ "lp_shares": shares.to_string() })
        } else {
            serde_json::json!({})
        }
    }
    fn view_market(&self) -> serde_json::Value {
        if let Ok(p) = self.pool() {
            serde_json::json!({
              "token0": p.cfg.token0.0, "token1": p.cfg.token1.0,
              "fee_bps": p.cfg.fee_bps,
              "reserve0": p.reserve0.to_string(), "reserve1": p.reserve1.to_string(),
              "total_shares": p.total_shares.to_string(),
            })
        } else {
            serde_json::json!({})
        }
    }

    fn apply_historical(
        &mut self,
        _ts: Timestamp,
        _mh: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        let msg: UniMsg = serde_json::from_value(payload)?;
        match msg {
            UniMsg::AddLiquidity {
                token0,
                token1,
                amount0,
                amount1,
            } => {
                let _ = self.pool_mut()?.mint_shares(0, amount0, amount1)?; // to protocol "user 0"
                if (TokenId(token0), TokenId(token1))
                    != (self.pool()?.cfg.token0, self.pool()?.cfg.token1)
                {
                    bail!("wrong pool tokens");
                }
            }
            UniMsg::RemoveLiquidity { shares } => {
                let _ = self.pool_mut()?.burn_shares(0, shares)?;
            }
            UniMsg::SwapExactIn {
                token_in,
                amount_in,
                min_out: _,
            } => {
                let _ = self
                    .pool_mut()?
                    .swap_exact_in(TokenId(token_in), amount_in)?;
            }
        }
        Ok(())
    }
}
