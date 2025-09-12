use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_common::U64S;
use ank_math::{ray_div, ray_mul, RAY};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};
use serde::de::{Deserializer, Error as DeError, Visitor};
use std::fmt;
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct LidoConfig {
    /// Stake in this token (e.g., ETH)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_in: TokenId,
    /// Receive wstETH-like share token (non-rebasing)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_out: TokenId,
    /// Per-tick reward index growth (ray), e.g. 1e21 ≈ 1e-6 per tick
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    pub reward_rate_ray_per_tick: u128,
}

#[derive(Clone, Debug, Default)]
struct State {
    /// underlying units per share, in RAY (starts at 1.0 RAY)
    exchange_rate_ray: u128,
    total_shares: u128,
    user_shares: IndexMap<UserId, u128>,
}

impl State {
    fn new() -> Self {
        Self {
            exchange_rate_ray: RAY,
            ..Default::default()
        }
    }
    fn mint_shares(&mut self, user: UserId, amount_underlying: u128) -> u128 {
        // shares = amount / exchange_rate
        let shares = ray_div(amount_underlying, self.exchange_rate_ray);
        *self.user_shares.entry(user).or_default() = self
            .user_shares
            .get(&user)
            .copied()
            .unwrap_or(0)
            .saturating_add(shares);
        self.total_shares = self.total_shares.saturating_add(shares);
        shares
    }
    fn burn_shares(&mut self, user: UserId, shares: u128) -> Result<u128> {
        let bal = self.user_shares.get(&user).copied().unwrap_or(0);
        if shares == 0 || shares > bal {
            return Err(anyhow!("not enough shares"));
        }
        let amount = ray_mul(shares, self.exchange_rate_ray);
        self.user_shares.insert(user, bal - shares);
        self.total_shares -= shares;
        Ok(amount)
    }
    fn on_tick(&mut self, rate_ray_per_tick: u128) {
        self.exchange_rate_ray = self.exchange_rate_ray.saturating_add(rate_ray_per_tick);
    }
}

#[derive(Default)]
pub struct Lido {
    cfg: LidoConfig,
    st: State,
}

impl Lido {
    pub fn new(cfg: LidoConfig) -> Self {
        Self {
            cfg,
            st: State::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum LidoMsg {
    #[serde(rename = "stake")]
    Stake {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount: u128,
    },
    #[serde(rename = "unstake")]
    Unstake {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        shares: u128,
    },
    #[serde(rename = "wrap")]
    Wrap {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount: u128,
    },
}

fn de_u128_any<'de, D>(d: D) -> std::result::Result<u128, D::Error>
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

impl Protocol for Lido {
    fn id(&self) -> &'static str {
        "lido"
    }

    fn on_tick(&mut self, _ts: Timestamp) -> Result<()> {
        self.st.on_tick(self.cfg.reward_rate_ray_per_tick);
        Ok(())
    }

    fn execute(&mut self, _ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome> {
        let mut out = ExecOutcome::default();
        match action {
            Action::Noop => {
                out.events.push(Event::Info("noop".into()));
            }
            Action::Custom(v) => {
                let msg: LidoMsg = serde_json::from_value(v)?;
                match msg {
                    LidoMsg::Stake { amount } => {
                        // take underlying from wallet; mint shares
                        out.delta.0.insert(self.cfg.token_in, -(amount as i128));
                        let shares = self.st.mint_shares(user, amount);
                        out.delta.0.insert(self.cfg.token_out, shares as i128);
                        out.gas_used = U64S(120_000); // Typical Lido stake gas cost
                        out.events.push(Event::Info(format!(
                            "stake amount={} -> shares={}",
                            amount, shares
                        )));
                    }
                    LidoMsg::Unstake { shares } => {
                        let amount = self.st.burn_shares(user, shares)?;
                        // burn shares, return underlying
                        out.delta.0.insert(self.cfg.token_out, -(shares as i128));
                        out.delta.0.insert(self.cfg.token_in, amount as i128);
                        out.gas_used = U64S(140_000); // Typical Lido unstake gas cost
                        out.events.push(Event::Info(format!(
                            "unstake shares={} -> amount={}",
                            shares, amount
                        )));
                    }
                    LidoMsg::Wrap { amount } => {
                        // For simplicity, wrap is 1:1 - this converts stETH to wstETH
                        // In reality this would be based on exchange rate, but we'll keep it simple
                        out.delta.0.insert(self.cfg.token_in, -(amount as i128));
                        out.delta.0.insert(self.cfg.token_out, amount as i128);
                        out.gas_used = U64S(80_000); // Typical Lido wrap gas cost
                        out.events.push(Event::Info(format!(
                            "wrap amount={}",
                            amount
                        )));
                    }
                }
            }
        }
        Ok(out)
    }

    fn view_user(&self, user: UserId) -> serde_json::Value {
        let sh = self.st.user_shares.get(&user).copied().unwrap_or(0);
        let eq = ray_mul(sh, self.st.exchange_rate_ray);
        serde_json::json!({ "shares": sh.to_string(), "underlying_equiv_units": eq.to_string() })
    }
    fn view_market(&self) -> serde_json::Value {
        serde_json::json!({
            "token_in": self.cfg.token_in.0,
            "token_out": self.cfg.token_out.0,
            "exchange_rate_ray": self.st.exchange_rate_ray.to_string(),
            "reward_rate_ray_per_tick": self.cfg.reward_rate_ray_per_tick.to_string(),
            "total_shares": self.st.total_shares.to_string()
        })
    }

    fn apply_historical(
        &mut self,
        _ts: Timestamp,
        _mh: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        let msg: LidoMsg = serde_json::from_value(payload)?;
        match msg {
            LidoMsg::Stake { amount } => {
                let _ = self.st.mint_shares(0, amount);
            }
            LidoMsg::Unstake { shares } => {
                let _ = self.st.burn_shares(0, shares)?;
            }
            LidoMsg::Wrap { .. } => {
                // No-op for historical application of wrap
            }
        }
        Ok(())
    }
}
