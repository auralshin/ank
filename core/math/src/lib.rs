pub const WAD: u128 = 1_000_000_000_000_000_000u128; // 1e18
pub const RAY: u128 = 1_000_000_000_000_000_000_000_000_000u128; // 1e27

pub fn wad_mul(a: u128, b: u128) -> u128 {
    (a.saturating_mul(b)) / WAD
}

pub fn wad_div(a: u128, b: u128) -> u128 {
    if b == 0 {
        0
    } else {
        (a.saturating_mul(WAD)) / b
    }
}

pub fn ray_mul(a: u128, b: u128) -> u128 {
    (a.saturating_mul(b)) / RAY
}

pub fn ray_div(a: u128, b: u128) -> u128 {
    if b == 0 {
        0
    } else {
        (a.saturating_mul(RAY)) / b
    }
}

pub fn wad_mul_sat(a: u128, b: u128) -> u128 {
    let a_hi = a / WAD;
    let a_lo = a % WAD;
    let b_hi = b / WAD;
    let b_lo = b % WAD;

    let t1 = a_hi.saturating_mul(b); // a_hi*b
    let t2 = a_lo.saturating_mul(b_hi); // a_lo*b_hi
    let t3 = a_lo.saturating_mul(b_lo) / WAD; // (a_lo*b_lo)/WAD

    t1.saturating_add(t2).saturating_add(t3)
}

pub fn wad_div_sat(a: u128, b: u128) -> u128 {
    if b == 0 {
        return 0;
    }
    let q = a / b;
    let r = a % b;
    let t1 = q.saturating_mul(WAD);
    let t2 = r.saturating_mul(WAD) / b;
    t1.saturating_add(t2)
}

pub fn ray_mul_sat(a: u128, b: u128) -> u128 {
    let a_hi = a / RAY;
    let a_lo = a % RAY;
    let b_hi = b / RAY;
    let b_lo = b % RAY;

    let t1 = a_hi.saturating_mul(b); // a_hi*b
    let t2 = a_lo.saturating_mul(b_hi); // a_lo*b_hi
    let t3 = a_lo.saturating_mul(b_lo) / RAY; // (a_lo*b_lo)/RAY

    t1.saturating_add(t2).saturating_add(t3)
}

pub fn ray_div_sat(a: u128, b: u128) -> u128 {
    if b == 0 {
        return 0;
    }
    let q = a / b;
    let r = a % b;
    let t1 = q.saturating_mul(RAY);
    let t2 = r.saturating_mul(RAY) / b;
    t1.saturating_add(t2)
}

pub fn mul_div_wad(num: u128, den: u128) -> u128 {
    wad_div_sat(num, den)
}

pub fn mul_bps_sat(x: u128, bps: u32) -> u128 {
    let b = bps as u128;
    let q = x / 10_000u128;
    let r = x % 10_000u128;
    let t1 = q.saturating_mul(b);
    let t2 = r.saturating_mul(b) / 10_000u128;
    t1.saturating_add(t2)
}

pub fn mul_div_small(num: u128, mul: u128, den: u128) -> u128 {
    if den == 0 {
        return 0;
    }
    let q = num / den;
    let r = num % den;
    let t1 = q.saturating_mul(mul);
    let t2 = r.saturating_mul(mul) / den;
    t1.saturating_add(t2)
}

pub fn ray_mul_checked(a: u128, b: u128) -> Option<u128> {
    a.checked_mul(b)?.checked_add(RAY / 2)?.checked_div(RAY)
}

pub fn ray_pow(mut base: u128, mut exp: u64) -> u128 {
    let mut acc: u128 = RAY;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = ray_mul(acc, base);
        }
        base = ray_mul(base, base);
        exp >>= 1;
    }
    acc
}
