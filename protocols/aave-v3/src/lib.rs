use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_math::{ray_div, ray_mul, wad_div, RAY, WAD};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};

#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/aave/ReserveConfig.d.ts")
)]
pub struct ReserveConfig {
    pub ltv_bps: u16,
    pub liq_threshold_bps: u16,
    pub price_e18: u128,
    pub variable_rate_ray_per_tick: u128,
    pub liq_fraction_bps: u16, // legacy; unused in the new flow but kept for compat
    pub liq_close_factor_bps: u16, // e.g., 5000 = 50% max repay per liquidation
    pub liq_bonus_bps: u16,    // e.g., 500 = 5% bonus collateral to liquidator
    pub protocol_fee_bps: u16, // e.g., 100 = 1% of seized collateral to protocol
}

#[derive(Clone, Debug)]
struct Reserve {
    cfg: ReserveConfig,
    variable_borrow_index_ray: u128, // starts at 1e27
    last_update_ts: Timestamp,
}

impl Reserve {
    fn new(cfg: ReserveConfig) -> Self {
        Self {
            cfg,
            variable_borrow_index_ray: RAY,
            last_update_ts: 0,
        }
    }
    fn accrue_to(&mut self, ts: Timestamp) {
        if ts <= self.last_update_ts {
            return;
        }
        let dt = ts - self.last_update_ts;
        if dt == 0 {
            return;
        }
        for _ in 0..dt {
            let one_plus = RAY + self.cfg.variable_rate_ray_per_tick;
            self.variable_borrow_index_ray = ray_mul(self.variable_borrow_index_ray, one_plus);
        }
        self.last_update_ts = ts;
    }
    // value_e18 = units * price_e18  (no 1e18 division)
    fn units_to_value_e18(&self, units: u128) -> u128 {
        units.saturating_mul(self.cfg.price_e18)
    }

    // units = value_e18 / price_e18
    fn value_to_units(&self, value_e18: u128) -> u128 {
        if self.cfg.price_e18 == 0 {
            0
        } else {
            value_e18 / self.cfg.price_e18
        }
    }
}

#[derive(Default)]
struct UserPos {
    deposits: IndexMap<TokenId, u128>,     // raw units
    scaled_debts: IndexMap<TokenId, u128>, // scaled by 1/index
}

#[derive(Default)]
pub struct AaveV3 {
    reserves: IndexMap<TokenId, Reserve>,
    users: IndexMap<UserId, UserPos>,
    last_events: Vec<String>,
    // new: protocol treasury (collateral fees accumulated)
    treasury: IndexMap<TokenId, u128>,
    // new: auto-liq pass (set false to disable)
    auto_liquidate: bool,
}

impl AaveV3 {
    pub fn with_token(token: TokenId, mut cfg: ReserveConfig) -> Self {
        let mut me = Self::default();
        // sensible defaults if not provided
        if cfg.liq_close_factor_bps == 0 {
            cfg.liq_close_factor_bps = 5000;
        }
        if cfg.liq_bonus_bps == 0 {
            cfg.liq_bonus_bps = 500;
        }
        me.reserves.insert(token, Reserve::new(cfg));
        me.auto_liquidate = true;
        me
    }
    pub fn add_token(&mut self, token: TokenId, mut cfg: ReserveConfig) {
        if cfg.liq_close_factor_bps == 0 {
            cfg.liq_close_factor_bps = 5000;
        }
        if cfg.liq_bonus_bps == 0 {
            cfg.liq_bonus_bps = 500;
        }
        self.reserves.insert(token, Reserve::new(cfg));
    }
    fn pos_mut(&mut self, u: UserId) -> &mut UserPos {
        self.users.entry(u).or_default()
    }
    fn res_mut(&mut self, t: TokenId) -> Result<&mut Reserve> {
        self.reserves
            .get_mut(&t)
            .ok_or_else(|| anyhow::anyhow!("unknown reserve {:?}", t.0))
    }

    fn user_dep_val(&self, user: UserId) -> u128 {
        let mut v = 0u128;
        if let Some(p) = self.users.get(&user) {
            for (t, u) in p.deposits.iter() {
                if let Some(r) = self.reserves.get(t) {
                    v = v.saturating_add(u.saturating_mul(r.cfg.price_e18));
                }
            }
        }
        v
    }
    fn user_dep_adj(&self, user: UserId) -> u128 {
        // Sum_i (collateral_i_value * liq_threshold_i/10000)
        let mut v = 0u128;
        if let Some(p) = self.users.get(&user) {
            for (t, u) in p.deposits.iter() {
                if let Some(r) = self.reserves.get(t) {
                    let val = u.saturating_mul(r.cfg.price_e18);
                    v = v.saturating_add(
                        val.saturating_mul(r.cfg.liq_threshold_bps as u128) / 10_000,
                    );
                }
            }
        }
        v
    }

    fn user_debt_val(&self, user: UserId) -> u128 {
        let mut v = 0u128;
        if let Some(p) = self.users.get(&user) {
            for (t, s) in p.scaled_debts.iter() {
                if let Some(r) = self.reserves.get(t) {
                    let units = ray_mul(*s, r.variable_borrow_index_ray);
                    v = v.saturating_add(units.saturating_mul(r.cfg.price_e18));
                }
            }
        }
        v
    }
    fn health_factor_bps(&self, user: UserId) -> u64 {
        let adj = self.user_dep_adj(user);
        let debt = self.user_debt_val(user);
        if debt == 0 {
            return u64::MAX;
        }
        ((adj.saturating_mul(10_000)) / debt).min(u64::MAX as u128) as u64
    }

    fn pick_largest_debt(&self, user: UserId) -> Option<(TokenId, u128 /*units*/, u128 /*value*/)> {
        let p = self.users.get(&user)?;
        let mut best: Option<(TokenId, u128, u128)> = None;
        for (t, s) in p.scaled_debts.iter() {
            let r = self.reserves.get(t)?;
            let units = ray_mul(*s, r.variable_borrow_index_ray);
            if units == 0 {
                continue;
            }
            let val = r.units_to_value_e18(units);
            if val == 0 {
                continue;
            }
            match best {
                None => best = Some((*t, units, val)),
                Some((_, _, bv)) if val > bv => best = Some((*t, units, val)),
                _ => {}
            }
        }
        best
    }

    fn pick_largest_collateral(
        &self,
        user: UserId,
    ) -> Option<(TokenId, u128 /*units*/, u128 /*value*/)> {
        let p = self.users.get(&user)?;
        let mut best: Option<(TokenId, u128, u128)> = None;
        for (t, u) in p.deposits.iter() {
            let r = self.reserves.get(t)?;
            if *u == 0 {
                continue;
            }
            let val = r.units_to_value_e18(*u);
            match best {
                None => best = Some((*t, *u, val)),
                Some((_, _, bv)) if val > bv => best = Some((*t, *u, val)),
                _ => {}
            }
        }
        best
    }

    /// Core liquidation math (no wallet effects). Returns (repaid_units, seized_units, fee_units).
    fn liquidate_internal(
        &mut self,
        victim: UserId,
        debt_t: TokenId,
        coll_t: TokenId,
        desired_repay_units: u128,
    ) -> Result<(u128, u128, u128)> {
        // Indices & reserves
        let (idx_debt, cfg_debt, cfg_coll);
        {
            let r_d = self
                .reserves
                .get(&debt_t)
                .ok_or_else(|| anyhow::anyhow!("unknown debt token"))?;
            let r_c = self
                .reserves
                .get(&coll_t)
                .ok_or_else(|| anyhow::anyhow!("unknown collateral token"))?;
            idx_debt = r_d.variable_borrow_index_ray;
            cfg_debt = r_d.cfg;
            cfg_coll = r_c.cfg;
        }

        // Victim position snapshots
        let (cur_scaled, coll_units);
        {
            let p = self
                .users
                .get(&victim)
                .ok_or_else(|| anyhow::anyhow!("no position"))?;
            cur_scaled = p.scaled_debts.get(&debt_t).copied().unwrap_or(0);
            coll_units = p.deposits.get(&coll_t).copied().unwrap_or(0);
        }
        if cur_scaled == 0 || coll_units == 0 {
            return Ok((0, 0, 0));
        }
        let cur_debt_units = ray_mul(cur_scaled, idx_debt);
        if cur_debt_units == 0 {
            return Ok((0, 0, 0));
        }

        // Close factor cap
        let close_cap =
            (cur_debt_units.saturating_mul(cfg_debt.liq_close_factor_bps as u128)) / 10_000u128;

        // Cap by collateral availability (consider bonus)
        let repay_units_by_close = core::cmp::min(desired_repay_units, close_cap);

        let repay_val = |units: u128| -> u128 { units.saturating_mul(cfg_debt.price_e18) };
        let seize_units_from_repay = |units: u128| -> u128 {
            // seize_value = repay_val * (1 + bonus)
            let rep_v = repay_val(units);
            let seize_v =
                rep_v.saturating_mul(10_000u128 + cfg_coll.liq_bonus_bps as u128) / 10_000u128;
            if cfg_coll.price_e18 == 0 {
                0
            } else {
                seize_v / cfg_coll.price_e18
            }
        };

        // Max repay allowed by available collateral:
        // deposit_value / (1+bonus) -> max repay value -> / price_debt -> max repay units
        let coll_val = coll_units.saturating_mul(cfg_coll.price_e18);
        let denom = 10_000u128 + (cfg_coll.liq_bonus_bps as u128);
        let max_repay_val_by_coll = if denom == 0 {
            0
        } else {
            coll_val.saturating_mul(10_000) / denom
        };
        let max_repay_units_by_coll = if cfg_debt.price_e18 == 0 {
            0
        } else {
            max_repay_val_by_coll / cfg_debt.price_e18
        };

        let repay_units_eff = repay_units_by_close
            .min(max_repay_units_by_coll)
            .min(cur_debt_units);
        if repay_units_eff == 0 {
            return Ok((0, 0, 0));
        }

        let seize_units_total = seize_units_from_repay(repay_units_eff).min(coll_units);
        if seize_units_total == 0 {
            return Ok((0, 0, 0));
        }

        // Protocol fee taken from seized collateral
        let fee_units =
            (seize_units_total.saturating_mul(cfg_coll.protocol_fee_bps as u128)) / 10_000u128;
        let seized_to_liquidator = seize_units_total.saturating_sub(fee_units);

        // Apply: decrease victim debt & collateral
        let repay_scaled = ray_div(repay_units_eff, idx_debt);
        {
            let p = self.pos_mut(victim);
            // debt
            let cur_s = p.scaled_debts.get(&debt_t).copied().unwrap_or(0);
            p.scaled_debts
                .insert(debt_t, cur_s.saturating_sub(repay_scaled));
            // collateral
            let cur_c = p.deposits.get(&coll_t).copied().unwrap_or(0);
            p.deposits
                .insert(coll_t, cur_c.saturating_sub(seize_units_total));
        }

        // accrue fee to protocol treasury
        let entry = self.treasury.entry(coll_t).or_default();
        *entry = entry.saturating_add(fee_units);

        self.last_events.push(format!(
            "liquidation victim={} debt={} coll={} repay_units={} seized_units={} fee_units={}",
            victim, debt_t.0, coll_t.0, repay_units_eff, seized_to_liquidator, fee_units
        ));

        Ok((repay_units_eff, seized_to_liquidator, fee_units))
    }

    /// Auto pass: if HF<1, pick (largest debt, largest collateral) and liquidate up to close factor.
    fn auto_liquidate_if_needed(&mut self, ts: Timestamp) -> Result<()> {
        if !self.auto_liquidate {
            return Ok(());
        }
        // accrue is already done by caller
        let victims: Vec<UserId> = self.users.keys().copied().collect();
        for u in victims {
            let hf = self.health_factor_bps(u);
            if hf >= 10_000 {
                continue;
            } // HF >= 1
            if let (Some((d_t, d_units, _)), Some((c_t, _, _))) =
                (self.pick_largest_debt(u), self.pick_largest_collateral(u))
            {
                // desired repay = full closeCap; internal will cap by collateral too
                let r = self.reserves.get(&d_t).unwrap();
                let close_cap =
                    d_units.saturating_mul(r.cfg.liq_close_factor_bps as u128) / 10_000u128;
                let _ = self.liquidate_internal(u, d_t, c_t, close_cap)?;
                self.last_events
                    .push(format!("auto_liquidate u={} ts={}", u, ts));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/aave/AaveAction.d.ts")
)]
enum AaveMsg {
    #[serde(rename = "deposit")]
    Deposit {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
    #[serde(rename = "borrow")]
    Borrow {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
    #[serde(rename = "repay")]
    Repay {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
    #[serde(rename = "withdraw")]
    Withdraw {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
    #[serde(rename = "set_price")]
    SetPrice {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        price_e18: u128,
    },
    #[serde(rename = "liquidate")]
    Liquidate {
        target_user: u32,
        debt_token: u32,
        collateral_token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        repay_units: u128,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/aave/PriceItem.d.ts")
)]
struct PriceItem {
    token: u32,
    #[serde(deserialize_with = "de_u128_any")]
    price_e18: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/aave/AaveHist.d.ts")
)]
enum AaveHist {
    // Existing/typical admin ops
    #[serde(rename = "set_price")]
    SetPrice {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        price_e18: u128,
    },
    #[serde(rename = "set_variable_borrow_rate")]
    SetVarRate {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        ray_per_tick: u128,
    },
    #[serde(rename = "add_reserve")]
    AddReserve {
        token: u32,
        ltv_bps: u16,
        liq_threshold_bps: u16,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        price_e18: u128,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        variable_rate_ray_per_tick: u128,
        liq_fraction_bps: u16,
        liq_close_factor_bps: u16,
        liq_bonus_bps: u16,
        protocol_fee_bps: u16,
    },
    #[serde(rename = "set_ltv_bps")]
    SetLtv { token: u32, ltv_bps: u16 },
    #[serde(rename = "set_liq_threshold_bps")]
    SetLiqThreshold { token: u32, liq_threshold_bps: u16 },
    #[serde(rename = "set_liq_fraction_bps")]
    SetLiqFraction { token: u32, liq_fraction_bps: u16 },
    #[serde(rename = "set_close_factor_bps")]
    SetCloseFactor {
        token: u32,
        liq_close_factor_bps: u16,
    },
    #[serde(rename = "set_liq_bonus_bps")]
    SetLiqBonus { token: u32, liq_bonus_bps: u16 },
    #[serde(rename = "set_protocol_fee_bps")]
    SetProtocolFee { token: u32, protocol_fee_bps: u16 },
    #[serde(rename = "set_index_ray")]
    SetIndexRay {
        token: u32,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        var_borrow_index_ray: u128,
    },
    #[serde(rename = "set_prices")]
    SetPrices { items: Vec<PriceItem> },
    #[serde(rename = "set_auto_liquidate")]
    SetAutoLiquidate { enabled: bool },
}

// Allow "1234" strings for u128 in JSON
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

impl Protocol for AaveV3 {
    fn id(&self) -> &'static str {
        "aave-v3"
    }

    fn on_tick(&mut self, ts: Timestamp) -> Result<()> {
        for (_t, r) in self.reserves.iter_mut() {
            r.accrue_to(ts);
        }
        self.last_events.clear();

        // Aave-like: do NOT implicitly liquidate unless auto_liquidate is enabled
        self.auto_liquidate_if_needed(ts)
    }

    fn execute(&mut self, ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome> {
        // Accrue for consistency at call time
        for (_t, r) in self.reserves.iter_mut() {
            r.accrue_to(ts);
        }

        let mut out = ExecOutcome::default();
        match action {
            Action::Noop => {
                out.events.push(Event::Info("noop".into()));
                Ok(out)
            }
            Action::Custom(v) => {
                let msg: AaveMsg = serde_json::from_value(v)?;
                match msg {
                    AaveMsg::SetPrice { token, price_e18 } => {
                        let t = TokenId(token);
                        let r = self
                            .reserves
                            .get_mut(&t)
                            .ok_or_else(|| anyhow::anyhow!("unknown token"))?;
                        r.cfg.price_e18 = price_e18;
                        out.events.push(Event::Info(format!(
                            "set_price token={} price_e18={}",
                            token, price_e18
                        )));
                        Ok(out)
                    }

                    AaveMsg::Deposit { token, amount } => {
                        let t = TokenId(token);
                        let p = self.pos_mut(user);
                        *p.deposits.entry(t).or_default() = p
                            .deposits
                            .get(&t)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(amount);
                        out.delta.0.insert(t, -(amount as i128));
                        out.events
                            .push(Event::Info(format!("deposit {:?} {}", t.0, amount)));
                        Ok(out)
                    }

                    AaveMsg::Borrow { token, amount } => {
                        let t_b = TokenId(token);
                        let r_b = self
                            .reserves
                            .get(&t_b)
                            .ok_or_else(|| anyhow::anyhow!("unknown token"))?;

                        let mut coll_adj: u128 = 0;
                        let mut debt_val: u128 = 0;

                        if let Some(pos) = self.users.get(&user) {
                            // deposits
                            for (t, units) in pos.deposits.iter() {
                                if let Some(r) = self.reserves.get(t) {
                                    let val = units.saturating_mul(r.cfg.price_e18);
                                    let adj =
                                        val.saturating_mul(r.cfg.ltv_bps as u128) / 10_000u128;
                                    coll_adj = coll_adj.saturating_add(adj);
                                }
                            }
                            // debts
                            for (t, scaled) in pos.scaled_debts.iter() {
                                if let Some(r) = self.reserves.get(t) {
                                    let units = ray_mul(*scaled, r.variable_borrow_index_ray);
                                    let val = units.saturating_mul(r.cfg.price_e18);
                                    debt_val = debt_val.saturating_add(val);
                                }
                            }
                        }
                        let new_borrow_val = amount.saturating_mul(r_b.cfg.price_e18);
                        if debt_val.saturating_add(new_borrow_val) > coll_adj {
                            bail!(
                                "exceeds LTV: debt={} + new={} > coll_adj={}",
                                debt_val,
                                new_borrow_val,
                                coll_adj
                            );
                        }

                        let p = self.users.entry(user).or_default();
                        let idx = self.reserves.get(&t_b).unwrap().variable_borrow_index_ray;
                        let add_scaled = ray_div(amount, idx);
                        *p.scaled_debts.entry(t_b).or_default() = p
                            .scaled_debts
                            .get(&t_b)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(add_scaled);
                        out.delta.0.insert(t_b, amount as i128);
                        out.events.push(Event::Info(format!(
                            "borrow token={} amount={}",
                            token, amount
                        )));
                        Ok(out)
                    }

                    AaveMsg::Repay { token, amount } => {
                        let t = TokenId(token);

                        // --- 1) snapshot index under short mutable borrow
                        let idx = {
                            let r = self.res_mut(t)?;
                            r.accrue_to(ts);
                            r.variable_borrow_index_ray
                        }; // r dropped

                        // --- 2) read current scaled
                        let cur_scaled = self
                            .users
                            .get(&user)
                            .and_then(|p| p.scaled_debts.get(&t).copied())
                            .unwrap_or(0);
                        if cur_scaled == 0 {
                            out.events.push(Event::Info("nothing to repay".into()));
                            return Ok(out);
                        }

                        // compute repay amounts
                        let cur_units = ray_mul(cur_scaled, idx);
                        let pay_units = core::cmp::min(amount, cur_units);
                        let pay_scaled = ray_div(pay_units, idx);

                        // --- 3) mutate user position
                        {
                            let p = self.pos_mut(user);
                            p.scaled_debts
                                .insert(t, cur_scaled.saturating_sub(pay_scaled));
                        }
                        // take from wallet
                        out.delta.0.insert(t, -(pay_units as i128));
                        out.events
                            .push(Event::Info(format!("repay {:?} {}", t.0, pay_units)));
                        Ok(out)
                    }

                    AaveMsg::Withdraw { token, amount } => {
                        let t = TokenId(token);
                        let r = self
                            .reserves
                            .get(&t)
                            .ok_or_else(|| anyhow::anyhow!("unknown token"))?;

                        // 1) Check user has enough deposited units of this token
                        let p = self
                            .users
                            .get(&user)
                            .ok_or_else(|| anyhow::anyhow!("no position"))?;
                        let cur_dep_units = p.deposits.get(&t).copied().unwrap_or(0);
                        if amount == 0 || amount > cur_dep_units {
                            bail!("withdraw exceeds deposited units");
                        }

                        // 2) Check HF after withdrawal (aggregate across assets)
                        let mut debt_val: u128 = 0;
                        let mut coll_adj: u128 = 0;

                        // deposits → adjusted by liq_threshold_bps
                        for (tk, units) in p.deposits.iter() {
                            if let Some(rr) = self.reserves.get(tk) {
                                let val = units.saturating_mul(rr.cfg.price_e18);
                                let adj = val.saturating_mul(rr.cfg.liq_threshold_bps as u128)
                                    / 10_000u128;
                                coll_adj = coll_adj.saturating_add(adj);
                            }
                        }
                        // debts → full value
                        for (tk, scaled) in p.scaled_debts.iter() {
                            if let Some(rr) = self.reserves.get(tk) {
                                let units = ray_mul(*scaled, rr.variable_borrow_index_ray);
                                let val = units.saturating_mul(rr.cfg.price_e18);
                                debt_val = debt_val.saturating_add(val);
                            }
                        }

                        // 3) Requested withdrawal adjusted impact:
                        let req_val = amount.saturating_mul(r.cfg.price_e18);
                        let req_val_adj =
                            req_val.saturating_mul(r.cfg.liq_threshold_bps as u128) / 10_000u128;

                        let removed_adj_max = coll_adj.saturating_sub(debt_val);
                        if req_val_adj > removed_adj_max {
                            bail!(
                                "withdraw would violate HF: requested_adj={} > allowed_adj={}",
                                req_val_adj,
                                removed_adj_max
                            );
                        }

                        // 4) Apply: reduce user deposits, credit wallet
                        let p_mut = self.users.get_mut(&user).unwrap();
                        let cur = p_mut.deposits.get(&t).copied().unwrap_or(0);
                        p_mut.deposits.insert(t, cur.saturating_sub(amount));
                        out.delta.0.insert(t, amount as i128);

                        out.events.push(Event::Info(format!(
                            "withdraw token={} amount={}",
                            token, amount
                        )));
                        Ok(out)
                    }

                    AaveMsg::Liquidate {
                        target_user,
                        debt_token,
                        collateral_token,
                        repay_units,
                    } => {
                        // Actor (user) pays debt_token units and receives collateral with bonus minus fee.
                        let victim = target_user as UserId;
                        let d_t = TokenId(debt_token);
                        let c_t = TokenId(collateral_token);

                        let (repaid_units, seized_to_liq, _fee_units) =
                            self.liquidate_internal(victim, d_t, c_t, repay_units)?;

                        if repaid_units == 0 || seized_to_liq == 0 {
                            out.events.push(Event::Info("liquidate: no-op".into()));
                            return Ok(out);
                        }

                        // wallet deltas for the liquidator (actor)
                        out.delta.0.insert(d_t, -(repaid_units as i128));
                        out.delta.0.insert(c_t, seized_to_liq as i128);

                        out.events.push(Event::Info(format!(
                            "liquidate actor={} victim={} debt={} repay={} collateral={} seize={}",
                            user,
                            target_user,
                            debt_token,
                            repaid_units,
                            collateral_token,
                            seized_to_liq
                        )));
                        Ok(out)
                    }
                }
            }
        }
    }

    fn apply_historical(
        &mut self,
        ts: Timestamp,
        _src: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        // Accrue first to keep indices consistent
        for (_, r) in self.reserves.iter_mut() {
            r.accrue_to(ts);
        }

        // Accept either a single object or an array of objects
        let items: Vec<serde_json::Value> = match &payload {
            serde_json::Value::Array(v) => v.clone(),
            _ => vec![payload],
        };

        for item in items {
            let evt: AaveHist = serde_json::from_value(item.clone()).map_err(|e| {
                anyhow::anyhow!("apply_historical decode error: {e}; payload={item}")
            })?;

            match evt {
                AaveHist::SetPrice { token, price_e18 } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.price_e18 = price_e18;
                    self.last_events
                        .push(format!("hist:set_price token={} p={}", token, price_e18));
                }
                AaveHist::SetVarRate {
                    token,
                    ray_per_tick,
                } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.variable_rate_ray_per_tick = ray_per_tick;
                    self.last_events.push(format!(
                        "hist:set_var_rate token={} r={}",
                        token, ray_per_tick
                    ));
                }
                AaveHist::AddReserve {
                    token,
                    ltv_bps,
                    liq_threshold_bps,
                    price_e18,
                    variable_rate_ray_per_tick,
                    liq_fraction_bps,
                    liq_close_factor_bps,
                    liq_bonus_bps,
                    protocol_fee_bps,
                } => {
                    let t = TokenId(token);
                    let cfg = ReserveConfig {
                        ltv_bps,
                        liq_threshold_bps,
                        price_e18,
                        variable_rate_ray_per_tick,
                        liq_fraction_bps,
                        liq_close_factor_bps: if liq_close_factor_bps == 0 {
                            5000
                        } else {
                            liq_close_factor_bps
                        },
                        liq_bonus_bps: if liq_bonus_bps == 0 {
                            500
                        } else {
                            liq_bonus_bps
                        },
                        protocol_fee_bps,
                    };
                    self.reserves.insert(t, Reserve::new(cfg));
                    self.last_events
                        .push(format!("hist:add_reserve token={}", token));
                }
                AaveHist::SetLtv { token, ltv_bps } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.ltv_bps = ltv_bps;
                    self.last_events
                        .push(format!("hist:set_ltv token={} ltv={}", token, ltv_bps));
                }
                AaveHist::SetLiqThreshold {
                    token,
                    liq_threshold_bps,
                } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.liq_threshold_bps = liq_threshold_bps;
                    self.last_events.push(format!(
                        "hist:set_liq_threshold token={} thr={}",
                        token, liq_threshold_bps
                    ));
                }
                AaveHist::SetLiqFraction {
                    token,
                    liq_fraction_bps,
                } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.liq_fraction_bps = liq_fraction_bps;
                    self.last_events.push(format!(
                        "hist:set_liq_fraction token={} frac={}",
                        token, liq_fraction_bps
                    ));
                }
                AaveHist::SetCloseFactor {
                    token,
                    liq_close_factor_bps,
                } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.liq_close_factor_bps = liq_close_factor_bps;
                    self.last_events.push(format!(
                        "hist:set_close_factor token={} cf={}",
                        token, liq_close_factor_bps
                    ));
                }
                AaveHist::SetLiqBonus {
                    token,
                    liq_bonus_bps,
                } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.liq_bonus_bps = liq_bonus_bps;
                    self.last_events.push(format!(
                        "hist:set_liq_bonus token={} bonus={}",
                        token, liq_bonus_bps
                    ));
                }
                AaveHist::SetProtocolFee {
                    token,
                    protocol_fee_bps,
                } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.cfg.protocol_fee_bps = protocol_fee_bps;
                    self.last_events.push(format!(
                        "hist:set_protocol_fee token={} fee={}",
                        token, protocol_fee_bps
                    ));
                }
                AaveHist::SetIndexRay {
                    token,
                    var_borrow_index_ray,
                } => {
                    let t = TokenId(token);
                    let r = self.res_mut(t)?;
                    r.variable_borrow_index_ray = var_borrow_index_ray;
                    self.last_events.push(format!(
                        "hist:set_index token={} idx={}",
                        token, var_borrow_index_ray
                    ));
                }
                AaveHist::SetPrices { items } => {
                    for it in items {
                        let t = TokenId(it.token);
                        if let Some(r) = self.reserves.get_mut(&t) {
                            r.cfg.price_e18 = it.price_e18;
                            self.last_events.push(format!(
                                "hist:set_price token={} p={}",
                                it.token, it.price_e18
                            ));
                        }
                    }
                }
                AaveHist::SetAutoLiquidate { enabled } => {
                    self.auto_liquidate = enabled;
                    self.last_events
                        .push(format!("hist:set_auto_liquidate={}", enabled));
                }
            }
        }
        Ok(())
    }

    fn view_user(&self, user: UserId) -> serde_json::Value {
        let mut dep = IndexMap::<u32, String>::new();
        let mut debt = IndexMap::<u32, String>::new();
        if let Some(p) = self.users.get(&user) {
            for (k, v) in p.deposits.iter() {
                dep.insert(k.0, v.to_string());
            }
            for (k, scaled) in p.scaled_debts.iter() {
                if let Some(r) = self.reserves.get(k) {
                    let units = ray_mul(*scaled, r.variable_borrow_index_ray);
                    debt.insert(k.0, units.to_string());
                }
            }
        }
        let dep_val = self.user_dep_val(user);
        let debt_val = self.user_debt_val(user);
        let hf_bps = self.health_factor_bps(user);
        let ltv_bps = if dep_val == 0 {
            0
        } else {
            (debt_val.saturating_mul(10_000) / dep_val) as u64
        };

        serde_json::json!({
            "deposits": dep,
            "debts": debt,
            "dep_value_e18": dep_val.to_string(),
            "debt_value_e18": debt_val.to_string(),
            "ltv_bps": ltv_bps,
            "hf_bps": hf_bps
        })
    }

    fn view_market(&self) -> serde_json::Value {
        let mut out = IndexMap::<u32, serde_json::Value>::new();
        for (k, r) in self.reserves.iter() {
            out.insert(
                k.0,
                serde_json::json!({
                    "ltv_bps": r.cfg.ltv_bps,
                    "liq_threshold_bps": r.cfg.liq_threshold_bps,
                    "price_e18": r.cfg.price_e18.to_string(),
                    "var_borrow_index_ray": r.variable_borrow_index_ray.to_string(),
                    "rate_ray_per_tick": r.cfg.variable_rate_ray_per_tick.to_string(),
                    "liq_fraction_bps": r.cfg.liq_fraction_bps, // legacy
                    "liq_close_factor_bps": r.cfg.liq_close_factor_bps,
                    "liq_bonus_bps": r.cfg.liq_bonus_bps,
                    "protocol_fee_bps": r.cfg.protocol_fee_bps,
                }),
            );
        }
        let mut tre = IndexMap::<u32, String>::new();
        for (t, u) in self.treasury.iter() {
            tre.insert(t.0, u.to_string());
        }
        serde_json::json!({ "reserves": out, "treasury_collateral": tre, "last_events": self.last_events })
    }
}
