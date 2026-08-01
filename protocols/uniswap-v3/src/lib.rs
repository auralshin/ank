use ank_accounting::{Timestamp, TokenId, UserId};
use ank_common::U128S;
use ank_math::{
    liquidity_math, mul_div_small, sqrt_price_math, tick_math, MAX_TICK, MIN_TICK, Q96,
};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};
use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct PoolConfig {
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token0: TokenId,
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token1: TokenId,
    pub fee_bps: u16,      // e.g. 30 = 0.30%
    pub tick_spacing: i32, // e.g. 60 for 0.3% pools
}

/// Concentrated liquidity position
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct Position {
    pub owner: UserId,
    pub tick_lower: i32,
    pub tick_upper: i32,
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    pub liquidity: U128S,
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    pub fees_owed_0: U128S,
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    pub fees_owed_1: U128S,
}

#[derive(Clone, Debug, Default)]
struct Pool {
    cfg: PoolConfig,
    // Current state
    current_tick: i32,
    sqrt_price_x96: u128,
    liquidity: u128,

    // Concentrated liquidity
    positions: IndexMap<u64, Position>, // position_id -> Position
    ticks: IndexMap<i32, i128>,         // tick -> net_liquidity_delta

    // Fee tracking
    fee_growth_global_0_x128: u128,
    fee_growth_global_1_x128: u128,

    // Position counter
    next_position_id: u64,
}

impl Pool {
    fn new(cfg: PoolConfig) -> Self {
        Self {
            cfg,
            current_tick: 0,
            sqrt_price_x96: Q96, // Start at price = 1.0
            liquidity: 0,
            positions: IndexMap::new(),
            ticks: IndexMap::new(),
            fee_growth_global_0_x128: 0,
            fee_growth_global_1_x128: 0,
            next_position_id: 1,
        }
    }

    /// Add concentrated liquidity position
    fn mint_position(
        &mut self,
        user: UserId,
        tick_lower: i32,
        tick_upper: i32,
        amount0_desired: u128,
        amount1_desired: u128,
    ) -> Result<(u64, u128, u128, u128)> {
        if tick_lower >= tick_upper {
            bail!("Invalid tick range");
        }

        // Calculate sqrt prices for the range
        let sqrt_price_lower =
            tick_math::get_sqrt_ratio_at_tick(tick_lower).map_err(|e| anyhow::anyhow!(e))?;
        let sqrt_price_upper =
            tick_math::get_sqrt_ratio_at_tick(tick_upper).map_err(|e| anyhow::anyhow!(e))?;

        // Calculate liquidity that can be added
        let liquidity = liquidity_math::get_liquidity_for_amounts(
            self.sqrt_price_x96,
            sqrt_price_lower,
            sqrt_price_upper,
            amount0_desired,
            amount1_desired,
        );

        if liquidity == 0 {
            bail!("No liquidity to add");
        }

        // Calculate actual amounts needed
        let amount0 = liquidity_math::get_amount0_for_liquidity(
            if self.sqrt_price_x96 < sqrt_price_lower {
                sqrt_price_lower
            } else {
                self.sqrt_price_x96
            }
            .min(sqrt_price_upper),
            sqrt_price_upper,
            liquidity,
        );

        let amount1 = liquidity_math::get_amount1_for_liquidity(
            sqrt_price_lower,
            if self.sqrt_price_x96 > sqrt_price_upper {
                sqrt_price_upper
            } else {
                self.sqrt_price_x96
            }
            .max(sqrt_price_lower),
            liquidity,
        );

        // Update global liquidity if position is in range
        if self.sqrt_price_x96 >= sqrt_price_lower && self.sqrt_price_x96 < sqrt_price_upper {
            self.liquidity = self.liquidity.saturating_add(liquidity);
        }

        // Update tick data
        *self.ticks.entry(tick_lower).or_default() += liquidity as i128;
        *self.ticks.entry(tick_upper).or_default() -= liquidity as i128;

        // Create position
        let position_id = self.next_position_id;
        self.next_position_id += 1;

        let position = Position {
            owner: user,
            tick_lower,
            tick_upper,
            liquidity: U128S(liquidity),
            fees_owed_0: U128S(0),
            fees_owed_1: U128S(0),
        };

        self.positions.insert(position_id, position);

        Ok((position_id, amount0, amount1, liquidity))
    }

    /// Remove liquidity from position
    fn burn_position(
        &mut self,
        position_id: u64,
        liquidity_to_remove: u128,
    ) -> Result<(u128, u128)> {
        let position = self
            .positions
            .get_mut(&position_id)
            .ok_or_else(|| anyhow::anyhow!("Position not found"))?;

        if liquidity_to_remove > position.liquidity.0 {
            bail!("Not enough liquidity in position");
        }

        let sqrt_price_lower = tick_math::get_sqrt_ratio_at_tick(position.tick_lower)
            .map_err(|e| anyhow::anyhow!(e))?;
        let sqrt_price_upper = tick_math::get_sqrt_ratio_at_tick(position.tick_upper)
            .map_err(|e| anyhow::anyhow!(e))?;

        // Calculate amounts to return
        let amount0 = liquidity_math::get_amount0_for_liquidity(
            if self.sqrt_price_x96 < sqrt_price_lower {
                sqrt_price_lower
            } else {
                self.sqrt_price_x96
            }
            .min(sqrt_price_upper),
            sqrt_price_upper,
            liquidity_to_remove,
        );

        let amount1 = liquidity_math::get_amount1_for_liquidity(
            sqrt_price_lower,
            if self.sqrt_price_x96 > sqrt_price_upper {
                sqrt_price_upper
            } else {
                self.sqrt_price_x96
            }
            .max(sqrt_price_lower),
            liquidity_to_remove,
        );

        // Update position
        position.liquidity.0 = position.liquidity.0.saturating_sub(liquidity_to_remove);

        // Update global liquidity if position is in range
        if self.sqrt_price_x96 >= sqrt_price_lower && self.sqrt_price_x96 < sqrt_price_upper {
            self.liquidity = self.liquidity.saturating_sub(liquidity_to_remove);
        }

        // Update tick data
        *self.ticks.entry(position.tick_lower).or_default() -= liquidity_to_remove as i128;
        *self.ticks.entry(position.tick_upper).or_default() += liquidity_to_remove as i128;

        // Remove position if no liquidity left
        if position.liquidity.0 == 0 {
            self.positions.shift_remove(&position_id);
        }

        Ok((amount0, amount1))
    }

    fn swap_exact_in(&mut self, token_in: TokenId, amount_in: u128) -> Result<u128> {
        if amount_in == 0 {
            return Ok(0);
        }

        if self.liquidity == 0 {
            bail!("No liquidity available for swap");
        }

        let fee_bps = self.cfg.fee_bps as u128;
        let amount_in_after_fee = mul_div_small(amount_in, 10_000 - fee_bps, 10_000);
        let zero_for_one = token_in == self.cfg.token0;

        // Exact V3 swap calculation using sqrt_price_math
        let sqrt_price_next = sqrt_price_math::get_next_sqrt_price_from_input(
            self.sqrt_price_x96,
            self.liquidity,
            amount_in_after_fee,
            zero_for_one,
        );

        // Calculate the exact amount out using V3 formulas
        let amount_out = if zero_for_one {
            // Token0 in, Token1 out
            sqrt_price_math::get_amount1_delta(sqrt_price_next, self.sqrt_price_x96, self.liquidity)
        } else {
            // Token1 in, Token0 out
            sqrt_price_math::get_amount0_delta(self.sqrt_price_x96, sqrt_price_next, self.liquidity)
        };

        // Update pool state
        self.sqrt_price_x96 = sqrt_price_next;
        self.current_tick =
            tick_math::get_tick_at_sqrt_ratio(self.sqrt_price_x96).unwrap_or(self.current_tick);

        if amount_out == 0 {
            bail!("Insufficient liquidity for swap");
        }

        Ok(amount_out)
    }

    /// Set the pool's price, keeping the cached tick consistent with it.
    ///
    /// # Errors
    ///
    /// Rejects a zero price, and any value whose tick cannot be derived.
    pub fn set_sqrt_price(&mut self, sqrt_price_x96: u128) -> Result<()> {
        if sqrt_price_x96 == 0 {
            bail!("sqrt_price_x96 must be non-zero");
        }
        let tick = tick_math::get_tick_at_sqrt_ratio(sqrt_price_x96)
            .map_err(|e| anyhow::anyhow!("invalid sqrt price {sqrt_price_x96}: {e}"))?;
        self.sqrt_price_x96 = sqrt_price_x96;
        self.current_tick = tick;
        Ok(())
    }

    /// Get position by ID
    #[allow(dead_code)]
    fn get_position(&self, position_id: u64) -> Option<&Position> {
        self.positions.get(&position_id)
    }

    /// Get all user positions
    fn get_user_positions(&self, user: UserId) -> Vec<(u64, &Position)> {
        self.positions
            .iter()
            .filter(|(_, p)| p.owner == user)
            .map(|(id, p)| (*id, p))
            .collect()
    }
}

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
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum UniMsg {
    #[serde(rename = "add_liquidity")]
    AddLiquidity {
        token0: u32,
        token1: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount0: u128,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount1: u128,
    },
    #[serde(rename = "mint_position")]
    MintPosition {
        tick_lower: i32,
        tick_upper: i32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount0_desired: u128,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount1_desired: u128,
    },
    #[serde(rename = "burn_position")]
    BurnPosition {
        #[serde(deserialize_with = "de_u64_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        position_id: u64,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        liquidity: u128,
    },
    #[serde(rename = "remove_liquidity")]
    RemoveLiquidity {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        shares: u128,
    },
    /// Set the pool's price directly.
    ///
    /// A pool starts at price 1.0 and otherwise only moves through swaps, so a
    /// market at any realistic price has to be initialised explicitly.
    #[serde(rename = "initialize_pool")]
    InitializePool {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        sqrt_price_x96: u128,
    },
    #[serde(rename = "swap_exact_in")]
    SwapExactIn {
        token_in: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_in: u128,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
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

fn de_u64_any<'de, D>(d: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = u64;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("u64 or stringified u64")
        }
        fn visit_u64<E>(self, v: u64) -> Result<u64, E> {
            Ok(v)
        }
        fn visit_str<E>(self, v: &str) -> Result<u64, E>
        where
            E: DeError,
        {
            v.replace('_', "").parse::<u64>().map_err(E::custom)
        }
        fn visit_string<E>(self, v: String) -> Result<u64, E>
        where
            E: DeError,
        {
            v.replace('_', "").parse::<u64>().map_err(E::custom)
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
                        // Convert to full-range position for backward compatibility
                        let tick_lower =
                            MIN_TICK + (p.cfg.tick_spacing - (MIN_TICK % p.cfg.tick_spacing));
                        let tick_upper = MAX_TICK - (MAX_TICK % p.cfg.tick_spacing);

                        // take tokens from user wallet
                        out.delta.0.insert(p.cfg.token0, -(amount0 as i128));
                        out.delta.0.insert(p.cfg.token1, -(amount1 as i128));
                        let (position_id, used_amount0, used_amount1, liquidity) =
                            p.mint_position(user, tick_lower, tick_upper, amount0, amount1)?;

                        // refund unused tokens
                        if used_amount0 < amount0 {
                            out.delta.0.insert(
                                p.cfg.token0,
                                out.delta.0.get(&p.cfg.token0).unwrap_or(&0)
                                    + (amount0 - used_amount0) as i128,
                            );
                        }
                        if used_amount1 < amount1 {
                            out.delta.0.insert(
                                p.cfg.token1,
                                out.delta.0.get(&p.cfg.token1).unwrap_or(&0)
                                    + (amount1 - used_amount1) as i128,
                            );
                        }

                        out.events.push(Event::Info(format!(
                            "add_liquidity position_id={} liquidity={}",
                            position_id, liquidity
                        )));
                        Ok(out)
                    }
                    UniMsg::MintPosition {
                        tick_lower,
                        tick_upper,
                        amount0_desired,
                        amount1_desired,
                    } => {
                        let p = self.pool_mut()?;
                        // take tokens from user wallet
                        out.delta.0.insert(p.cfg.token0, -(amount0_desired as i128));
                        out.delta.0.insert(p.cfg.token1, -(amount1_desired as i128));
                        let (position_id, amount0, amount1, liquidity) = p.mint_position(
                            user,
                            tick_lower,
                            tick_upper,
                            amount0_desired,
                            amount1_desired,
                        )?;
                        // refund unused tokens
                        if amount0 < amount0_desired {
                            out.delta.0.insert(
                                p.cfg.token0,
                                out.delta.0.get(&p.cfg.token0).unwrap_or(&0)
                                    + (amount0_desired - amount0) as i128,
                            );
                        }
                        if amount1 < amount1_desired {
                            out.delta.0.insert(
                                p.cfg.token1,
                                out.delta.0.get(&p.cfg.token1).unwrap_or(&0)
                                    + (amount1_desired - amount1) as i128,
                            );
                        }
                        out.events.push(Event::Info(format!(
                            "mint_position id={} liquidity={} amount0={} amount1={}",
                            position_id, liquidity, amount0, amount1
                        )));
                        Ok(out)
                    }
                    UniMsg::BurnPosition {
                        position_id,
                        liquidity,
                    } => {
                        let p = self.pool_mut()?;
                        let (amount0, amount1) = p.burn_position(position_id, liquidity)?;
                        // give tokens to user wallet
                        out.delta.0.insert(p.cfg.token0, amount0 as i128);
                        out.delta.0.insert(p.cfg.token1, amount1 as i128);
                        out.events.push(Event::Info(format!(
                            "burn_position id={} liquidity={} amount0={} amount1={}",
                            position_id, liquidity, amount0, amount1
                        )));
                        Ok(out)
                    }
                    UniMsg::RemoveLiquidity { shares } => {
                        let p = self.pool_mut()?;
                        // Find user's positions and burn from largest one
                        let user_positions = p.get_user_positions(user);
                        if user_positions.is_empty() {
                            bail!("No positions found for user");
                        }

                        // Find the position with the most liquidity
                        let (position_id, position) = user_positions
                            .iter()
                            .max_by_key(|(_, pos)| pos.liquidity.0)
                            .ok_or_else(|| anyhow::anyhow!("No positions found"))?;

                        let liquidity_to_burn = shares.min(position.liquidity.0);
                        let position_id = *position_id;
                        let (amt0, amt1) = p.burn_position(position_id, liquidity_to_burn)?;
                        // give tokens to user wallet
                        out.delta.0.insert(p.cfg.token0, amt0 as i128);
                        out.delta.0.insert(p.cfg.token1, amt1 as i128);
                        out.events.push(Event::Info(format!(
                            "remove_liquidity position_id={} liquidity={}",
                            position_id, liquidity_to_burn
                        )));
                        Ok(out)
                    }
                    UniMsg::InitializePool { sqrt_price_x96 } => {
                        self.pool_mut()?.set_sqrt_price(sqrt_price_x96)?;
                        out.events.push(Event::Info(format!(
                            "initialize_pool sqrt_price_x96={sqrt_price_x96}"
                        )));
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
            let positions = p.get_user_positions(user);
            let total_liquidity: u128 = positions.iter().map(|(_, pos)| pos.liquidity.0).sum();
            serde_json::json!({
                "total_liquidity": total_liquidity.to_string(),
                "position_count": positions.len(),
                "positions": positions.iter().map(|(id, pos)| {
                    serde_json::json!({
                        "id": id,
                        "tick_lower": pos.tick_lower,
                        "tick_upper": pos.tick_upper,
                        "liquidity": pos.liquidity.0.to_string(),
                        "fees_owed_0": pos.fees_owed_0.0.to_string(),
                        "fees_owed_1": pos.fees_owed_1.0.to_string(),
                    })
                }).collect::<Vec<_>>()
            })
        } else {
            serde_json::json!({})
        }
    }
    fn view_market(&self) -> serde_json::Value {
        if let Ok(p) = self.pool() {
            serde_json::json!({
              "token0": p.cfg.token0.0, "token1": p.cfg.token1.0,
              "fee_bps": p.cfg.fee_bps,
              "tick_spacing": p.cfg.tick_spacing,
              "current_tick": p.current_tick,
              "sqrt_price_x96": p.sqrt_price_x96.to_string(),
              "liquidity": p.liquidity.to_string(),
              "position_count": p.positions.len(),
              "fee_growth_global_0": p.fee_growth_global_0_x128.to_string(),
              "fee_growth_global_1": p.fee_growth_global_1_x128.to_string(),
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
                if (TokenId(token0), TokenId(token1))
                    != (self.pool()?.cfg.token0, self.pool()?.cfg.token1)
                {
                    bail!("wrong pool tokens");
                }
                // Convert to full-range position for backward compatibility
                let p = self.pool_mut()?;
                let tick_lower = MIN_TICK + (p.cfg.tick_spacing - (MIN_TICK % p.cfg.tick_spacing));
                let tick_upper = MAX_TICK - (MAX_TICK % p.cfg.tick_spacing);
                let _ = p.mint_position(0, tick_lower, tick_upper, amount0, amount1)?;
                // to protocol "user 0"
            }
            UniMsg::MintPosition {
                tick_lower,
                tick_upper,
                amount0_desired,
                amount1_desired,
            } => {
                let _ = self.pool_mut()?.mint_position(
                    0, // protocol user
                    tick_lower,
                    tick_upper,
                    amount0_desired,
                    amount1_desired,
                )?;
            }
            UniMsg::BurnPosition {
                position_id,
                liquidity,
            } => {
                let _ = self.pool_mut()?.burn_position(position_id, liquidity)?;
            }
            UniMsg::RemoveLiquidity { shares } => {
                // Find protocol user's positions and burn from first one
                let p = self.pool_mut()?;
                let user_positions = p.get_user_positions(0);
                if let Some((position_id, position)) = user_positions.first() {
                    let liquidity_to_burn = shares.min(position.liquidity.0);
                    let position_id = *position_id;
                    let _ = p.burn_position(position_id, liquidity_to_burn)?;
                }
            }
            UniMsg::InitializePool { sqrt_price_x96 } => {
                self.pool_mut()?.set_sqrt_price(sqrt_price_x96)?;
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
