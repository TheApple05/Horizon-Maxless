//! Value noise samples use integer lattice coordinates. Only the fraction of a
//! lattice cell enters floating point, including at arbitrarily large heights.
use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;

#[inline]
pub fn mix(mut v: u64) -> u64 {
    v = (v ^ (v >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    v = (v ^ (v >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    v ^ (v >> 31)
}

#[inline]
pub fn at(seed: u64, x: i64, z: i64) -> u64 {
    mix(seed
        ^ (x as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (z as u64).wrapping_mul(0xd1b5_4a32_d192_ed03))
}

/// Consume every limb, including the sign. This work is performed once per
/// vertical lattice row when constructing a window, never per block.
pub fn altitude_seed(seed: u64, y: &BigInt) -> u64 {
    let sign = if y.sign() == Sign::Minus {
        0x1d8e_4e27_c47d_124f
    } else {
        0x932b_a457_1c42_9bb3
    };
    y.iter_u64_digits()
        .fold(mix(seed ^ sign), |h, limb| mix(h ^ limb))
}

pub fn local(y: &BigInt, origin: &BigInt) -> i32 {
    // Surface envelopes and bounds outside the resident and feature halo only
    // need an ordering. Leave room for adding/subtracting their relief.
    const FAR: i32 = 1_000_000;
    let diff = y - origin;
    diff.to_i32()
        .unwrap_or(if diff.sign() == Sign::Minus {
            -FAR
        } else {
            FAR
        })
        .clamp(-FAR, FAR)
}

#[inline]
pub fn unit(v: u64) -> f32 {
    ((v >> 40) as u32) as f32 / 16_777_216.0
}

#[inline]
pub fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub fn blend(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn noise(seed: u64, x: i64, z: i64, period: i64) -> f32 {
    let gx = x.div_euclid(period);
    let gz = z.div_euclid(period);
    let tx = smooth(x.rem_euclid(period) as f32 / period as f32);
    let tz = smooth(z.rem_euclid(period) as f32 / period as f32);
    let a = blend(unit(at(seed, gx, gz)), unit(at(seed, gx + 1, gz)), tx);
    let b = blend(
        unit(at(seed, gx, gz + 1)),
        unit(at(seed, gx + 1, gz + 1)),
        tx,
    );
    blend(a, b, tz) * 2.0 - 1.0
}

/// A vertical grid with floor division for negative altitudes.
pub fn split(y: &BigInt, scale: i32) -> (BigInt, i32) {
    let remainder = (y % scale)
        .to_i32()
        .expect("remainder fits its divisor")
        .rem_euclid(scale);
    ((y - remainder) / scale, remainder)
}
