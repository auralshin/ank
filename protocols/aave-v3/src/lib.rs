use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_math::{ray_div, ray_mul, wad_mul, RAY};
use ank_protocol::{Action, Event, ExecOutcome, Protocol}; // WAD not needed

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ReserveConfig {
    pub ltv_bps: u16,                     // 7500 = 75% LTV
    pub liq_threshold_bps: u16,           // 8000 = 80% LT (not enforced yet)
    pub price_e18: u128,                  // token price in 1e18 (e.g., 2000 * 1e18)
    pub variable_rate_ray_per_tick: u128, // per-tick variable borrow rate in 1e27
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
                        let t = TokenId(token);

                        // --- 1) snapshot reserve under a short mutable borrow
                        let (idx, price_e18, ltv_bps) = {
                            let r = self.res_mut(t)?;
                            r.accrue_to(ts);
                            (r.variable_borrow_index_ray, r.cfg.price_e18, r.cfg.ltv_bps)
                        }; // r dropped here

                        // --- 2) read current user state immutably (no mutable borrows active)
                        let (dep_units, cur_scaled) = {
                            if let Some(p) = self.users.get(&user) {
                                (
                                    p.deposits.get(&t).copied().unwrap_or(0),
                                    p.scaled_debts.get(&t).copied().unwrap_or(0),
                                )
                            } else {
                                (0, 0)
                            }
                        };

                        // compute values using the snapshot
                        let dep_val = wad_mul(dep_units, price_e18);
                        let debt_units_now = ray_mul(cur_scaled, idx);
                        let new_debt_units = debt_units_now.saturating_add(amount);
                        let new_debt_val = wad_mul(new_debt_units, price_e18);
                        let max_borrow_val = (dep_val as u128) * (ltv_bps as u128) / 10_000u128;

                        if new_debt_val > max_borrow_val {
                            bail!(
                                "borrow exceeds LTV: req_val={} max_val={}",
                                new_debt_val,
                                max_borrow_val
                            );
                        }

                        // --- 3) now mutate user pos
                        let add_scaled = ray_div(amount, idx);
                        {
                            let p = self.pos_mut(user);
                            *p.scaled_debts.entry(t).or_default() =
                                cur_scaled.saturating_add(add_scaled);
                        }

                        // give tokens to user
                        out.delta.0.insert(t, amount as i128);
                        out.events
                            .push(Event::Info(format!("borrow {:?} {}", t.0, amount)));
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
                }),
            );
        }
        serde_json::json!({ "reserves": out })
    }
}
