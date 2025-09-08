use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::{cmp, f64::consts::E};

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_math::{ray_div, ray_mul, RAY};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};

#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

// ==============================
// Config & State
// ==============================

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct PendleConfig {
    // --- Tokens ---
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_underlying: TokenId, // accounting asset (e.g., ETH)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_sy: TokenId, // standardized yield share
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_pt: TokenId, // principal (share units)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_yt: TokenId, // yield (share units)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_lp: TokenId, // LP token

    // --- Yield accrual for SY (RAY scaled increment per tick) ---
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    pub yield_rate_ray_per_tick: u128,

    // --- Series timing ---
    pub series_start_ts: Timestamp, // series inception (seconds)
    pub maturity_ts: Timestamp,     // PT maturity (inclusive)

    // --- V2 AMM params (Notional-style) ---
    // All are f64 in the engine math; expose as strings in TS if you prefer.
    pub scalar_root: f64, // controls curve steepness at ttm==period
    pub fee_root: f64,    // liquidity fee root (exchange-rate terms)
    pub anchor_init: f64, // initial anchor (exchange-rate baseline)
    pub amm_fee_bps: u32, // (kept for UI parity; not used directly here)
}

#[derive(Default, Clone, Debug)]
struct VaultState {
    // SY exchange rate (RAY): underlying per 1 SY share
    eray: u128,
    // Locked SY & principal corresponding to minted PT
    locked_sy_shares: u128,
    locked_principal_underlying: u128,

    // YT accrual bookkeeping
    treasury_underlying: u128,
    user_yt: IndexMap<UserId, u128>,
    user_yt_paid_eray: IndexMap<UserId, u128>,
    user_yt_accrued: IndexMap<UserId, u128>,

    // PT bookkeeping
    user_pt: IndexMap<UserId, u128>,
    total_pt_shares: u128,
    total_yt_shares: u128,
}

#[derive(Default, Clone, Debug)]
struct V2AmmState {
    // Pool reserves in "shares" (PT and SY)
    reserve_pt: u128,
    reserve_sy: u128,

    // LP accounting (simple pro-rata shares)
    total_lp: u128,
    user_lp: IndexMap<UserId, u128>,

    // AMM params & dynamic state
    anchor: f64,        // current anchor (updates to preserve IR continuity)
    last_ir_ann: f64,   // last mid interest rate (annualized)
    last_ts: Timestamp, // last time we updated anchor/quoted

    // cached / derived
    period_secs: f64, // maturity - series_start
}

#[derive(Default)]
pub struct Pendle {
    cfg: PendleConfig,
    v: VaultState,
    amm: V2AmmState,
}

// ==============================
// Helpers: f64 math & guards
// ==============================

fn as_f(x: u128) -> f64 {
    // safe cast with clamp
    (x.min(u128::from(u64::MAX)) as u64) as f64
}

fn ln(x: f64) -> f64 {
    x.ln()
}

fn now_or(ts: Timestamp, alt: Timestamp) -> Timestamp {
    if ts == 0 {
        alt
    } else {
        ts
    }
}

// ==============================
// Impl
// ==============================

impl Pendle {
    pub fn new(cfg: PendleConfig) -> Self {
        let period = if cfg.maturity_ts > cfg.series_start_ts {
            (cfg.maturity_ts - cfg.series_start_ts) as f64
        } else {
            1.0
        };
        Self {
            amm: V2AmmState {
                anchor: cfg.anchor_init,
                last_ir_ann: 0.0, // will be initialized on first trade by computing from anchor
                last_ts: cfg.series_start_ts,
                period_secs: period,
                ..Default::default()
            },
            v: VaultState {
                eray: RAY, // 1.0
                ..Default::default()
            },
            cfg,
        }
    }

    // ---------- YT settlement ----------
    fn settle_user_yt(&mut self, user: UserId) {
        let yt = *self.v.user_yt.get(&user).unwrap_or(&0);
        let last = *self.v.user_yt_paid_eray.get(&user).unwrap_or(&self.v.eray);
        if yt == 0 {
            self.v.user_yt_paid_eray.insert(user, self.v.eray);
            return;
        }
        if self.v.eray > last {
            let delta = self.v.eray - last;
            let add = ray_mul(yt, delta);
            let cur = *self.v.user_yt_accrued.get(&user).unwrap_or(&0);
            self.v.user_yt_accrued.insert(user, cur.saturating_add(add));
            self.v.user_yt_paid_eray.insert(user, self.v.eray);
        }
    }

    // ==============================
    // V2 AMM: Notional-style logit
    // ==============================

    fn ttm_secs(&self, ts: Timestamp) -> f64 {
        let ttm = if ts >= self.cfg.maturity_ts {
            0
        } else {
            self.cfg.maturity_ts - ts
        };
        ttm as f64
    }

    fn scalar_t(&self, ts: Timestamp) -> f64 {
        // scalar(t) = scalar_root * period / ttm
        let ttm = self.ttm_secs(ts).max(1.0);
        self.cfg.scalar_root * self.amm.period_secs / ttm
    }

    fn fee_t(&self, ts: Timestamp) -> f64 {
        // liquidityFee(t) = fee_root * ttm / period
        let ttm = self.ttm_secs(ts);
        self.cfg.fee_root * (ttm / self.amm.period_secs.max(1.0))
    }

    fn proportion(&self) -> f64 {
        let pt = as_f(self.amm.reserve_pt);
        let sy = as_f(self.amm.reserve_sy);
        let denom = (pt + sy).max(1.0);
        (pt / denom).clamp(1e-18, 1.0 - 1e-18) // avoid 0 or 1
    }

    fn exchange_rate(&self, ts: Timestamp, p: f64, anchor: f64) -> f64 {
        // ExchangeRate (PT per SY) = (1/scalar(t)) * ln(p/(1-p)) + anchor
        let s = self.scalar_t(ts);
        (ln(p / (1.0 - p)) / s) + anchor
    }

    fn ir_ann(&self, ts: Timestamp, p: f64, anchor: f64) -> f64 {
        // InterestRate (annualized proxy) = (ER - 1) * period / ttm
        let er = self.exchange_rate(ts, p, anchor);
        let ttm = self.ttm_secs(ts).max(1.0);
        ((er - 1.0) * (self.amm.period_secs / ttm)).max(0.0)
    }

    fn update_anchor_preserve_ir(&mut self, ts: Timestamp) {
        // Preserve the *last* observed mid interest rate as time passes.
        // anchor_new = 1 + ir * ttm/period - ln(p/(1-p))/scalar(t)
        let p = self.proportion();
        let s = self.scalar_t(ts);
        let ttm = self.ttm_secs(ts).max(1.0);
        let target_ir = self.amm.last_ir_ann.max(0.0);
        self.amm.anchor =
            1.0 + target_ir * (ttm / self.amm.period_secs.max(1.0)) - ln(p / (1.0 - p)) / s;
        self.amm.last_ts = ts;
    }

    fn refresh_last_ir(&mut self, ts: Timestamp) {
        // Recompute mid IR with current anchor at current time.
        let p = self.proportion();
        self.amm.last_ir_ann = self.ir_ann(ts, p, self.amm.anchor);
        self.amm.last_ts = ts;
    }

    // ---- Quotes (no state change) ----

    // direction: PT -> SY (sell PT)
    fn quote_pt_to_sy(&self, ts: Timestamp, pt_in: u128) -> (f64, f64) {
        let p0 = self.proportion();
        let tprop = {
            // tradeProportion = (totalPT + tradeSize) / (totalPT + totalSY)
            let pt = as_f(self.amm.reserve_pt) + as_f(pt_in);
            let sy = as_f(self.amm.reserve_sy);
            (pt / (pt + sy).max(1.0)).clamp(1e-18, 1.0 - 1e-18)
        };
        // trade ER = (1/scalar(t))*ln(tp/(1-tp)) + anchor + liquidityFee(t)
        let er = self.exchange_rate(ts, tprop, self.amm.anchor) + self.fee_t(ts); // fee worsens seller price
        let er_clamped = er.max(1e-9);
        // Output SY = PT_in / ER  (since ER is PT per SY)
        let sy_out = as_f(pt_in) / er_clamped;
        (sy_out, er_clamped)
    }

    // direction: SY -> PT (buy PT)
    fn quote_sy_to_pt(&self, ts: Timestamp, sy_in: u128) -> (f64, f64) {
        // We accept SY_in and approximate with a single-step; for exact “PT size” input,
        // use `quote_pt_for_sy_exact_out` pattern. This matches Notional’s traded ER approximation.
        let pt_guess = {
            // use mid ER at current p (without fee) as an initial guess
            let p_mid = self.proportion();
            let er_mid = self.exchange_rate(ts, p_mid, self.amm.anchor);
            (as_f(sy_in) * er_mid).max(0.0)
        };
        // Buying PT ⇒ tradeSize is NEGATIVE in Notional doc, so use (totalPT - |tradeSize|)
        let tprop = {
            let pt = (as_f(self.amm.reserve_pt) - pt_guess).max(1.0);
            let sy = as_f(self.amm.reserve_sy);
            (pt / (pt + sy).max(1.0)).clamp(1e-18, 1.0 - 1e-18)
        };
        // trade ER = ... - liquidityFee(t)  (buyer gets worse ER)
        let er = (self.exchange_rate(ts, tprop, self.amm.anchor) - self.fee_t(ts)).max(1e-9);
        // PT_out = SY_in * ER
        let pt_out = as_f(sy_in) * er;
        (pt_out, er)
    }

    // ==============================
    // Messages / API
    // ==============================

    fn err_if_matured(&self, ts: Timestamp) -> Result<()> {
        if ts >= self.cfg.maturity_ts {
            Err(anyhow!("market matured"))
        } else {
            Ok(())
        }
    }
}

// ==============================
// Messages
// ==============================

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub enum Msg {
    // ---- SY wrapper ----
    #[serde(rename = "wrap_sy")]
    WrapSy {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_underlying: u128,
    },
    #[serde(rename = "unwrap_sy")]
    UnwrapSy {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        shares: u128,
    },

    // ---- PT/YT mint/claim/redeem ----
    #[serde(rename = "mint")]
    Mint {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_underlying: u128,
    },
    #[serde(rename = "mint_from_sy")]
    MintFromSy {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        sy_shares: u128,
    },
    #[serde(rename = "claim")]
    Claim {},
    #[serde(rename = "redeem_yt")]
    RedeemYt {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        shares: u128,
    },
    #[serde(rename = "redeem_pt")]
    RedeemPt {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        shares: u128,
    },

    // ---- AMM (V2 only) ----
    // PT -> SY: exact PT in
    #[serde(rename = "swap_exact_pt_for_sy")]
    SwapExactPtForSy {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_in_pt: u128,
        #[serde(default)]
        min_out_sy: Option<u128>,
    },
    // SY -> PT: exact SY in (single-step approx, good for sims)
    #[serde(rename = "swap_exact_sy_for_pt")]
    SwapExactSyForPt {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_in_sy: u128,
        #[serde(default)]
        min_out_pt: Option<u128>,
    },

    // ---- YT via flash legs (single-pool pseudo-AMM) ----
    // SY -> YT: flash-mint PT+YT from SY, sell PT->SY in pool, net YT to user
    #[serde(rename = "swap_exact_sy_for_yt")]
    SwapExactSyForYt {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_in_sy: u128,
        #[serde(default)]
        min_out_yt: Option<u128>,
    },
    // YT -> SY: burn YT, flash-ops to source PT, route via pool to SY
    #[serde(rename = "swap_exact_yt_for_sy")]
    SwapExactYtForSy {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        amount_in_yt: u128,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(default)]
        min_out_sy: Option<u128>,
    },

    // ---- LP ----
    #[serde(rename = "lp_add")]
    LpAdd {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        pt_in: u128,
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        sy_in: u128,
    },
    #[serde(rename = "lp_remove")]
    LpRemove {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        lp_shares: u128,
    },

    // ---- Admin ----
    #[serde(rename = "set_rate")]
    SetRate {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        yield_rate_ray_per_tick: u128,
    },
    #[serde(rename = "set_maturity")]
    SetMaturity {
        #[serde(deserialize_with = "de_u128_any")]
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        maturity_ts: u128,
    },
    #[serde(rename = "set_fee_bps")]
    SetFeeBps { fee_bps: u32 },
    #[serde(rename = "set_anchor")]
    SetAnchor { anchor: f64 },
    #[serde(rename = "set_roots")]
    SetRoots { scalar_root: f64, fee_root: f64 },
}

// ----- u128/string de -----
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

// ==============================
// Protocol impl
// ==============================

impl Protocol for Pendle {
    fn id(&self) -> &'static str {
        "pendle_v2"
    }

    fn on_tick(&mut self, ts: Timestamp) -> Result<()> {
        // SY accrual pre-maturity; stream YT treasury from locked SY delta
        if ts < self.cfg.maturity_ts {
            let factor = RAY.saturating_add(self.cfg.yield_rate_ray_per_tick);
            let old = self.v.eray;
            let new = ray_mul(old, factor);
            if new > old && self.v.locked_sy_shares > 0 {
                let delta = new - old;
                let add = ray_mul(self.v.locked_sy_shares, delta);
                self.v.treasury_underlying = self.v.treasury_underlying.saturating_add(add);
            }
            self.v.eray = new;
        }
        Ok(())
    }

    fn execute(&mut self, ts: Timestamp, user: UserId, action: Action) -> Result<ExecOutcome> {
        let mut out = ExecOutcome::default();
        match action {
            Action::Noop => out.events.push(Event::Info("noop".into())),
            Action::Custom(v) => {
                let msg: Msg = serde_json::from_value(v)?;
                match msg {
                    // -------- SY wrapper --------
                    Msg::WrapSy { amount_underlying } => {
                        if amount_underlying == 0 {
                            return Err(anyhow!("amount_underlying=0"));
                        }
                        let shares = ray_div(amount_underlying, self.v.eray);
                        out.delta
                            .0
                            .insert(self.cfg.token_underlying, -(amount_underlying as i128));
                        out.delta.0.insert(self.cfg.token_sy, shares as i128);
                        out.events.push(Event::Info(format!(
                            "wrap_sy {} -> sy_shares={}",
                            amount_underlying, shares
                        )));
                    }
                    Msg::UnwrapSy { shares } => {
                        if shares == 0 {
                            return Err(anyhow!("shares=0"));
                        }
                        let amt = ray_mul(shares, self.v.eray);
                        out.delta.0.insert(self.cfg.token_sy, -(shares as i128));
                        out.delta.0.insert(self.cfg.token_underlying, amt as i128);
                        out.events.push(Event::Info(format!(
                            "unwrap_sy shares={} -> underlying={}",
                            shares, amt
                        )));
                    }

                    // -------- PT/YT mint/claim/redeem --------
                    Msg::Mint { amount_underlying } => {
                        if amount_underlying == 0 {
                            return Err(anyhow!("amount_underlying=0"));
                        }
                        self.settle_user_yt(user);
                        let sy = ray_div(amount_underlying, self.v.eray);

                        self.v.locked_sy_shares = self.v.locked_sy_shares.saturating_add(sy);
                        self.v.locked_principal_underlying = self
                            .v
                            .locked_principal_underlying
                            .saturating_add(amount_underlying);

                        let pt = self
                            .v
                            .user_pt
                            .get(&user)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(sy);
                        let yt = self
                            .v
                            .user_yt
                            .get(&user)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(sy);
                        self.v.user_pt.insert(user, pt);
                        self.v.user_yt.insert(user, yt);
                        self.v.total_pt_shares = self.v.total_pt_shares.saturating_add(sy);
                        self.v.total_yt_shares = self.v.total_yt_shares.saturating_add(sy);
                        self.v.user_yt_paid_eray.insert(user, self.v.eray);

                        out.delta
                            .0
                            .insert(self.cfg.token_underlying, -(amount_underlying as i128));
                        out.delta.0.insert(self.cfg.token_pt, sy as i128);
                        out.delta.0.insert(self.cfg.token_yt, sy as i128);
                        out.events.push(Event::Info(format!(
                            "mint underlying={} -> pt=yt={}",
                            amount_underlying, sy
                        )));
                    }
                    Msg::MintFromSy { sy_shares } => {
                        if sy_shares == 0 {
                            return Err(anyhow!("sy_shares=0"));
                        }
                        self.settle_user_yt(user);
                        let principal = ray_mul(sy_shares, self.v.eray);
                        self.v.locked_sy_shares = self.v.locked_sy_shares.saturating_add(sy_shares);
                        self.v.locked_principal_underlying =
                            self.v.locked_principal_underlying.saturating_add(principal);

                        let pt = self
                            .v
                            .user_pt
                            .get(&user)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(sy_shares);
                        let yt = self
                            .v
                            .user_yt
                            .get(&user)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(sy_shares);
                        self.v.user_pt.insert(user, pt);
                        self.v.user_yt.insert(user, yt);
                        self.v.total_pt_shares = self.v.total_pt_shares.saturating_add(sy_shares);
                        self.v.total_yt_shares = self.v.total_yt_shares.saturating_add(sy_shares);
                        self.v.user_yt_paid_eray.insert(user, self.v.eray);

                        out.delta.0.insert(self.cfg.token_sy, -(sy_shares as i128));
                        out.delta.0.insert(self.cfg.token_pt, sy_shares as i128);
                        out.delta.0.insert(self.cfg.token_yt, sy_shares as i128);
                        out.events.push(Event::Info(format!(
                            "mint_from_sy sy={} -> pt=yt={}",
                            sy_shares, sy_shares
                        )));
                    }
                    Msg::Claim {} => {
                        self.settle_user_yt(user);
                        let accrued = *self.v.user_yt_accrued.get(&user).unwrap_or(&0);
                        if accrued > 0 {
                            let pay = cmp::min(accrued, self.v.treasury_underlying);
                            self.v.treasury_underlying =
                                self.v.treasury_underlying.saturating_sub(pay);
                            self.v.user_yt_accrued.insert(user, accrued - pay);
                            out.delta.0.insert(self.cfg.token_underlying, pay as i128);
                            out.events.push(Event::Info(format!("claim paid={}", pay)));
                        } else {
                            out.events.push(Event::Info("claim paid=0".into()));
                        }
                    }
                    Msg::RedeemYt { shares } => {
                        if shares == 0 {
                            return Err(anyhow!("shares=0"));
                        }
                        self.settle_user_yt(user);
                        let yt = *self.v.user_yt.get(&user).unwrap_or(&0);
                        if shares > yt {
                            return Err(anyhow!("insufficient YT"));
                        }
                        self.v.user_yt.insert(user, yt - shares);
                        self.v.total_yt_shares = self.v.total_yt_shares.saturating_sub(shares);
                        out.delta.0.insert(self.cfg.token_yt, -(shares as i128));
                        // pay any accrued
                        let accrued = *self.v.user_yt_accrued.get(&user).unwrap_or(&0);
                        if accrued > 0 {
                            let pay = cmp::min(accrued, self.v.treasury_underlying);
                            self.v.treasury_underlying =
                                self.v.treasury_underlying.saturating_sub(pay);
                            self.v.user_yt_accrued.insert(user, accrued - pay);
                            out.delta.0.insert(self.cfg.token_underlying, pay as i128);
                        }
                        // optional cleanup
                        if self.v.user_yt.get(&user).copied().unwrap_or(0) == 0 {
                            self.v.user_yt_paid_eray.remove(&user);
                            self.v.user_yt_accrued.remove(&user);
                        }
                        out.events
                            .push(Event::Info(format!("redeem_yt shares={}", shares)));
                    }
                    Msg::RedeemPt { shares } => {
                        if shares == 0 {
                            return Err(anyhow!("shares=0"));
                        }
                        if ts < self.cfg.maturity_ts {
                            return Err(anyhow!("not matured"));
                        }
                        let pt = *self.v.user_pt.get(&user).unwrap_or(&0);
                        if shares > pt {
                            return Err(anyhow!("insufficient PT"));
                        }
                        if self.v.total_pt_shares == 0 {
                            return Err(anyhow!("no PT supply"));
                        }
                        let principal_out = (shares
                            .saturating_mul(self.v.locked_principal_underlying))
                            / self.v.total_pt_shares;
                        self.v.user_pt.insert(user, pt - shares);
                        self.v.total_pt_shares = self.v.total_pt_shares.saturating_sub(shares);
                        self.v.locked_principal_underlying = self
                            .v
                            .locked_principal_underlying
                            .saturating_sub(principal_out);
                        out.delta.0.insert(self.cfg.token_pt, -(shares as i128));
                        out.delta
                            .0
                            .insert(self.cfg.token_underlying, principal_out as i128);
                        out.events.push(Event::Info(format!(
                            "redeem_pt shares={} principal_paid={}",
                            shares, principal_out
                        )));
                    }

                    // -------- V2 AMM Swaps (PT/SY) --------
                    Msg::SwapExactPtForSy {
                        amount_in_pt,
                        min_out_sy,
                    } => {
                        self.err_if_matured(ts)?;
                        if amount_in_pt == 0 {
                            return Err(anyhow!("amount_in_pt=0"));
                        }

                        // Update anchor to preserve interest rate through time
                        self.update_anchor_preserve_ir(ts);

                        let (sy_out_f, er) = self.quote_pt_to_sy(ts, amount_in_pt);
                        if sy_out_f <= 0.0 {
                            return Err(anyhow!("out=0"));
                        }
                        let sy_out = sy_out_f.floor() as u128;

                        if let Some(min) = min_out_sy {
                            if sy_out < min {
                                return Err(anyhow!("slippage: out={} < min_out={}", sy_out, min));
                            }
                        }

                        // Apply reserves (no separate fee balance — fee is in ER shift)
                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_add(amount_in_pt);
                        if sy_out > self.amm.reserve_sy {
                            return Err(anyhow!("insufficient SY liquidity"));
                        }
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_sub(sy_out);

                        // Update last mid IR post-trade
                        self.refresh_last_ir(ts);

                        out.delta
                            .0
                            .insert(self.cfg.token_pt, -(amount_in_pt as i128));
                        out.delta.0.insert(self.cfg.token_sy, sy_out as i128);
                        out.events.push(Event::Info(format!(
                            "swap_pt_for_sy in_pt={} out_sy={} er={:.9}",
                            amount_in_pt, sy_out, er
                        )));
                    }
                    Msg::SwapExactSyForPt {
                        amount_in_sy,
                        min_out_pt,
                    } => {
                        self.err_if_matured(ts)?;
                        if amount_in_sy == 0 {
                            return Err(anyhow!("amount_in_sy=0"));
                        }

                        self.update_anchor_preserve_ir(ts);
                        let (pt_out_f, er) = self.quote_sy_to_pt(ts, amount_in_sy);
                        if pt_out_f <= 0.0 {
                            return Err(anyhow!("out=0"));
                        }
                        let pt_out = pt_out_f.floor() as u128;

                        if let Some(min) = min_out_pt {
                            if pt_out < min {
                                return Err(anyhow!("slippage: out={} < min_out={}", pt_out, min));
                            }
                        }

                        // Apply reserves
                        if pt_out > self.amm.reserve_pt {
                            return Err(anyhow!("insufficient PT liquidity"));
                        }
                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_sub(pt_out);
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_add(amount_in_sy);

                        self.refresh_last_ir(ts);

                        out.delta
                            .0
                            .insert(self.cfg.token_sy, -(amount_in_sy as i128));
                        out.delta.0.insert(self.cfg.token_pt, pt_out as i128);
                        out.events.push(Event::Info(format!(
                            "swap_sy_for_pt in_sy={} out_pt={} er={:.9}",
                            amount_in_sy, pt_out, er
                        )));
                    }

                    // -------- YT via flash legs --------
                    Msg::SwapExactSyForYt {
                        amount_in_sy,
                        min_out_yt,
                    } => {
                        self.err_if_matured(ts)?;
                        if amount_in_sy == 0 {
                            return Err(anyhow!("amount_in_sy=0"));
                        }

                        // 1) Temp mint PT+YT from SY at current ERAY (internal leg)
                        let tmp_shares = amount_in_sy; // 1:1 share units vs SY in your model
                                                       // 2) Sell PT -> SY in pool to recover some SY
                        self.update_anchor_preserve_ir(ts);
                        let (sy_from_sell_f, _er) = self.quote_pt_to_sy(ts, tmp_shares);
                        let sy_from_sell = sy_from_sell_f.floor() as u128;

                        // 3) Net SY spent = amount_in_sy - sy_from_sell  (>=0 expected)
                        let net_sy_spent = amount_in_sy.saturating_sub(sy_from_sell);

                        // 4) User receives YT = tmp_shares, PT sold
                        // Apply pool state & user balances:
                        // pool: +PT (tmp_shares), -SY (sy_from_sell)
                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_add(tmp_shares);
                        if sy_from_sell > self.amm.reserve_sy {
                            return Err(anyhow!("insufficient SY liquidity"));
                        }
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_sub(sy_from_sell);

                        // wallet deltas
                        out.delta
                            .0
                            .insert(self.cfg.token_sy, -(net_sy_spent as i128)); // user's actual SY cost
                        out.delta.0.insert(self.cfg.token_yt, tmp_shares as i128);

                        // refresh IR
                        self.refresh_last_ir(ts);

                        if let Some(min) = min_out_yt {
                            if tmp_shares < min {
                                return Err(anyhow!(
                                    "slippage: out={} < min_out={}",
                                    tmp_shares,
                                    min
                                ));
                            }
                        }

                        out.events.push(Event::Info(format!(
                            "swap_sy_for_yt in_sy={} out_yt={} sy_rebated={}",
                            amount_in_sy, tmp_shares, sy_from_sell
                        )));
                    }
                    Msg::SwapExactYtForSy {
                        amount_in_yt,
                        min_out_sy,
                    } => {
                        self.err_if_matured(ts)?;
                        if amount_in_yt == 0 {
                            return Err(anyhow!("amount_in_yt=0"));
                        }

                        // Burn user's YT and source SY via pool using a flash PT leg.
                        // Intuition: offset YT with flash-minted YT, then sell the matching PT for SY.
                        self.update_anchor_preserve_ir(ts);
                        let (sy_from_sell_f, _er) = self.quote_pt_to_sy(ts, amount_in_yt);
                        let sy_from_sell = sy_from_sell_f.floor() as u128;

                        // pool moves
                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_add(amount_in_yt);
                        if sy_from_sell > self.amm.reserve_sy {
                            return Err(anyhow!("insufficient SY liquidity"));
                        }
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_sub(sy_from_sell);

                        self.refresh_last_ir(ts);

                        // wallet: burn YT, credit SY
                        out.delta
                            .0
                            .insert(self.cfg.token_yt, -(amount_in_yt as i128));
                        out.delta.0.insert(self.cfg.token_sy, sy_from_sell as i128);

                        if let Some(min) = min_out_sy {
                            if sy_from_sell < min {
                                return Err(anyhow!(
                                    "slippage: out={} < min_out={}",
                                    sy_from_sell,
                                    min
                                ));
                            }
                        }

                        out.events.push(Event::Info(format!(
                            "swap_yt_for_sy in_yt={} out_sy={}",
                            amount_in_yt, sy_from_sell
                        )));
                    }

                    // -------- LP --------
                    Msg::LpAdd { pt_in, sy_in } => {
                        if pt_in == 0 || sy_in == 0 {
                            return Err(anyhow!("lp_add requires pt_in>0 and sy_in>0"));
                        }
                        let lp_out = if self.amm.total_lp == 0 {
                            // bootstrap: geometric mean
                            let prod = (as_f(pt_in) * as_f(sy_in)).sqrt();
                            prod.floor() as u128
                        } else {
                            let lp1 = (as_f(pt_in) * as_f(self.amm.total_lp)
                                / as_f(self.amm.reserve_pt))
                            .floor() as u128;
                            let lp2 = (as_f(sy_in) * as_f(self.amm.total_lp)
                                / as_f(self.amm.reserve_sy))
                            .floor() as u128;
                            lp1.min(lp2)
                        };
                        if lp_out == 0 {
                            return Err(anyhow!("lp_out=0"));
                        }

                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_add(pt_in);
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_add(sy_in);
                        self.amm.total_lp = self.amm.total_lp.saturating_add(lp_out);
                        let cur = *self.amm.user_lp.get(&user).unwrap_or(&0);
                        self.amm.user_lp.insert(user, cur.saturating_add(lp_out));

                        out.delta.0.insert(self.cfg.token_pt, -(pt_in as i128));
                        out.delta.0.insert(self.cfg.token_sy, -(sy_in as i128));
                        out.delta.0.insert(self.cfg.token_lp, lp_out as i128);
                        out.events.push(Event::Info(format!(
                            "lp_add pt_in={} sy_in={} lp_out={}",
                            pt_in, sy_in, lp_out
                        )));
                    }
                    Msg::LpRemove { lp_shares } => {
                        if lp_shares == 0 || lp_shares > self.amm.total_lp {
                            return Err(anyhow!("invalid lp_shares"));
                        }
                        let cur = *self.amm.user_lp.get(&user).unwrap_or(&0);
                        if lp_shares > cur {
                            return Err(anyhow!("insufficient LP"));
                        }

                        let pt_out = (as_f(self.amm.reserve_pt) * as_f(lp_shares)
                            / as_f(self.amm.total_lp))
                        .floor() as u128;
                        let sy_out = (as_f(self.amm.reserve_sy) * as_f(lp_shares)
                            / as_f(self.amm.total_lp))
                        .floor() as u128;

                        self.amm.total_lp = self.amm.total_lp.saturating_sub(lp_shares);
                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_sub(pt_out);
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_sub(sy_out);
                        self.amm.user_lp.insert(user, cur - lp_shares);

                        out.delta.0.insert(self.cfg.token_lp, -(lp_shares as i128));
                        out.delta.0.insert(self.cfg.token_pt, pt_out as i128);
                        out.delta.0.insert(self.cfg.token_sy, sy_out as i128);
                        out.events.push(Event::Info(format!(
                            "lp_remove lp_shares={} -> pt_out={} sy_out={}",
                            lp_shares, pt_out, sy_out
                        )));
                    }

                    // -------- Admin --------
                    Msg::SetRate {
                        yield_rate_ray_per_tick,
                    } => {
                        self.cfg.yield_rate_ray_per_tick = yield_rate_ray_per_tick;
                        out.events
                            .push(Event::Info(format!("set_rate {}", yield_rate_ray_per_tick)));
                    }
                    Msg::SetMaturity { maturity_ts } => {
                        self.cfg.maturity_ts = maturity_ts as u64;
                        self.amm.period_secs = self
                            .cfg
                            .maturity_ts
                            .saturating_sub(self.cfg.series_start_ts)
                            .max(1) as f64;
                        out.events
                            .push(Event::Info(format!("set_maturity ts={}", maturity_ts)));
                    }
                    Msg::SetFeeBps { fee_bps } => {
                        self.cfg.amm_fee_bps = fee_bps;
                        out.events
                            .push(Event::Info(format!("set_fee_bps={}", fee_bps)));
                    }
                    Msg::SetAnchor { anchor } => {
                        self.amm.anchor = anchor;
                        self.refresh_last_ir(ts);
                        out.events
                            .push(Event::Info(format!("set_anchor={:.9}", anchor)));
                    }
                    Msg::SetRoots {
                        scalar_root,
                        fee_root,
                    } => {
                        self.cfg.scalar_root = scalar_root.max(1e-9);
                        self.cfg.fee_root = fee_root.max(0.0);
                        self.refresh_last_ir(ts);
                        out.events.push(Event::Info(format!(
                            "set_roots scalar_root={:.9} fee_root={:.9}",
                            self.cfg.scalar_root, self.cfg.fee_root
                        )));
                    }
                }
            }
        }
        Ok(out)
    }

    fn view_user(&self, user: UserId) -> serde_json::Value {
        serde_json::json!({
            "pt_shares": self.v.user_pt.get(&user).copied().unwrap_or(0).to_string(),
            "yt_shares": self.v.user_yt.get(&user).copied().unwrap_or(0).to_string(),
            "yt_accrued_underlying": self.v.user_yt_accrued.get(&user).copied().unwrap_or(0).to_string(),
            "yt_paid_eray": self.v.user_yt_paid_eray.get(&user).copied().unwrap_or(self.v.eray).to_string(),
            "lp_shares": self.amm.user_lp.get(&user).copied().unwrap_or(0).to_string(),
        })
    }

    fn view_market(&self) -> serde_json::Value {
        let p = self.proportion();
        let ts = self.amm.last_ts;
        let er = self.exchange_rate(ts, p, self.amm.anchor);
        serde_json::json!({
            "eray": self.v.eray.to_string(),
            "yield_rate_ray_per_tick": self.cfg.yield_rate_ray_per_tick.to_string(),
            "series_start_ts": self.cfg.series_start_ts,
            "maturity_ts": self.cfg.maturity_ts,
            "locked_sy_shares": self.v.locked_sy_shares.to_string(),
            "locked_principal_underlying": self.v.locked_principal_underlying.to_string(),
            "treasury_underlying": self.v.treasury_underlying.to_string(),
            "amm": {
                "reserve_sy": self.amm.reserve_sy.to_string(),
                "reserve_pt": self.amm.reserve_pt.to_string(),
                "total_lp": self.amm.total_lp.to_string(),
                "anchor": format!("{:.9}", self.amm.anchor),
                "mid_exchange_rate": format!("{:.9}", er),
                "mid_ir_ann": format!("{:.9}", self.amm.last_ir_ann),
                "scalar_root": format!("{:.9}", self.cfg.scalar_root),
                "fee_root": format!("{:.9}", self.cfg.fee_root),
                "period_secs": format!("{:.0}", self.amm.period_secs),
            }
        })
    }

    fn apply_historical(
        &mut self,
        ts: Timestamp,
        _hint: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        // Accept admin ops via replay; rate, maturity, fee roots, anchor. You can also reseed reserves here if desired.
        if let Ok(Msg::SetRate {
            yield_rate_ray_per_tick,
        }) = serde_json::from_value::<Msg>(payload.clone())
        {
            self.cfg.yield_rate_ray_per_tick = yield_rate_ray_per_tick;
            return Ok(());
        }
        if let Ok(Msg::SetMaturity { maturity_ts }) = serde_json::from_value::<Msg>(payload.clone())
        {
            self.cfg.maturity_ts = maturity_ts as u64;
            self.amm.period_secs = (self.cfg.maturity_ts - self.cfg.series_start_ts).max(1) as f64;
            return Ok(());
        }
        if let Ok(Msg::SetFeeBps { fee_bps }) = serde_json::from_value::<Msg>(payload.clone()) {
            self.cfg.amm_fee_bps = fee_bps;
            return Ok(());
        }
        if let Ok(Msg::SetAnchor { anchor }) = serde_json::from_value::<Msg>(payload.clone()) {
            self.amm.anchor = anchor;
            self.refresh_last_ir(now_or(ts, self.amm.last_ts));
            return Ok(());
        }
        if let Ok(Msg::SetRoots {
            scalar_root,
            fee_root,
        }) = serde_json::from_value::<Msg>(payload.clone())
        {
            self.cfg.scalar_root = scalar_root.max(1e-9);
            self.cfg.fee_root = fee_root.max(0.0);
            self.refresh_last_ir(now_or(ts, self.amm.last_ts));
            return Ok(());
        }
        Ok(())
    }
}
