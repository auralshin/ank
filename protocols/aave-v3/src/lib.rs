use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_math::{ray_div, ray_mul, wad_mul, RAY};
use ank_protocol::{Action, Event, ExecOutcome, Protocol}; // WAD not needed

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ReserveConfig {
    pub ltv_bps: u16,
    pub liq_threshold_bps: u16,
    pub price_e18: u128,
    pub variable_rate_ray_per_tick: u128,
    pub liq_fraction_bps: u16, // NEW: fraction of debt liquidated when HF<1.0 (e.g., 5000=50%)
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
    fn units_to_value_e18(&self, units: u128) -> u128 {
        wad_mul(units, self.cfg.price_e18)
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
}

impl AaveV3 {
    pub fn with_token(token: TokenId, cfg: ReserveConfig) -> Self {
        let mut me = Self::default();
        me.reserves.insert(token, Reserve::new(cfg));
        me
    }
    fn pos_mut(&mut self, u: UserId) -> &mut UserPos {
        self.users.entry(u).or_default()
    }
    fn res_mut(&mut self, t: TokenId) -> Result<&mut Reserve> {
        self.reserves
            .get_mut(&t)
            .ok_or_else(|| anyhow::anyhow!("unknown reserve {:?}", t.0))
    }
    pub fn add_token(&mut self, token: TokenId, cfg: ReserveConfig) {
        self.reserves.insert(token, Reserve::new(cfg));
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
enum AaveMsg {
    #[serde(rename = "deposit")]
    Deposit {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
    #[serde(rename = "borrow")]
    Borrow {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
    #[serde(rename = "repay")]
    Repay {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
    #[serde(rename = "set_price")]
    SetPrice {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        price_e18: u128,
    },
    #[serde(rename = "withdraw")]
    Withdraw {
        token: u32,
        #[serde(deserialize_with = "de_u128_any")]
        amount: u128,
    },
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

        // simple single-asset model: check each (user, token) pair
        for (u, p) in self.users.iter_mut() {
            for (t, dep_units) in p.deposits.clone() {
                let r = match self.reserves.get(&t) {
                    Some(x) => x,
                    None => continue,
                };
                let price = r.cfg.price_e18;
                let lt_bps = r.cfg.liq_threshold_bps as u128;

                let scaled = p.scaled_debts.get(&t).copied().unwrap_or(0);
                if scaled == 0 {
                    continue;
                }
                let debt_units = ank_math::ray_mul(scaled, r.variable_borrow_index_ray);

                let dep_val = ank_math::wad_mul(dep_units, price);
                let debt_val = ank_math::wad_mul(debt_units, price);
                if debt_val == 0 {
                    continue;
                }
                let hf_num = dep_val.saturating_mul(lt_bps) / 10_000u128;
                let hf_lt_one = hf_num < debt_val;

                if hf_lt_one {
                    // repay fraction of debt (min with deposits)
                    let frac = r.cfg.liq_fraction_bps as u128;
                    let repay_units =
                        core::cmp::min(debt_units.saturating_mul(frac) / 10_000u128, dep_units);
                    if repay_units > 0 {
                        // reduce scaled debt by repay_units / idx
                        let idx = r.variable_borrow_index_ray;
                        let repay_scaled = ank_math::ray_div(repay_units, idx);
                        let cur_scaled = p.scaled_debts.get(&t).copied().unwrap_or(0);
                        p.scaled_debts
                            .insert(t, cur_scaled.saturating_sub(repay_scaled));
                        // seize deposits
                        let cur_dep = p.deposits.get(&t).copied().unwrap_or(0);
                        p.deposits.insert(t, cur_dep.saturating_sub(repay_units));
                        self.last_events.push(format!(
                            "liquidation u={} token={} repay_units={}",
                            u, t.0, repay_units
                        ));
                    }
                }
            }
        }
        Ok(())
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
                        // mutate user pos only (no other borrows active)
                        let p = self.pos_mut(user);
                        *p.deposits.entry(t).or_default() = p
                            .deposits
                            .get(&t)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(amount);
                        // take from wallet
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
                                    let val = ank_math::wad_mul(*units, r.cfg.price_e18);
                                    let adj =
                                        (val.saturating_mul(r.cfg.ltv_bps as u128)) / 10_000u128;
                                    coll_adj = coll_adj.saturating_add(adj);
                                }
                            }
                            // debts
                            for (t, scaled) in pos.scaled_debts.iter() {
                                if let Some(r) = self.reserves.get(t) {
                                    let units =
                                        ank_math::ray_mul(*scaled, r.variable_borrow_index_ray);
                                    let val = ank_math::wad_mul(units, r.cfg.price_e18);
                                    debt_val = debt_val.saturating_add(val);
                                }
                            }
                        }
                        let new_borrow_val = ank_math::wad_mul(amount, r_b.cfg.price_e18);
                        if debt_val.saturating_add(new_borrow_val) > coll_adj {
                            anyhow::bail!(
                                "exceeds LTV: debt={} + new={} > coll_adj={}",
                                debt_val,
                                new_borrow_val,
                                coll_adj
                            );
                        }

                        // proceed with borrow (existing path): add scaled debt units for t_b and credit wallet
                        let p = self.users.entry(user).or_default();
                        let idx = self.reserves.get(&t_b).unwrap().variable_borrow_index_ray;
                        let add_scaled = ank_math::ray_div(amount, idx);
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
                            p.scaled_debts.insert(t, cur_scaled - pay_scaled);
                        }
                        // take from wallet
                        out.delta.0.insert(t, -(pay_units as i128));
                        out.events
                            .push(Event::Info(format!("repay {:?} {}", t.0, pay_units)));
                        Ok(out)
                    }
                    AaveMsg::Withdraw { token, amount } => {
                        use ank_math::WAD;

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
                            anyhow::bail!("withdraw exceeds deposited units");
                        }

                        // 2) Compute current debt value and current adjusted collateral value (using liq_threshold)
                        let mut debt_val: u128 = 0;
                        let mut coll_adj: u128 = 0;

                        // deposits → adjusted by liq_threshold_bps
                        for (tk, units) in p.deposits.iter() {
                            if let Some(rr) = self.reserves.get(tk) {
                                let val = ank_math::wad_mul(*units, rr.cfg.price_e18);
                                let adj = val.saturating_mul(rr.cfg.liq_threshold_bps as u128)
                                    / 10_000u128;
                                coll_adj = coll_adj.saturating_add(adj);
                            }
                        }
                        // debts → full value
                        for (tk, scaled) in p.scaled_debts.iter() {
                            if let Some(rr) = self.reserves.get(tk) {
                                let units =
                                    ank_math::ray_mul(*scaled, rr.variable_borrow_index_ray);
                                let val = ank_math::wad_mul(units, rr.cfg.price_e18);
                                debt_val = debt_val.saturating_add(val);
                            }
                        }

                        // 3) Max value we can remove from adjusted collateral without HF<1:
                        //    We need (coll_adj' >= debt_val) ⇒ coll_adj - removed_adj >= debt_val
                        //    removed_adj_max = coll_adj - debt_val  (floored at 0)
                        let removed_adj_max = coll_adj.saturating_sub(debt_val);

                        // 4) Requested withdrawal "amount" has value V = amount * price.
                        //    Its adjusted value impact = V * lt / 10_000.
                        let req_val = ank_math::wad_mul(amount, r.cfg.price_e18);
                        let req_val_adj =
                            req_val.saturating_mul(r.cfg.liq_threshold_bps as u128) / 10_000u128;

                        if req_val_adj > removed_adj_max {
                            anyhow::bail!(
                                "withdraw would violate HF: requested_adj={} > allowed_adj={}",
                                req_val_adj,
                                removed_adj_max
                            );
                        }

                        // 5) Apply: reduce user deposits, credit wallet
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
                }
            }
        }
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
        serde_json::json!({ "deposits": dep, "debts": debt })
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
                    "liq_fraction_bps": r.cfg.liq_fraction_bps,
                }),
            );
        }
        serde_json::json!({ "reserves": out, "last_events": self.last_events })
    }
}
