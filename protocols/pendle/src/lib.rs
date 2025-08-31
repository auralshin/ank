use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::cmp;

use ank_accounting::{Timestamp, TokenId, UserId};
use ank_math::{ray_div, ray_mul, RAY};
use ank_protocol::{Action, Event, ExecOutcome, Protocol};

#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/pendle/PendleConfig.d.ts")
)]
pub struct PendleConfig {
    /// Underlying token (e.g., ETH)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_underlying: TokenId,
    /// SY share token (non-rebasing; underlying per share = eray / RAY)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_sy: TokenId,
    /// Principal Token shares (match SY share units at mint time)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_pt: TokenId,
    /// Yield Token shares (match SY share units at mint time)
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_yt: TokenId,
    /// LP token for PT↔SY AMM
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub token_lp: TokenId,

    /// Accrual rate per tick for SY exchange rate (RAY-scaled increment)
    /// new_eray = ray_mul(old_eray, RAY + yield_rate_ray_per_tick)
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    pub yield_rate_ray_per_tick: u128,

    /// Maturity timestamp (inclusive): PT redeemable (principal) at/after this
    pub maturity_ts: Timestamp,

    /// AMM fee in basis points (applied to input amount)
    pub amm_fee_bps: u32,
}

#[derive(Default, Clone, Debug)]
struct VaultState {
    /// SY exchange rate: underlying per 1 SY share, RAY-scaled (starts at RAY)
    eray: u128,
    /// Total SY shares locked in the vault when minting PT+YT
    locked_sy_shares: u128,
    /// Total principal (in underlying) corresponding to minted PT, to be paid at maturity
    locked_principal_underlying: u128,

    // YT accrual bookkeeping
    /// Treasury of underlying accrued from SY growth on locked shares (pays YT claims)
    treasury_underlying: u128,
    /// Per-user YT shares
    user_yt: IndexMap<UserId, u128>,
    /// Per-user last paid ERAY checkpoint
    user_yt_paid_eray: IndexMap<UserId, u128>,
    /// Per-user accrued (but unclaimed) yield in underlying
    user_yt_accrued: IndexMap<UserId, u128>,

    // PT bookkeeping
    user_pt: IndexMap<UserId, u128>,
    total_pt_shares: u128,
    total_yt_shares: u128,
}

#[derive(Default, Clone, Debug)]
struct AmmState {
    reserve_sy: u128, // SY shares
    reserve_pt: u128, // PT shares
    total_lp: u128,
    user_lp: IndexMap<UserId, u128>,
}

#[derive(Default)]
pub struct Pendle {
    cfg: PendleConfig,
    v: VaultState,
    amm: AmmState,
}

impl Pendle {
    pub fn new(cfg: PendleConfig) -> Self {
        Self {
            cfg,
            v: VaultState {
                eray: RAY, // 1.0
                ..Default::default()
            },
            ..Default::default()
        }
    }

    // ---------- YT settlement helpers ----------

    fn settle_user_yt(&mut self, user: UserId) {
        let yt = *self.v.user_yt.get(&user).unwrap_or(&0);
        let last = *self.v.user_yt_paid_eray.get(&user).unwrap_or(&self.v.eray);
        if yt == 0 {
            // Nothing to accrue; just sync checkpoint
            self.v.user_yt_paid_eray.insert(user, self.v.eray);
            return;
        }
        if self.v.eray > last {
            let delta_eray = self.v.eray - last;
            // Accrued underlying = yt_shares * delta_eray / RAY
            let add = ray_mul(yt, delta_eray);
            let cur = *self.v.user_yt_accrued.get(&user).unwrap_or(&0);
            self.v.user_yt_accrued.insert(user, cur.saturating_add(add));
            self.v.user_yt_paid_eray.insert(user, self.v.eray);
        }
    }

    // ---------- AMM math ----------

    fn fee_net(&self, amount_in: u128) -> (u128, u128) {
        let fee = (amount_in.saturating_mul(self.cfg.amm_fee_bps as u128)) / 10_000u128;
        let net = amount_in.saturating_sub(fee);
        (net, fee)
    }

    // x*y=k (all in "shares" units), return (amount_out, new_x, new_y)
    fn xyk_out(x: u128, y: u128, amount_in_net: u128) -> (u128, u128, u128) {
        if x == 0 || y == 0 || amount_in_net == 0 {
            return (0, x, y);
        }
        let new_x = x.saturating_add(amount_in_net);
        let k = x.saturating_mul(y);
        let new_y = if new_x == 0 { 0 } else { k / new_x };
        let out = y.saturating_sub(new_y);
        (out, new_x, new_y)
    }

    fn sqrt_u128(n: u128) -> u128 {
        if n == 0 {
            return 0;
        }
        // integer sqrt via Newton
        let mut x0 = n;
        let mut x1 = (x0 + n / x0) >> 1;
        while x1 < x0 {
            x0 = x1;
            x1 = (x0 + n / x0) >> 1;
        }
        x0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(
    feature = "ts-bindings",
    ts(export, export_to = "../../bindings/types/pendle/PendleAction.d.ts")
)]
pub enum Msg {
    // ---- User-level SY wrapper ----
    #[serde(rename = "wrap_sy")]
    WrapSy {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount_underlying: u128,
    },
    #[serde(rename = "unwrap_sy")]
    UnwrapSy {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        shares: u128,
    },

    // ---- PT/YT mint/redeem/claim ----
    #[serde(rename = "mint")]
    Mint {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount_underlying: u128,
    },
    #[serde(rename = "mint_from_sy")]
    MintFromSy {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        sy_shares: u128,
    },
    #[serde(rename = "claim")]
    Claim {},
    #[serde(rename = "redeem_yt")]
    RedeemYt {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        shares: u128,
    },
    #[serde(rename = "redeem_pt")]
    RedeemPt {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        shares: u128,
    },

    // ---- AMM: PT <-> SY ----
    #[serde(rename = "lp_add")]
    LpAdd {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        pt_in: u128,
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        sy_in: u128,
    },
    #[serde(rename = "lp_remove")]
    LpRemove {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        lp_shares: u128,
    },
    #[serde(rename = "swap_exact_pt_for_sy")]
    SwapExactPtForSy {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount_in: u128,
        #[serde(default)]
        min_out: Option<u128>,
    },
    #[serde(rename = "swap_exact_sy_for_pt")]
    SwapExactSyForPt {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        amount_in: u128,
        #[serde(default)]
        min_out: Option<u128>,
    },

    // ---- Admin ----
    #[serde(rename = "set_rate")]
    SetRate {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        yield_rate_ray_per_tick: u128,
    },
    #[serde(rename = "set_maturity")]
    SetMaturity {
        #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
        #[serde(deserialize_with = "de_u128_any")]
        maturity_ts: u128,
    },
    #[serde(rename = "set_fee_bps")]
    SetFeeBps { fee_bps: u32 },
}

// u128/string deserializer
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

impl Protocol for Pendle {
    fn id(&self) -> &'static str {
        "pendle"
    }

    fn on_tick(&mut self, ts: Timestamp) -> Result<()> {
        // Accrue SY exchange rate before maturity
        if ts < self.cfg.maturity_ts {
            let factor = RAY.saturating_add(self.cfg.yield_rate_ray_per_tick);
            let old = self.v.eray;
            let new = ray_mul(old, factor);
            // Treasury receives delta-yield on locked SY shares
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
            Action::Noop => {
                out.events.push(Event::Info("noop".into()));
            }
            Action::Custom(v) => {
                let msg: Msg = serde_json::from_value(v)?;
                match msg {
                    // ---------- SY wrapper ----------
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
                            "wrap_sy amount_underlying={} -> sy_shares={}",
                            amount_underlying, shares
                        )));
                    }
                    Msg::UnwrapSy { shares } => {
                        if shares == 0 {
                            return Err(anyhow!("shares=0"));
                        }
                        let amount_underlying = ray_mul(shares, self.v.eray);
                        out.delta.0.insert(self.cfg.token_sy, -(shares as i128));
                        out.delta
                            .0
                            .insert(self.cfg.token_underlying, amount_underlying as i128);
                        out.events.push(Event::Info(format!(
                            "unwrap_sy shares={} -> amount_underlying={}",
                            shares, amount_underlying
                        )));
                    }

                    // ---------- PT/YT mint/claim/redeem ----------
                    Msg::Mint { amount_underlying } => {
                        if amount_underlying == 0 {
                            return Err(anyhow!("amount_underlying=0"));
                        }
                        self.settle_user_yt(user);
                        // Convert to SY shares at current ERAY and lock
                        let sy_shares = ray_div(amount_underlying, self.v.eray);
                        self.v.locked_sy_shares = self.v.locked_sy_shares.saturating_add(sy_shares);
                        self.v.locked_principal_underlying = self
                            .v
                            .locked_principal_underlying
                            .saturating_add(amount_underlying);

                        // Mint PT + YT (1 share each per locked SY share)
                        let pt = self.v.user_pt.get(&user).copied().unwrap_or(0);
                        self.v.user_pt.insert(user, pt.saturating_add(sy_shares));
                        self.v.total_pt_shares = self.v.total_pt_shares.saturating_add(sy_shares);

                        let yt = self.v.user_yt.get(&user).copied().unwrap_or(0);
                        self.v.user_yt.insert(user, yt.saturating_add(sy_shares));
                        self.v.total_yt_shares = self.v.total_yt_shares.saturating_add(sy_shares);
                        // New YT starts accruing from now
                        self.v.user_yt_paid_eray.insert(user, self.v.eray);

                        // Wallet: spend underlying, receive PT+YT
                        out.delta
                            .0
                            .insert(self.cfg.token_underlying, -(amount_underlying as i128));
                        out.delta.0.insert(self.cfg.token_pt, sy_shares as i128);
                        out.delta.0.insert(self.cfg.token_yt, sy_shares as i128);

                        out.events.push(Event::Info(format!(
                            "mint underlying={} -> pt_shares={} yt_shares={}",
                            amount_underlying, sy_shares, sy_shares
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

                        let pt = self.v.user_pt.get(&user).copied().unwrap_or(0);
                        self.v.user_pt.insert(user, pt.saturating_add(sy_shares));
                        self.v.total_pt_shares = self.v.total_pt_shares.saturating_add(sy_shares);

                        let yt = self.v.user_yt.get(&user).copied().unwrap_or(0);
                        self.v.user_yt.insert(user, yt.saturating_add(sy_shares));
                        self.v.total_yt_shares = self.v.total_yt_shares.saturating_add(sy_shares);
                        self.v.user_yt_paid_eray.insert(user, self.v.eray);

                        // Wallet: spend SY, receive PT+YT
                        out.delta.0.insert(self.cfg.token_sy, -(sy_shares as i128));
                        out.delta.0.insert(self.cfg.token_pt, sy_shares as i128);
                        out.delta.0.insert(self.cfg.token_yt, sy_shares as i128);

                        out.events.push(Event::Info(format!(
                            "mint_from_sy sy_shares={} -> pt={} yt={}",
                            sy_shares, sy_shares, sy_shares
                        )));
                    }
                    Msg::Claim {} => {
                        self.settle_user_yt(user);
                        let accrued = *self.v.user_yt_accrued.get(&user).unwrap_or(&0);
                        if accrued > 0 {
                            // Pay from treasury (conservative: cap by treasury)
                            let pay = cmp::min(accrued, self.v.treasury_underlying);
                            self.v.treasury_underlying =
                                self.v.treasury_underlying.saturating_sub(pay);
                            self.v.user_yt_accrued.insert(user, accrued - pay);

                            out.delta.0.insert(self.cfg.token_underlying, pay as i128);
                        }
                        out.events
                            .push(Event::Info(format!("claim accrued_paid={}", accrued)));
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
                        // Burn YT
                        self.v.user_yt.insert(user, yt - shares);
                        self.v.total_yt_shares = self.v.total_yt_shares.saturating_sub(shares);
                        out.delta.0.insert(self.cfg.token_yt, -(shares as i128));

                        // Payout any accrued yield
                        let accrued = *self.v.user_yt_accrued.get(&user).unwrap_or(&0);
                        if accrued > 0 {
                            let pay = cmp::min(accrued, self.v.treasury_underlying);
                            self.v.treasury_underlying =
                                self.v.treasury_underlying.saturating_sub(pay);
                            self.v.user_yt_accrued.insert(user, accrued - pay);
                            out.delta.0.insert(self.cfg.token_underlying, pay as i128);
                        }
                        out.events.push(Event::Info(format!(
                            "redeem_yt shares={} accrued_paid={}",
                            shares, accrued
                        )));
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
                        // Principal per PT share (pro-rata)
                        if self.v.total_pt_shares == 0 {
                            return Err(anyhow!("no PT supply"));
                        }
                        let principal_out = (shares
                            .saturating_mul(self.v.locked_principal_underlying))
                            / self.v.total_pt_shares;

                        // Burn PT and pay principal
                        self.v.user_pt.insert(user, pt - shares);
                        self.v.total_pt_shares = self.v.total_pt_shares.saturating_sub(shares);
                        self.v.locked_principal_underlying = self
                            .v
                            .locked_principal_underlying
                            .saturating_sub(principal_out);
                        // ALSO adjust locked SY shares proportionally (principal represents base)
                        // We keep locked_sy_shares as a nominal tracker; it's not used after maturity.

                        out.delta.0.insert(self.cfg.token_pt, -(shares as i128));
                        out.delta
                            .0
                            .insert(self.cfg.token_underlying, principal_out as i128);

                        out.events.push(Event::Info(format!(
                            "redeem_pt shares={} principal_paid={}",
                            shares, principal_out
                        )));
                    }

                    // ---------- AMM ----------
                    Msg::LpAdd { pt_in, sy_in } => {
                        if pt_in == 0 || sy_in == 0 {
                            return Err(anyhow!("lp_add requires pt_in>0 and sy_in>0"));
                        }
                        // Proportional mint
                        let lp_out = if self.amm.total_lp == 0 {
                            // bootstrap
                            Pendle::sqrt_u128(pt_in.saturating_mul(sy_in))
                        } else {
                            let lp1 =
                                (pt_in.saturating_mul(self.amm.total_lp)) / self.amm.reserve_pt;
                            let lp2 =
                                (sy_in.saturating_mul(self.amm.total_lp)) / self.amm.reserve_sy;
                            cmp::min(lp1, lp2)
                        };
                        if lp_out == 0 {
                            return Err(anyhow!("lp_out=0"));
                        }

                        // Update pool
                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_add(pt_in);
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_add(sy_in);
                        self.amm.total_lp = self.amm.total_lp.saturating_add(lp_out);
                        let cur = *self.amm.user_lp.get(&user).unwrap_or(&0);
                        self.amm.user_lp.insert(user, cur.saturating_add(lp_out));

                        // Wallet deltas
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
                        // Pro-rata out
                        let pt_out =
                            (self.amm.reserve_pt.saturating_mul(lp_shares)) / self.amm.total_lp;
                        let sy_out =
                            (self.amm.reserve_sy.saturating_mul(lp_shares)) / self.amm.total_lp;

                        self.amm.total_lp = self.amm.total_lp.saturating_sub(lp_shares);
                        self.amm.reserve_pt = self.amm.reserve_pt.saturating_sub(pt_out);
                        self.amm.reserve_sy = self.amm.reserve_sy.saturating_sub(sy_out);

                        let cur = *self.amm.user_lp.get(&user).unwrap_or(&0);
                        if lp_shares > cur {
                            return Err(anyhow!("insufficient LP"));
                        }
                        self.amm.user_lp.insert(user, cur - lp_shares);

                        out.delta.0.insert(self.cfg.token_lp, -(lp_shares as i128));
                        out.delta.0.insert(self.cfg.token_pt, pt_out as i128);
                        out.delta.0.insert(self.cfg.token_sy, sy_out as i128);

                        out.events.push(Event::Info(format!(
                            "lp_remove lp_shares={} -> pt_out={} sy_out={}",
                            lp_shares, pt_out, sy_out
                        )));
                    }
                    Msg::SwapExactPtForSy { amount_in, min_out } => {
                        if amount_in == 0 {
                            return Err(anyhow!("amount_in=0"));
                        }
                        let (net, _fee) = self.fee_net(amount_in);
                        let (amt_out, new_pt, new_sy) =
                            Pendle::xyk_out(self.amm.reserve_pt, self.amm.reserve_sy, net);
                        if let Some(min) = min_out {
                            if amt_out < min {
                                return Err(anyhow!("slippage: out={} < min_out={}", amt_out, min));
                            }
                        }
                        if amt_out == 0 {
                            return Err(anyhow!("out=0"));
                        }
                        self.amm.reserve_pt = new_pt;
                        self.amm.reserve_sy = new_sy;

                        out.delta.0.insert(self.cfg.token_pt, -(amount_in as i128));
                        out.delta.0.insert(self.cfg.token_sy, amt_out as i128);

                        out.events.push(Event::Info(format!(
                            "swap_pt_for_sy in={} out={}",
                            amount_in, amt_out
                        )));
                    }
                    Msg::SwapExactSyForPt { amount_in, min_out } => {
                        if amount_in == 0 {
                            return Err(anyhow!("amount_in=0"));
                        }
                        let (net, _fee) = self.fee_net(amount_in);
                        let (amt_out, new_sy, new_pt) =
                            Pendle::xyk_out(self.amm.reserve_sy, self.amm.reserve_pt, net);
                        if let Some(min) = min_out {
                            if amt_out < min {
                                return Err(anyhow!("slippage: out={} < min_out={}", amt_out, min));
                            }
                        }
                        if amt_out == 0 {
                            return Err(anyhow!("out=0"));
                        }
                        self.amm.reserve_sy = new_sy;
                        self.amm.reserve_pt = new_pt;

                        out.delta.0.insert(self.cfg.token_sy, -(amount_in as i128));
                        out.delta.0.insert(self.cfg.token_pt, amt_out as i128);

                        out.events.push(Event::Info(format!(
                            "swap_sy_for_pt in={} out={}",
                            amount_in, amt_out
                        )));
                    }

                    // ---------- Admin ----------
                    Msg::SetRate {
                        yield_rate_ray_per_tick,
                    } => {
                        self.cfg.yield_rate_ray_per_tick = yield_rate_ray_per_tick;
                        out.events.push(Event::Info(format!(
                            "set_rate yield_rate_ray_per_tick={}",
                            yield_rate_ray_per_tick
                        )));
                    }
                    Msg::SetMaturity { maturity_ts } => {
                        self.cfg.maturity_ts = maturity_ts as u64;
                        out.events
                            .push(Event::Info(format!("set_maturity ts={}", maturity_ts)));
                    }
                    Msg::SetFeeBps { fee_bps } => {
                        self.cfg.amm_fee_bps = fee_bps;
                        out.events
                            .push(Event::Info(format!("set_fee_bps={}", fee_bps)));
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
        serde_json::json!({
            "eray": self.v.eray.to_string(),
            "yield_rate_ray_per_tick": self.cfg.yield_rate_ray_per_tick.to_string(),
            "maturity_ts": self.cfg.maturity_ts,
            "locked_sy_shares": self.v.locked_sy_shares.to_string(),
            "locked_principal_underlying": self.v.locked_principal_underlying.to_string(),
            "treasury_underlying": self.v.treasury_underlying.to_string(),

            "amm": {
                "reserve_sy": self.amm.reserve_sy.to_string(),
                "reserve_pt": self.amm.reserve_pt.to_string(),
                "total_lp": self.amm.total_lp.to_string(),
                "fee_bps": self.cfg.amm_fee_bps
            }
        })
    }

    fn apply_historical(
        &mut self,
        _ts: Timestamp,
        _market_hint: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        // Allow admin ops via replay; ignore user-mint trades in historical by default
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
            return Ok(());
        }
        if let Ok(Msg::SetFeeBps { fee_bps }) = serde_json::from_value::<Msg>(payload.clone()) {
            self.cfg.amm_fee_bps = fee_bps;
            return Ok(());
        }
        Ok(())
    }
}
