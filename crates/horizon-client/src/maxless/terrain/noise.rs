//! Value noise samples use integer lattice coordinates. Only the fraction of a
//! lattice cell enters floating point, including at arbitrarily large heights.
use num_bigint::{BigInt, Sign};
use num_integer::Integer;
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

fn initial_hash(seed: u64, sign: Sign) -> u64 {
    let salt = if sign == Sign::Minus {
        0x1d8e_4e27_c47d_124f
    } else {
        0x932b_a457_1c42_9bb3
    };
    mix(seed ^ salt)
}

/// Consume every limb in order, including the sign. Zero has no limbs.
pub(super) fn altitude_seed(seed: u64, y: &BigInt) -> u64 {
    y.iter_u64_digits()
        .fold(initial_hash(seed, y.sign()), |h, limb| mix(h ^ limb))
}

/// Consecutive rows share all but the lowest magnitude word until a
/// carry (or a borrow below zero). Keep the independent hash chains
/// together so we only read each shared word once. Never approximate
/// the sign or omit high words, even for a long run of zeroes.
pub(super) fn altitude_rows(seed: u64, first: &BigInt, count: usize) -> Vec<u64> {
    if count == 1 {
        return vec![altitude_seed(seed, first)];
    }
    if count == 0 || first.bits() <= 64 {
        return (0..count)
            .map(|i| altitude_seed(seed, &(first + i)))
            .collect();
    }
    let mut words = first.iter_u64_digits();
    let low = words.next().expect("more than one limb");
    let negative = first.sign() == Sign::Minus;
    let head = initial_hash(seed, first.sign());
    let available = if negative { low } else { u64::MAX - low };
    let shared = available.min((count - 1) as u64) as usize + 1;
    let mut rows: Vec<_> = (0..shared)
        .map(|i| {
            let word = if negative {
                low - i as u64
            } else {
                low + i as u64
            };
            mix(head ^ word)
        })
        .collect();
    for high in words {
        for h in &mut rows {
            *h = mix(*h ^ high);
        }
    }
    if shared < count {
        // Every batch is shorter than a word's range. At most one
        // suffix needs its own, fully normalized signed starting point.
        rows.extend(altitude_rows(seed, &(first + shared), count - shared));
    }
    rows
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
    debug_assert!(scale > 0);
    if scale.count_ones() == 1 && scale <= 65_536 {
        return (
            y >> scale.trailing_zeros(),
            i32::from(super::low16(y)) & (scale - 1),
        );
    }
    let (q, r) = y.div_mod_floor(&BigInt::from(scale));
    (q, i32::try_from(r).expect("remainder fits its divisor"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxless_lattice_batches_cross_signed_carries_and_zero() {
        for bit in [0, 63, 64, 65, 127, 128, 191, 207, 65_536usize] {
            for sign in [-1, 1] {
                let base = BigInt::from(sign) << bit;
                for offset in [-42, -1, 0, 1, 16] {
                    let first = &base + offset;
                    let expected: Vec<_> =
                        (0..42).map(|i| altitude_seed(113, &(&first + i))).collect();
                    for n in [0, 1, 7, 13, 42] {
                        assert_eq!(altitude_rows(113, &first, n), expected[..n]);
                    }
                    for scale in [1, 16, 32, 48, 64, 65, 513, 4096, 65_536] {
                        let (q, r) = split(&first, scale);
                        assert!((0..scale).contains(&r));
                        assert_eq!(q * scale + r, first);
                    }
                }
            }
        }
    }
}
