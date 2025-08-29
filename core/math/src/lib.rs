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
