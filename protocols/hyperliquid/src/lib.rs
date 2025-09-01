use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_math::{ray_mul, wad_mul, WAD};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};

#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct HyperConfig {
    /// Quote token used for margin (e.g., USDC)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_quote: TokenId,

    /// Taker fee in basis points (applied on notional of executed size)
    pub taker_fee_bps: u32,
    /// Maintenance requirement in basis points of notional exposure
    pub maint_margin_bps: u32,
    /// Liquidation fee in basis points of notional (goes to insurance fund)
    pub liq_fee_bps: u32,
}

#[derive(Default, Clone, Debug)]
struct MarketState {
    /// Mark price e18
    price_e18: u128,
    /// Funding rate per tick (RAY). Positive → longs pay shorts.
    funding_rate_ray_per_tick: u128,

    // Aggregates
    oi_long_base_e18: u128,
    oi_short_base_e18: u128,

    /// Insurance fund in quote e18
    insurance_e18: u128,
}

#[derive(Default, Clone, Debug)]
struct UserState {
    /// Quote margin e18
    margin_e18: u128,
    /// Signed base position in e18 (positive = long, negative = short)
    pos_base_e18: i128,
    /// Average entry price e18 of current open position (abs(pos)>0)
    entry_price_e18: u128,
}

#[derive(Default)]
pub struct Hyperliquid {
    cfg: HyperConfig,
    m: MarketState,
    users: IndexMap<UserId, UserState>,
}

impl Hyperliquid {
    pub fn new(cfg: HyperConfig, initial_price_e18: u128) -> Self {
        Self {
            cfg,
            m: MarketState {
                price_e18: initial_price_e18,
                funding_rate_ray_per_tick: 0,
                ..Default::default()
            },
            users: IndexMap::new(),
        }
    }

    fn user_mut(&mut self, user: UserId) -> &mut UserState {
        self.users.entry(user).or_default()
    }

    fn notional_e18(&self, base_e18: u128) -> u128 {
        // base_e18 * price_e18 / 1e18
        wad_mul(base_e18, self.m.price_e18)
    }

    fn side_and_abs(pos: i128) -> (i8, u128) {
        if pos >= 0 {
            (1, pos as u128)
        } else {
            (-1, (-pos) as u128)
        }
    }

    fn update_oi_on_change(&mut self, old_pos: i128, new_pos: i128) {
        let (_, old_abs) = Self::side_and_abs(old_pos);
        let (new_sign, new_abs) = Self::side_and_abs(new_pos);

        // remove old
        if old_pos > 0 {
            self.m.oi_long_base_e18 = self.m.oi_long_base_e18.saturating_sub(old_abs);
        } else if old_pos < 0 {
            self.m.oi_short_base_e18 = self.m.oi_short_base_e18.saturating_sub(old_abs);
        }
        // add new
        if new_sign > 0 && new_abs > 0 {
            self.m.oi_long_base_e18 = self.m.oi_long_base_e18.saturating_add(new_abs);
        } else if new_sign < 0 && new_abs > 0 {
            self.m.oi_short_base_e18 = self.m.oi_short_base_e18.saturating_add(new_abs);
        }
    }

    fn realized_pnl_on_close(
        &self,
        closing_side_long: bool,
        closed_base_e18: u128,
        entry_price_e18: u128,
    ) -> i128 {
        // For a long: PnL = size * (mark - entry)
        // For a short: PnL = size * (entry - mark)
        if closed_base_e18 == 0 {
            return 0;
        }
        let diff = if closing_side_long {
            self.m.price_e18.saturating_sub(entry_price_e18)
        } else {
            entry_price_e18.saturating_sub(self.m.price_e18)
        };
        let pnl = wad_mul(closed_base_e18, diff);
        pnl as i128
    }

    fn margin_requirement_e18(&self, pos_base_e18: i128) -> u128 {
        let (_, abs_base) = Self::side_and_abs(pos_base_e18);
        let notional = self.notional_e18(abs_base);
        (notional.saturating_mul(self.cfg.maint_margin_bps as u128)) / 10_000u128
    }

    fn fee_on_notional_e18(&self, notional_e18: u128) -> u128 {
        (notional_e18.saturating_mul(self.cfg.taker_fee_bps as u128)) / 10_000u128
    }

    /// Apply symmetric funding between longs and shorts conserving total margin.
    fn apply_funding(&mut self) {
        let rate = self.m.funding_rate_ray_per_tick;
        if rate == 0 {
            return;
        }
        if self.m.oi_long_base_e18 == 0 || self.m.oi_short_base_e18 == 0 {
            return;
        }

        let notional_longs = self.notional_e18(self.m.oi_long_base_e18);
        let notional_shorts = self.notional_e18(self.m.oi_short_base_e18);
        let payer_side_longs = rate > 0; // positive → longs pay

        // Total flow limited by the smaller side notional so it's zero-sum
        let payer_total_notional = if payer_side_longs {
            notional_longs
        } else {
            notional_shorts
        };
        let receiver_total_notional = if payer_side_longs {
            notional_shorts
        } else {
            notional_longs
        };
        if payer_total_notional == 0 || receiver_total_notional == 0 {
            return;
        }

        // funding_total = |rate| * minSideNotional
        let funding_total = ray_mul(payer_total_notional, rate.max(0) /* abs */);
        let price_e18 = self.m.price_e18; // Cache price to avoid borrow conflicts

        // First collect from payers proportional to their notional
        let mut paid_accum: u128 = 0;
        for (_uid, u) in self.users.iter_mut() {
            let (sign, abs) = Self::side_and_abs(u.pos_base_e18);
            if abs == 0 {
                continue;
            }
            let is_payer = (sign > 0 && payer_side_longs) || (sign < 0 && !payer_side_longs);
            if !is_payer {
                continue;
            }
            let my_notional = wad_mul(abs, price_e18); // Use cached price
                                                       // share = my_notional / payer_total_notional
            let my_pay = (funding_total.saturating_mul(my_notional)) / payer_total_notional;
            u.margin_e18 = u.margin_e18.saturating_sub(my_pay);
            paid_accum = paid_accum.saturating_add(my_pay);
        }

        // Distribute to receivers proportional to their notional.
        // If there is rounding dust, leave tiny remainder in insurance fund.
        let mut distributed: u128 = 0;
        for (_uid, u) in self.users.iter_mut() {
            let (sign, abs) = Self::side_and_abs(u.pos_base_e18);
            if abs == 0 {
                continue;
            }
            let is_receiver = (sign > 0 && !payer_side_longs) || (sign < 0 && payer_side_longs);
            if !is_receiver {
                continue;
            }
            let my_notional = wad_mul(abs, price_e18); // Use cached price
            let my_get = (funding_total.saturating_mul(my_notional)) / receiver_total_notional;
            u.margin_e18 = u.margin_e18.saturating_add(my_get);
            distributed = distributed.saturating_add(my_get);
        }

        if paid_accum > distributed {
            self.m.insurance_e18 = self
                .m
                .insurance_e18
                .saturating_add(paid_accum - distributed);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum Msg {
    // --- User wallet <-> margin ---
    #[serde(rename = "deposit")]
    Deposit {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_e18: u128,
    },
    #[serde(rename = "withdraw")]
    Withdraw {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_e18: u128,
    },

    // --- Trading ---
    /// Market order: positive base increases long; negative increases short.
    #[serde(rename = "market_order")]
    MarketOrder {
        #[serde(deserialize_with = "de_i128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        base_delta_e18: i128,
        #[serde(default)]
        reduce_only: Option<bool>,
    },

    /// Close up to this size towards flat (use max to fully close).
    #[serde(rename = "close")]
    Close {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        size_e18: u128,
    },

    /// Attempt liquidation of a target user at mark price.
    #[serde(rename = "liquidate")]
    Liquidate { target: UserId },

    // --- Admin / oracle / params ---
    #[serde(rename = "set_price")]
    SetPrice {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        price_e18: u128,
    },
    #[serde(rename = "set_funding")]
    SetFunding {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        funding_rate_ray_per_tick: u128,
    },
    #[serde(rename = "set_fees")]
    SetFees { taker_fee_bps: u32 },
    #[serde(rename = "set_maint")]
    SetMaint { maint_margin_bps: u32 },
}

// -------------- Deserializers --------------
use serde::de::{Deserializer, Error as DeError, Visitor};
use std::fmt;
fn de_u128_any<'de, D>(d: D) -> std::result::Result<u128, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = u128;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("u128 or stringified u128 (underscores allowed)")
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
fn de_i128_any<'de, D>(d: D) -> std::result::Result<i128, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = i128;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("i128 or stringified i128 (underscores allowed, leading - ok)")
        }
        fn visit_i64<E>(self, v: i64) -> Result<i128, E> {
            Ok(v as i128)
        }
        fn visit_u64<E>(self, v: u64) -> Result<i128, E> {
            Ok(v as i128)
        }
        fn visit_str<E>(self, v: &str) -> Result<i128, E>
        where
            E: DeError,
        {
            v.replace('_', "").parse::<i128>().map_err(E::custom)
        }
        fn visit_string<E>(self, v: String) -> Result<i128, E>
        where
            E: DeError,
        {
            v.replace('_', "").parse::<i128>().map_err(E::custom)
        }
    }
    d.deserialize_any(V)
}

impl Protocol for Hyperliquid {
    fn id(&self) -> &'static str {
        "hyperliquid"
    }

    fn on_tick(&mut self, _ts: Timestamp) -> Result<()> {
        // Accrue funding between longs and shorts
        self.apply_funding();
        Ok(())
    }

    fn execute(&mut self, _ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome> {
        let mut out = ExecOutcome::default();
        match action {
            Action::Noop => out.events.push(Event::Info("noop".into())),
            Action::Custom(v) => {
                let msg: Msg = serde_json::from_value(v)?;
                match msg {
                    Msg::Deposit { amount_e18 } => {
                        if amount_e18 == 0 {
                            return Err(anyhow!("amount_e18=0"));
                        }
                        let u = self.user_mut(user);
                        u.margin_e18 = u.margin_e18.saturating_add(amount_e18);
                        out.delta
                            .0
                            .insert(self.cfg.token_quote, -(amount_e18 as i128));
                        out.events
                            .push(Event::Info(format!("deposit amount_e18={}", amount_e18)));
                    }
                    Msg::Withdraw { amount_e18 } => {
                        if amount_e18 == 0 {
                            return Err(anyhow!("amount_e18=0"));
                        }

                        // Get user data and calculate requirements before mutable borrow
                        let (current_margin, pos_base_e18) = {
                            let u = self.users.get(&user).cloned().unwrap_or_default();
                            (u.margin_e18, u.pos_base_e18)
                        };
                        let req = self.margin_requirement_e18(pos_base_e18);

                        if current_margin < amount_e18 {
                            return Err(anyhow!("insufficient margin"));
                        }
                        let rem = current_margin - amount_e18;
                        if rem < req {
                            return Err(anyhow!("margin would fall below maintenance"));
                        }

                        // Now do mutable update
                        let u = self.user_mut(user);
                        u.margin_e18 = rem;
                        out.delta.0.insert(self.cfg.token_quote, amount_e18 as i128);
                        out.events
                            .push(Event::Info(format!("withdraw amount_e18={}", amount_e18)));
                    }
                    Msg::MarketOrder {
                        base_delta_e18,
                        reduce_only,
                    } => {
                        if base_delta_e18 == 0 {
                            return Err(anyhow!("base_delta_e18=0"));
                        }
                        let reduce_only = reduce_only.unwrap_or(false);

                        // Get current user state and market data before mutable borrow
                        let (old_pos, entry_price) = {
                            let u = self.users.get(&user).cloned().unwrap_or_default();
                            (u.pos_base_e18, u.entry_price_e18)
                        };
                        let mark_price = self.m.price_e18;
                        let taker_fee_bps = self.cfg.taker_fee_bps;
                        let maint_margin_bps = self.cfg.maint_margin_bps;

                        let (old_sign, old_abs) = Self::side_and_abs(old_pos);
                        let want_sign = if base_delta_e18 >= 0 { 1 } else { -1 };
                        let add_abs = base_delta_e18.unsigned_abs();

                        // If reduce_only and same-side, do nothing
                        if reduce_only && (old_sign == want_sign || old_abs == 0) && add_abs > 0 {
                            return Err(anyhow!("reduce_only prevents increasing exposure"));
                        }

                        // Compute fee on traded notional (abs amount)
                        let trade_notional = wad_mul(add_abs, mark_price);
                        let fee =
                            (trade_notional.saturating_mul(taker_fee_bps as u128)) / 10_000u128;

                        let new_pos;
                        let mut realized_pnl: i128 = 0;
                        let new_entry_price;

                        if old_abs == 0 || old_sign == want_sign {
                            // Simple increase or open new
                            new_pos = old_pos.saturating_add(base_delta_e18);
                            // Recompute average entry
                            let (_, new_abs) = Self::side_and_abs(new_pos);
                            new_entry_price = if old_abs == 0 {
                                mark_price
                            } else {
                                // weighted average by base size
                                let num = wad_mul(old_abs, entry_price)
                                    .saturating_add(wad_mul(add_abs, mark_price));
                                // Divide by new_abs (both e18 base). Keep e18 scale: (num / new_abs)
                                if new_abs == 0 {
                                    mark_price
                                } else {
                                    (num.saturating_mul(WAD)) / new_abs
                                }
                            };
                        } else {
                            // Opposite side → reduce or flip
                            let close_base = add_abs.min(old_abs);
                            let closing_long = old_sign > 0; // existing side

                            // Calculate PnL on closed portion
                            let diff = if closing_long {
                                mark_price.saturating_sub(entry_price)
                            } else {
                                entry_price.saturating_sub(mark_price)
                            };
                            let pnl = wad_mul(close_base, diff);
                            realized_pnl = realized_pnl.saturating_add(pnl as i128);

                            // Update position after close
                            if close_base == old_abs {
                                // fully closed → maybe open new remainder
                                let rem = add_abs - close_base;
                                new_pos = if rem == 0 {
                                    0
                                } else {
                                    if want_sign > 0 {
                                        rem as i128
                                    } else {
                                        -(rem as i128)
                                    }
                                };
                                new_entry_price = if rem == 0 { 0 } else { mark_price };
                            } else {
                                // partial close
                                let remain = old_abs - close_base;
                                new_pos = if old_sign > 0 {
                                    remain as i128
                                } else {
                                    -(remain as i128)
                                };
                                // entry price unchanged when reducing
                                new_entry_price = entry_price;
                            }
                        }

                        // Calculate maintenance requirement for new position
                        let (_, new_abs) = Self::side_and_abs(new_pos);
                        let new_notional = wad_mul(new_abs, mark_price);
                        let req =
                            (new_notional.saturating_mul(maint_margin_bps as u128)) / 10_000u128;

                        // Now apply changes to user with mutable borrow
                        let u = self.user_mut(user);

                        // Apply fee from margin
                        u.margin_e18 = u.margin_e18.saturating_sub(fee);
                        // Add realized PnL to margin (may be negative)
                        if realized_pnl >= 0 {
                            u.margin_e18 = u.margin_e18.saturating_add(realized_pnl as u128);
                        } else {
                            let loss = (-realized_pnl) as u128;
                            u.margin_e18 = u.margin_e18.saturating_sub(loss);
                        }

                        // Risk check: maintenance after trade
                        if u.margin_e18 < req {
                            return Err(anyhow!("post-trade margin below maintenance"));
                        }

                        // Commit new position and entry price
                        u.pos_base_e18 = new_pos;
                        u.entry_price_e18 = new_entry_price;

                        // Update OI changes
                        self.update_oi_on_change(old_pos, new_pos);

                        out.events.push(Event::Info(format!(
                            "market_order base_delta_e18={} fee_e18={} realized_pnl_e18={} new_pos_base_e18={}",
                            base_delta_e18, fee, realized_pnl, new_pos
                        )));
                    }
                    Msg::Close { size_e18 } => {
                        // Get current user state before mutable borrow
                        let (pos_base_e18, entry_price) = {
                            let u = self.users.get(&user).cloned().unwrap_or_default();
                            (u.pos_base_e18, u.entry_price_e18)
                        };

                        if pos_base_e18 == 0 {
                            return Err(anyhow!("no position"));
                        }

                        let mark_price = self.m.price_e18;
                        let taker_fee_bps = self.cfg.taker_fee_bps;

                        let (sign, abs) = Self::side_and_abs(pos_base_e18);
                        let close_amt = abs.min(size_e18);
                        let closing_long = sign > 0;

                        // Calculate PnL and fee
                        let diff = if closing_long {
                            mark_price.saturating_sub(entry_price)
                        } else {
                            entry_price.saturating_sub(mark_price)
                        };
                        let pnl = wad_mul(close_amt, diff) as i128;

                        // Fee on traded notional
                        let notional = wad_mul(close_amt, mark_price);
                        let fee = (notional.saturating_mul(taker_fee_bps as u128)) / 10_000u128;

                        // Calculate new position
                        let new_abs = abs - close_amt;
                        let old_pos = pos_base_e18;
                        let new_pos = if sign > 0 {
                            new_abs as i128
                        } else {
                            -(new_abs as i128)
                        };
                        let new_entry_price = if new_abs == 0 { 0 } else { entry_price };

                        // Now apply changes with mutable borrow
                        let u = self.user_mut(user);

                        // Apply to margin
                        if pnl >= 0 {
                            u.margin_e18 = u.margin_e18.saturating_add(pnl as u128);
                        } else {
                            u.margin_e18 = u.margin_e18.saturating_sub((-pnl) as u128);
                        }
                        u.margin_e18 = u.margin_e18.saturating_sub(fee);

                        // Update position/entry
                        u.pos_base_e18 = new_pos;
                        u.entry_price_e18 = new_entry_price;

                        self.update_oi_on_change(old_pos, new_pos);

                        out.events.push(Event::Info(format!(
                            "close size_e18={} fee_e18={} realized_pnl_e18={} remaining_base_e18={}",
                            close_amt, fee, pnl, new_abs
                        )));
                    }
                    Msg::Liquidate { target } => {
                        // Get target user state and market data before mutable borrow
                        let (pos_base_e18, entry_price, current_margin) = {
                            let u = self.users.get(&target).cloned().unwrap_or_default();
                            (u.pos_base_e18, u.entry_price_e18, u.margin_e18)
                        };
                        let mark_price = self.m.price_e18;
                        let liq_fee_bps = self.cfg.liq_fee_bps;
                        let maint_margin_bps = self.cfg.maint_margin_bps;
                        let current_insurance = self.m.insurance_e18;

                        // Calculate maintenance requirement and unrealized PnL
                        let (sign, abs) = Self::side_and_abs(pos_base_e18);
                        let notional = wad_mul(abs, mark_price);
                        let req = (notional.saturating_mul(maint_margin_bps as u128)) / 10_000u128;

                        // Calculate unrealized PnL with overflow protection
                        let unrealized_pnl = if abs == 0 {
                            0i128
                        } else {
                            // Safe multiplication: check if a * b would overflow before doing wad_mul
                            let safe_wad_mul = |a: u128, b: u128| -> Option<u128> {
                                if a == 0 || b == 0 {
                                    return Some(0);
                                }
                                // Check if a * b would overflow u128
                                if a > u128::MAX / b {
                                    None // Would overflow
                                } else {
                                    Some(wad_mul(a, b))
                                }
                            };

                            // Safe negation: check if the value can be safely negated as i128
                            let safe_negate = |val: u128| -> i128 {
                                if val > (i128::MAX as u128) {
                                    i128::MIN // Cap at most negative value
                                } else {
                                    -(val as i128)
                                }
                            };

                            if sign > 0 {
                                // Long position: PnL = (mark - entry) * size
                                if mark_price >= entry_price {
                                    let diff = mark_price - entry_price;
                                    match safe_wad_mul(abs, diff) {
                                        Some(pnl) => {
                                            if pnl > (i128::MAX as u128) {
                                                i128::MAX
                                            } else {
                                                pnl as i128
                                            }
                                        }
                                        None => i128::MAX, // Cap at max positive
                                    }
                                } else {
                                    let diff = entry_price - mark_price;
                                    match safe_wad_mul(abs, diff) {
                                        Some(pnl) => safe_negate(pnl),
                                        None => i128::MIN, // Cap at max negative
                                    }
                                }
                            } else {
                                // Short position: PnL = (entry - mark) * size
                                if entry_price >= mark_price {
                                    let diff = entry_price - mark_price;
                                    match safe_wad_mul(abs, diff) {
                                        Some(pnl) => {
                                            if pnl > (i128::MAX as u128) {
                                                i128::MAX
                                            } else {
                                                pnl as i128
                                            }
                                        }
                                        None => i128::MAX, // Cap at max positive
                                    }
                                } else {
                                    let diff = mark_price - entry_price;
                                    match safe_wad_mul(abs, diff) {
                                        Some(pnl) => safe_negate(pnl),
                                        None => i128::MIN, // Cap at max negative
                                    }
                                }
                            }
                        };

                        // Effective margin = current margin + unrealized PnL (handle overflow safely)
                        let effective_margin = if unrealized_pnl >= 0 {
                            current_margin.saturating_add(unrealized_pnl as u128)
                        } else {
                            // Safe negation for effective margin calculation
                            let loss = if unrealized_pnl == i128::MIN {
                                u128::MAX // If at minimum i128, treat as maximum possible loss
                            } else {
                                (-unrealized_pnl) as u128
                            };
                            current_margin.saturating_sub(loss)
                        };

                        if pos_base_e18 == 0 || effective_margin >= req {
                            return Err(anyhow!("target not eligible"));
                        }

                        // Close entire position at mark (reuse the unrealized_pnl calculated above)
                        let pnl = unrealized_pnl;

                        // Liquidation fee to insurance fund
                        let liq_fee = (notional.saturating_mul(liq_fee_bps as u128)) / 10_000u128;

                        // Calculate final margin and insurance fund update
                        let mut final_margin = current_margin;
                        if pnl >= 0 {
                            final_margin = final_margin.saturating_add(pnl as u128);
                        } else {
                            // Safe negation for final margin calculation
                            let loss = if pnl == i128::MIN {
                                u128::MAX // If at minimum i128, treat as maximum possible loss
                            } else {
                                (-pnl) as u128
                            };
                            final_margin = final_margin.saturating_sub(loss);
                        }

                        let (insurance_add, final_user_margin) = if final_margin >= liq_fee {
                            (liq_fee, final_margin - liq_fee)
                        } else {
                            (final_margin, 0)
                        };

                        // Now apply changes with mutable borrow
                        let u = self.user_mut(target);
                        let old_pos = u.pos_base_e18;

                        u.margin_e18 = final_user_margin;
                        u.pos_base_e18 = 0;
                        u.entry_price_e18 = 0;

                        self.m.insurance_e18 = current_insurance.saturating_add(insurance_add);
                        self.update_oi_on_change(old_pos, 0);

                        out.events.push(Event::Info(format!(
                            "liquidate target={} liq_fee_e18={} final_margin_e18={}",
                            target, liq_fee, final_user_margin
                        )));
                    }
                    // --- Admin ---
                    Msg::SetPrice { price_e18 } => {
                        self.m.price_e18 = price_e18;
                        out.events
                            .push(Event::Info(format!("set_price price_e18={}", price_e18)));
                    }
                    Msg::SetFunding {
                        funding_rate_ray_per_tick,
                    } => {
                        self.m.funding_rate_ray_per_tick = funding_rate_ray_per_tick;
                        out.events.push(Event::Info(format!(
                            "set_funding funding_rate_ray_per_tick={}",
                            funding_rate_ray_per_tick
                        )));
                    }
                    Msg::SetFees { taker_fee_bps } => {
                        self.cfg.taker_fee_bps = taker_fee_bps;
                        out.events.push(Event::Info(format!(
                            "set_fees taker_fee_bps={}",
                            taker_fee_bps
                        )));
                    }
                    Msg::SetMaint { maint_margin_bps } => {
                        self.cfg.maint_margin_bps = maint_margin_bps;
                        out.events.push(Event::Info(format!(
                            "set_maint maint_margin_bps={}",
                            maint_margin_bps
                        )));
                    }
                }
            }
        }
        Ok(out)
    }

    fn view_user(&self, user: UserId) -> serde_json::Value {
        let u = self.users.get(&user).cloned().unwrap_or_default();
        let (_, abs) = Self::side_and_abs(u.pos_base_e18);
        let notional = self.notional_e18(abs);
        let req = self.margin_requirement_e18(u.pos_base_e18);
        let mr_bps: u64 = if req == 0 {
            u64::MAX
        } else {
            // clamp to u64 on purpose for UI friendliness
            ((u.margin_e18.saturating_mul(10_000u128)) / req) as u64
        };

        serde_json::json!({
            "margin_e18": u.margin_e18.to_string(),
            "pos_base_e18": u.pos_base_e18.to_string(),
            "entry_price_e18": u.entry_price_e18.to_string(),
            "notional_e18": notional.to_string(),
            "maint_required_e18": req.to_string(),
            "margin_ratio_bps": mr_bps,
        })
    }

    fn view_market(&self) -> serde_json::Value {
        serde_json::json!({
            "price_e18": self.m.price_e18.to_string(),
            "funding_rate_ray_per_tick": self.m.funding_rate_ray_per_tick.to_string(),
            "oi_long_base_e18": self.m.oi_long_base_e18.to_string(),
            "oi_short_base_e18": self.m.oi_short_base_e18.to_string(),
            "insurance_e18": self.m.insurance_e18.to_string(),
            "taker_fee_bps": self.cfg.taker_fee_bps,
            "maint_margin_bps": self.cfg.maint_margin_bps,
            "liq_fee_bps": self.cfg.liq_fee_bps,
        })
    }

    fn apply_historical(
        &mut self,
        _ts: Timestamp,
        _hint: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        if let Ok(Msg::SetPrice { price_e18 }) = serde_json::from_value::<Msg>(payload.clone()) {
            self.m.price_e18 = price_e18;
            return Ok(());
        }
        if let Ok(Msg::SetFunding {
            funding_rate_ray_per_tick,
        }) = serde_json::from_value::<Msg>(payload.clone())
        {
            self.m.funding_rate_ray_per_tick = funding_rate_ray_per_tick;
            return Ok(());
        }
        if let Ok(Msg::SetFees { taker_fee_bps }) = serde_json::from_value::<Msg>(payload.clone()) {
            self.cfg.taker_fee_bps = taker_fee_bps;
            return Ok(());
        }
        if let Ok(Msg::SetMaint { maint_margin_bps }) =
            serde_json::from_value::<Msg>(payload.clone())
        {
            self.cfg.maint_margin_bps = maint_margin_bps;
            return Ok(());
        }
        Ok(())
    }
}
