use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_common::U64S;
use ank_math::{ray_div, ray_mul_sat as ray_mul, ray_pow, wad_div, wad_mul, RAY};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};

#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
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
    liquidity_index_ray: u128, // starts RAY
    total_scaled_deposit_units: u128,
    total_scaled_debt_units: u128,
}

impl Reserve {
    fn new(cfg: ReserveConfig, now: Timestamp) -> Self {
        Self {
            cfg,
            variable_borrow_index_ray: 1000000000000000000000000000,
            last_update_ts: now,
            liquidity_index_ray: 1000000000000000000000000000,
            total_scaled_deposit_units: 0,
            total_scaled_debt_units: 0,
        }
    }
    fn accrue_to(&mut self, ts: Timestamp) {
        if ts <= self.last_update_ts {
            return;
        }
        let dt = ts - self.last_update_ts;
        if self.cfg.variable_rate_ray_per_tick == 0 {
            self.last_update_ts = ts;
            return;
        }
        if self.liquidity_index_ray == 0 {
            self.liquidity_index_ray = 1000000000000000000000000000;
        }
        if self.variable_borrow_index_ray == 0 {
            self.variable_borrow_index_ray = 1000000000000000000000000000;
        }
        let one_plus_b = RAY.saturating_add(self.cfg.variable_rate_ray_per_tick);
        let b_factor = ray_pow(one_plus_b, dt as u64);
        self.variable_borrow_index_ray = ray_mul(self.variable_borrow_index_ray, b_factor);
        let one_plus_l = one_plus_b;
        let l_factor = ray_pow(one_plus_l, dt as u64);
        self.liquidity_index_ray = ray_mul(self.liquidity_index_ray, l_factor);
        self.last_update_ts = ts;
    }
    fn units_to_value_e18(&self, units: u128) -> u128 {
        wad_mul(units, self.cfg.price_e18)
    }

    #[allow(dead_code)]
    fn value_to_units(&self, value_e18: u128) -> u128 {
        wad_div(value_e18, self.cfg.price_e18)
    }
}

#[derive(Default)]
struct UserPos {
    deposits_scaled: IndexMap<TokenId, u128>, // scaled by 1 / liquidity_index
    scaled_debts: IndexMap<TokenId, u128>,    // (unchanged)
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
    pub fn with_token(token: TokenId, mut cfg: ReserveConfig, now: Timestamp) -> Self {
        let mut me = Self::default();
        // sensible defaults if not provided
        if cfg.liq_close_factor_bps == 0 {
            cfg.liq_close_factor_bps = 5000;
        }
        if cfg.liq_bonus_bps == 0 {
            cfg.liq_bonus_bps = 500;
        }
        me.reserves.insert(token, Reserve::new(cfg, now));
        me.auto_liquidate = true;
        me
    }
    pub fn add_token(&mut self, token: TokenId, mut cfg: ReserveConfig, now: Timestamp) {
        if cfg.liq_close_factor_bps == 0 {
            cfg.liq_close_factor_bps = 5000;
        }
        if cfg.liq_bonus_bps == 0 {
            cfg.liq_bonus_bps = 500;
        }
        self.reserves.insert(token, Reserve::new(cfg, now));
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
            for (t, s_scaled) in p.deposits_scaled.iter() {
                if let Some(r) = self.reserves.get(t) {
                    let units = ray_mul(*s_scaled, r.liquidity_index_ray);
                    let val_e18 = wad_mul(units, r.cfg.price_e18); // FIX
                    v = v.saturating_add(val_e18);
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
                    let val_e18 = wad_mul(units, r.cfg.price_e18); // FIX
                    v = v.saturating_add(val_e18);
                }
            }
        }
        v
    }

    fn user_dep_adj(&self, user: UserId) -> u128 {
        let mut v = 0u128;
        if let Some(p) = self.users.get(&user) {
            for (t, s_scaled) in p.deposits_scaled.iter() {
                if let Some(r) = self.reserves.get(t) {
                    let units = ray_mul(*s_scaled, r.liquidity_index_ray);
                    let val_e18 = wad_mul(units, r.cfg.price_e18); // FIX
                    let adj = val_e18.saturating_mul(r.cfg.liq_threshold_bps as u128) / 10_000u128;
                    v = v.saturating_add(adj);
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
        let mut best = None;
        for (t, s_scaled) in p.deposits_scaled.iter() {
            let r = self.reserves.get(t)?;
            let units = ray_mul(*s_scaled, r.liquidity_index_ray);
            if units == 0 {
                continue;
            }
            let val = r.units_to_value_e18(units);
            match best {
                None => best = Some((*t, units, val)),
                Some((_, _, bv)) if val > bv => best = Some((*t, units, val)),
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
        // Indices & reserve cfg snapshots
        let (idx_debt, idx_coll, cfg_debt, cfg_coll);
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
            idx_coll = r_c.liquidity_index_ray;
            cfg_debt = r_d.cfg;
            cfg_coll = r_c.cfg;
        }

        // Victim position snapshots (scaled)
        let (cur_scaled_debt, coll_scaled);
        {
            let p = self
                .users
                .get(&victim)
                .ok_or_else(|| anyhow::anyhow!("no position"))?;
            cur_scaled_debt = p.scaled_debts.get(&debt_t).copied().unwrap_or(0);
            coll_scaled = p.deposits_scaled.get(&coll_t).copied().unwrap_or(0);
        }
        if cur_scaled_debt == 0 || coll_scaled == 0 {
            return Ok((0, 0, 0));
        }

        // Convert to current units
        let cur_debt_units = ray_mul(cur_scaled_debt, idx_debt);
        if cur_debt_units == 0 {
            return Ok((0, 0, 0));
        }
        let coll_units = ray_mul(coll_scaled, idx_coll);
        if coll_units == 0 {
            return Ok((0, 0, 0));
        }

        // Close factor cap
        let close_cap =
            (cur_debt_units.saturating_mul(cfg_debt.liq_close_factor_bps as u128)) / 10_000u128;

        // Desired repay, capped by close factor
        let repay_units_by_close = core::cmp::min(desired_repay_units, close_cap);

        // Helpers in units/value space
        let repay_val = |units: u128| -> u128 {
            wad_mul(units, cfg_debt.price_e18) // FIX
        };
        let seize_units_from_repay = |units: u128| -> u128 {
            let rep_v = repay_val(units);
            let seize_v =
                rep_v.saturating_mul(10_000u128 + cfg_coll.liq_bonus_bps as u128) / 10_000u128;
            if cfg_coll.price_e18 == 0 {
                0
            } else {
                wad_div(seize_v, cfg_coll.price_e18) // FIX  (value → units)
            }
        };

        let coll_val = wad_mul(coll_units, cfg_coll.price_e18); // FIX
        let denom = 10_000u128 + (cfg_coll.liq_bonus_bps as u128);
        let max_repay_val_by_coll = if denom == 0 {
            0
        } else {
            coll_val.saturating_mul(10_000) / denom
        };
        let max_repay_units_by_coll = if cfg_debt.price_e18 == 0 {
            0
        } else {
            wad_div(max_repay_val_by_coll, cfg_debt.price_e18) // FIX  (value → units)
        };

        let repay_units_eff = repay_units_by_close
            .min(max_repay_units_by_coll)
            .min(cur_debt_units);
        if repay_units_eff == 0 {
            return Ok((0, 0, 0));
        }

        // Seize collateral (in units) subject to availability
        let seize_units_total = seize_units_from_repay(repay_units_eff).min(coll_units);
        if seize_units_total == 0 {
            return Ok((0, 0, 0));
        }

        // Protocol fee taken from seized collateral (units)
        let fee_units =
            (seize_units_total.saturating_mul(cfg_coll.protocol_fee_bps as u128)) / 10_000u128;
        let seized_to_liquidator = seize_units_total.saturating_sub(fee_units);

        // Convert units back to scaled deltas
        let repay_scaled = ray_div(repay_units_eff, idx_debt);
        let seize_scaled_total = ray_div(seize_units_total, idx_coll);

        // Apply user position changes (scaled)
        {
            let p = self.pos_mut(victim);
            // debt
            let cur_s = p.scaled_debts.get(&debt_t).copied().unwrap_or(0);
            p.scaled_debts
                .insert(debt_t, cur_s.saturating_sub(repay_scaled));
            // collateral
            let cur_c = p.deposits_scaled.get(&coll_t).copied().unwrap_or(0);
            p.deposits_scaled
                .insert(coll_t, cur_c.saturating_sub(seize_scaled_total));
        }

        // Update reserve aggregates (scaled)
        {
            let rd = self.reserves.get_mut(&debt_t).unwrap();
            rd.total_scaled_debt_units = rd.total_scaled_debt_units.saturating_sub(repay_scaled);

            let rc = self.reserves.get_mut(&coll_t).unwrap();
            rc.total_scaled_deposit_units = rc
                .total_scaled_deposit_units
                .saturating_sub(seize_scaled_total);
        }

        // Accrue fee to protocol treasury (units of collateral token)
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
#[cfg_attr(feature = "ts-bindings", ts(export))]
enum AaveMsg {
    #[serde(rename = "deposit")]
    Deposit {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount: u128,
    },
    #[serde(rename = "borrow")]
    Borrow {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount: u128,
    },
    #[serde(rename = "repay")]
    Repay {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount: u128,
    },
    #[serde(rename = "withdraw")]
    Withdraw {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount: u128,
    },
    #[serde(rename = "set_price")]
    SetPrice {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        price_e18: u128,
    },
    #[serde(rename = "liquidate")]
    Liquidate {
        target_user: u32,
        debt_token: u32,
        collateral_token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        repay_units: u128,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
struct PriceItem {
    token: u32,
    #[serde(deserialize_with = "de_u128_any")]
    price_e18: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
enum AaveHist {
    // Existing/typical admin ops
    #[serde(rename = "set_price")]
    SetPrice {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        price_e18: u128,
    },
    #[serde(rename = "set_variable_borrow_rate")]
    SetVarRate {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        ray_per_tick: u128,
    },
    #[serde(rename = "add_reserve")]
    AddReserve {
        token: u32,
        ltv_bps: u16,
        liq_threshold_bps: u16,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        price_e18: u128,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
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
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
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
        self.last_events.clear();
        for (_, r) in self.reserves.iter_mut() {
            r.accrue_to(ts);
        }
        self.auto_liquidate_if_needed(ts)
    }

    fn execute(&mut self, ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome> {
        self.last_events.clear();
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
                        out.gas_used = U64S(50_000); // Typical oracle price update gas cost
                        out.events.push(Event::Info(format!(
                            "set_price token={} price_e18={}",
                            token, price_e18
                        )));
                        Ok(out)
                    }

                    AaveMsg::Deposit { token, amount } => {
                        let t = TokenId(token);
                        let r = self
                            .reserves
                            .get(&t)
                            .ok_or_else(|| anyhow::anyhow!("unknown token"))?;
                        print!("r={:?}\n", r);
                        let add_scaled = ray_div(amount, r.liquidity_index_ray);

                        {
                            let p = self.pos_mut(user);
                            let cur = p.deposits_scaled.get(&t).copied().unwrap_or(0);
                            p.deposits_scaled.insert(t, cur.saturating_add(add_scaled));
                        }
                        {
                            let r = self.reserves.get_mut(&t).unwrap();
                            r.total_scaled_deposit_units =
                                r.total_scaled_deposit_units.saturating_add(add_scaled);
                        }

                        out.delta.0.insert(t, -(amount as i128));
                        out.gas_used = U64S(150_000); // Typical AAVE deposit gas cost
                        out.events.push(Event::Info(format!(
                            "deposit token={} amount={}",
                            token, amount
                        )));
                        Ok(out)
                    }

                    AaveMsg::Borrow { token, amount } => {
                        let t_b = TokenId(token);
                        let r_b = self
                            .reserves
                            .get(&t_b)
                            .ok_or_else(|| anyhow::anyhow!("unknown token"))?;

                        let (mut coll_adj, mut debt_val) = (0u128, 0u128);
                        if let Some(pos) = self.users.get(&user) {
                            for (t, s_scaled) in pos.deposits_scaled.iter() {
                                if let Some(r) = self.reserves.get(t) {
                                    let units = ray_mul(*s_scaled, r.liquidity_index_ray);
                                    let val = wad_mul(units, r.cfg.price_e18); // FIX
                                    let adj =
                                        val.saturating_mul(r.cfg.ltv_bps as u128) / 10_000u128;
                                    coll_adj = coll_adj.saturating_add(adj);
                                }
                            }
                            for (t, sdeb) in pos.scaled_debts.iter() {
                                if let Some(r) = self.reserves.get(t) {
                                    let units = ray_mul(*sdeb, r.variable_borrow_index_ray);
                                    let val = wad_mul(units, r.cfg.price_e18); // FIX
                                    debt_val = debt_val.saturating_add(val);
                                }
                            }
                        }
                        let new_borrow_val = wad_mul(amount, r_b.cfg.price_e18); // FIX
                        if debt_val.saturating_add(new_borrow_val) > coll_adj {
                            bail!(
                                "exceeds LTV: debt={} + new={} > coll_adj={}",
                                debt_val,
                                new_borrow_val,
                                coll_adj
                            );
                        }

                        // ---- mutate user + reserve totals (scaled)
                        let p = self.users.entry(user).or_default();
                        let idx = self.reserves.get(&t_b).unwrap().variable_borrow_index_ray;
                        let add_scaled = ray_div(amount, idx);

                        *p.scaled_debts.entry(t_b).or_default() = p
                            .scaled_debts
                            .get(&t_b)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(add_scaled);

                        // bump reserve total scaled debt
                        let rmut = self.reserves.get_mut(&t_b).unwrap();
                        rmut.total_scaled_debt_units =
                            rmut.total_scaled_debt_units.saturating_add(add_scaled);

                        // wallet delta
                        out.delta.0.insert(t_b, amount as i128);
                        out.gas_used = U64S(200_000); // Typical AAVE borrow gas cost
                        out.events.push(Event::Info(format!(
                            "borrow token={} amount={}",
                            token, amount
                        )));
                        Ok(out)
                    }

                    AaveMsg::Repay { token, amount } => {
                        let t = TokenId(token);
                        let idx = self.reserves.get(&t).unwrap().variable_borrow_index_ray;

                        // read current scaled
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

                        // mutate user position
                        {
                            let p = self.pos_mut(user);
                            p.scaled_debts
                                .insert(t, cur_scaled.saturating_sub(pay_scaled));
                        }

                        // reduce reserve total scaled debt
                        {
                            let rmut = self.reserves.get_mut(&t).unwrap();
                            rmut.total_scaled_debt_units =
                                rmut.total_scaled_debt_units.saturating_sub(pay_scaled);
                        }

                        // take from wallet
                        out.delta.0.insert(t, -(pay_units as i128));
                        out.gas_used = U64S(180_000); // Typical AAVE repay gas cost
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
                        let idx = r.liquidity_index_ray;

                        // user scaled -> current units
                        let p_ro = self
                            .users
                            .get(&user)
                            .ok_or_else(|| anyhow::anyhow!("no position"))?;
                        let cur_scaled = p_ro.deposits_scaled.get(&t).copied().unwrap_or(0);
                        let cur_units = ray_mul(cur_scaled, idx);
                        if amount == 0 || amount > cur_units {
                            bail!("withdraw exceeds deposited units");
                        }

                        let (mut debt_val, mut coll_adj) = (0u128, 0u128);
                        {
                            for (tk, s_scaled) in p_ro.deposits_scaled.iter() {
                                if let Some(rr) = self.reserves.get(tk) {
                                    let units = ray_mul(*s_scaled, rr.liquidity_index_ray);
                                    let val = wad_mul(units, rr.cfg.price_e18); // FIX
                                    let adj = val.saturating_mul(rr.cfg.liq_threshold_bps as u128)
                                        / 10_000u128;
                                    coll_adj = coll_adj.saturating_add(adj);
                                }
                            }
                            for (tk, sdeb) in p_ro.scaled_debts.iter() {
                                if let Some(rr) = self.reserves.get(tk) {
                                    let units = ray_mul(*sdeb, rr.variable_borrow_index_ray);
                                    let val = wad_mul(units, rr.cfg.price_e18); // FIX
                                    debt_val = debt_val.saturating_add(val);
                                }
                            }
                        }
                        let req_val = wad_mul(amount, r.cfg.price_e18); // FIX
                        let req_val_adj =
                            req_val.saturating_mul(r.cfg.liq_threshold_bps as u128) / 10_000u128;
                        let allowed_adj = coll_adj.saturating_sub(debt_val);
                        if req_val_adj > allowed_adj {
                            bail!(
                                "withdraw would violate HF: requested_adj={} > allowed_adj={}",
                                req_val_adj,
                                allowed_adj
                            );
                        }

                        // apply
                        let take_scaled = ray_div(amount, idx);
                        {
                            let p = self.pos_mut(user);
                            let cur = p.deposits_scaled.get(&t).copied().unwrap_or(0);
                            p.deposits_scaled.insert(t, cur.saturating_sub(take_scaled));
                        }
                        {
                            let r = self.reserves.get_mut(&t).unwrap();
                            r.total_scaled_deposit_units =
                                r.total_scaled_deposit_units.saturating_sub(take_scaled);
                        }

                        out.delta.0.insert(t, amount as i128);
                        out.gas_used = U64S(160_000); // Typical AAVE withdraw gas cost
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
                        let victim = target_user as UserId;
                        let d_t = TokenId(debt_token);
                        let c_t = TokenId(collateral_token);

                        let (repaid_units, seized_to_liq, _fee_units) =
                            self.liquidate_internal(victim, d_t, c_t, repay_units)?;

                        if repaid_units == 0 || seized_to_liq == 0 {
                            out.events.push(Event::Info("liquidate: no-op".into()));
                            return Ok(out);
                        }

                        // wallet deltas for liquidator (actor)
                        out.delta.0.insert(d_t, -(repaid_units as i128));
                        out.delta.0.insert(c_t, seized_to_liq as i128);
                        out.gas_used = U64S(250_000); // Typical AAVE liquidate gas cost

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
        self.last_events.clear();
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
                    let mut r = Reserve::new(cfg, ts);
                    r.liquidity_index_ray = if r.liquidity_index_ray == 0 {
                        RAY
                    } else {
                        r.liquidity_index_ray
                    };
                    r.variable_borrow_index_ray = if r.variable_borrow_index_ray == 0 {
                        RAY
                    } else {
                        r.variable_borrow_index_ray
                    };
                    self.reserves.insert(t, r);

                    self.last_events.push(format!(
                        "hist:add_reserve token={} liq_idx={} var_idx={}",
                        token, RAY, RAY
                    ));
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
            for (k, s_scaled) in p.deposits_scaled.iter() {
                if let Some(r) = self.reserves.get(k) {
                    let units = ray_mul(*s_scaled, r.liquidity_index_ray);
                    dep.insert(k.0, units.to_string());
                }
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
            "ltv_bps": ltv_bps.to_string(),
            "hf_bps": hf_bps.to_string()
        })
    }

    fn view_market(&self) -> serde_json::Value {
        let mut out = IndexMap::<u32, serde_json::Value>::new();
        for (k, r) in self.reserves.iter() {
            out.insert(
                k.0,
                serde_json::json!({
                    "ltv_bps": r.cfg.ltv_bps.to_string(),
                    "liq_threshold_bps": r.cfg.liq_threshold_bps.to_string(),
                    "price_e18": r.cfg.price_e18.to_string(),
                    "var_borrow_index_ray": r.variable_borrow_index_ray.to_string(),
                    "rate_ray_per_tick": r.cfg.variable_rate_ray_per_tick.to_string(),
                    "liq_fraction_bps": r.cfg.liq_fraction_bps.to_string(),
                    "liq_close_factor_bps": r.cfg.liq_close_factor_bps.to_string(),
                    "liq_bonus_bps": r.cfg.liq_bonus_bps.to_string(),
                    "protocol_fee_bps": r.cfg.protocol_fee_bps.to_string(),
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
