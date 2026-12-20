//! Maxless origin v8 and owner recovery v5. Every origin is divisible by
//! sixteen. Use the four spare bits at the end to hold a short leading
//! signed digit. This takes exactly the byte width of the section number
//! without shifting a large integer on either side of the connection.
use super::{ADDRESS_BYTES, BigInt, signed_value};

fn fits_nibble(first: u8) -> bool {
    (-8..=7).contains(&(first as i8))
}

// The minimum power must leave a whole leading word beyond the low 128
// bits. At 2^160 even the longest code saves at least one byte.
const MIN_EXP: u32 = 160;
const SIGN: u32 = 1 << 23;
const LIMIT: i128 = 1 << 119;

/// A signed power plus a small displacement. Inspect the ends before
/// scanning the interior. No full-width temporary is needed for the sender.
fn power(value: &BigInt) -> Option<(u32, i128)> {
    let bits = value.bits();
    if bits < u64::from(MIN_EXP) {
        return None;
    }
    let mut words = value.iter_u64_digits();
    let low = i128::from(words.next()?) | (i128::from(words.next()?) << 64);
    let negative = value.sign() == num_bigint::Sign::Minus;
    let delta = if negative { low.checked_neg()? } else { low };
    if !(-LIMIT..LIMIT).contains(&delta) {
        return None;
    }
    // For |value| = 2^e - d (0 < d <= 2^119), the borrow consumed
    // the leading bit and filled the intervening words with ones.
    let borrow = low < 0;
    let e = u32::try_from(bits).ok()? - u32::from(!borrow);
    if !(MIN_EXP..SIGN).contains(&e) {
        return None;
    }
    let bit = 1u64 << (e % 64);
    let (top, fill) = if borrow {
        (if bit == 1 { u64::MAX } else { bit - 1 }, u64::MAX)
    } else {
        (bit, 0)
    };
    if words.next_back()? != top || words.any(|word| word != fill) {
        return None;
    }
    Some((e | if negative { SIGN } else { 0 }, delta))
}

fn signed_width(delta: i128) -> usize {
    let redundant = if delta < 0 {
        delta.leading_ones()
    } else {
        delta.leading_zeros()
    };
    16 - ((redundant - 1) / 8) as usize
}

pub(crate) fn encode(origin: &BigInt) -> Vec<u8> {
    debug_assert_eq!(super::compact::low16(origin) & 15, 0);
    if let Some((head, delta)) = power(origin) {
        let n = signed_width(delta);
        let mut data = Vec::with_capacity(4 + n);
        data.push(0);
        data.extend_from_slice(&head.to_be_bytes()[1..]);
        data.extend_from_slice(&delta.to_be_bytes()[16 - n..]);
        return data;
    }
    let mut raw = origin.to_signed_bytes_be();
    if raw.len() > 1 && fits_nibble(raw[0]) {
        let first = raw.remove(0);
        // Leading 00 and ff are needed only to override the next sign bit.
        // They share code 15, freeing code 0 for an untouched byte string.
        *raw.last_mut().unwrap() |= if first == 0 { 15 } else { first & 15 };
    }
    raw
}

fn decode_power(bytes: &[u8]) -> Option<BigInt> {
    let (head, tail) = bytes.split_first_chunk::<3>()?;
    if !(1..=15).contains(&tail.len()) {
        return None;
    }
    let tag = u32::from_be_bytes([0, head[0], head[1], head[2]]);
    let exp = tag & !SIGN;
    let mut low = [if tail[0] >= 128 { 0xff } else { 0 }; 16];
    low[16 - tail.len()..].copy_from_slice(tail);
    let delta = i128::from_be_bytes(low);
    if exp < MIN_EXP || tail.len() != signed_width(delta) {
        return None;
    }
    let sign = if tag & SIGN == 0 { 1 } else { -1 };
    Some((BigInt::from(sign) << exp as usize) + delta)
}

pub(crate) fn decode(bytes: &[u8]) -> Option<BigInt> {
    let &first = bytes.first()?;
    if bytes.len() > ADDRESS_BYTES {
        return None;
    }
    let digit = bytes.last()? & 15;
    let mut restored;
    let raw = if digit != 0 {
        if bytes.len() == ADDRESS_BYTES {
            return None;
        }
        let lead = match digit {
            15 if first >= 128 => 0,
            8..=15 => digit | 0xf0,
            _ => digit,
        };
        restored = Vec::with_capacity(bytes.len() + 1);
        restored.push(lead);
        restored.extend_from_slice(bytes);
        *restored.last_mut()? &= 0xf0;
        &restored[..]
    } else if bytes.len() > 1 && first == 0 {
        // Only a power code can start with 00 and end in four zeroes.
        return decode_power(&bytes[1..]);
    } else if bytes.len() > 1 && fits_nibble(first) {
        return None;
    } else {
        bytes
    };
    // Disallow two different byte strings for the same location.
    let origin = signed_value(raw).ok()?;
    power(&origin).is_none().then_some(origin)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxless::check_frame;

    #[test]
    fn maxless_short_origins_cover_both_signs_and_all_leading_digits() {
        for i in -65_536i32..=65_536 {
            let y = BigInt::from(i * 16);
            let raw = encode(&y);
            assert_eq!(raw.len(), BigInt::from(i).to_signed_bytes_be().len());
            assert_eq!(decode(&raw).as_ref(), Some(&y));
        }
        // Code 15 denotes a needed sign byte. These differ only in bit 7.
        assert_eq!(encode(&128.into()), [0x8f]);
        assert_eq!(encode(&(-256).into()), [0x0f]);
    }

    #[test]
    fn maxless_power_field_agrees_with_exact_arithmetic_across_word_boundaries() {
        for exponent in [
            159usize, 160, 191, 192, 193, 207, 255, 256, 257, 320, 1023, 107_999,
        ] {
            for sign in [1, -1] {
                let base = BigInt::from(sign) << exponent;
                for delta in [
                    -LIMIT - 16,
                    -LIMIT,
                    -144,
                    -128,
                    -16,
                    0,
                    16,
                    112,
                    128,
                    LIMIT - 16,
                    LIMIT,
                ] {
                    let origin = &base + delta;
                    let bytes = encode(&origin);
                    let raw = origin.to_signed_bytes_be();
                    if exponent >= 160 && (-LIMIT..LIMIT).contains(&delta) {
                        assert_eq!(
                            bytes.len(),
                            4 + BigInt::from(delta).to_signed_bytes_be().len()
                        );
                        assert_eq!(bytes[0], 0);
                        assert!(decode(&raw).is_none());
                    } else {
                        assert_eq!(bytes.len(), (&origin >> 4usize).to_signed_bytes_be().len());
                    }
                    assert_eq!(decode(&bytes).as_ref(), Some(&origin));
                }
            }
        }
        // A bit well inside the fill words rules out the short form.
        let odd = (BigInt::from(1) << 2048usize) + (BigInt::from(1) << 1121usize);
        for origin in [&odd, &(-&odd)] {
            let bytes = encode(origin);
            assert!(bytes.len() > 200);
            assert_eq!(decode(&bytes).as_ref(), Some(origin));
        }
    }

    #[test]
    fn maxless_full_origins_cover_the_decimal_and_power_input_envelopes() {
        let reach: BigInt = (BigInt::from(1u8) << 117usize) - 1;
        let decimal: BigInt = BigInt::from(10u8).pow(32511) + &reach;
        for sign in [-1i32, 1] {
            let y = ((&decimal * sign) >> 4usize) << 4usize;
            assert_eq!(encode(&y).len(), 13500);
            assert_eq!(decode(&encode(&y)).unwrap(), y);
            let power = BigInt::from(sign) << 8_388_606usize;
            for delta in [&reach, &(-&reach)] {
                let y = ((&power + delta) >> 4usize) << 4usize;
                let bytes = encode(&y);
                assert!(bytes.len() <= 19);
                assert_eq!(decode(&bytes).unwrap(), y);
            }
        }
    }

    #[test]
    fn maxless_full_origins_reject_malformed_codes_and_oversized_values() {
        for data in [
            &[][..],
            &[0, 0],
            &[0, 0, 1, 0],
            &[0, 0, 0, 159, 0],
            &[0, 0, 1, 0, 0, 0x10],
            &[0, 0, 1, 0, 0xff, 0xf0],
            &[0; 20],
            &[0xff, 0xf0],
            &[7, 0x10],
        ] {
            assert!(decode(data).is_none());
        }
        let mut raw = vec![0x20u8; ADDRESS_BYTES];
        let valid = decode(&raw).unwrap();
        check_frame(&valid).unwrap();
        assert_eq!(encode(&valid), raw);
        *raw.last_mut().unwrap() |= 1; // A packed leading byte would be too wide.
        assert!(decode(&raw).is_none());
        raw.push(0);
        assert!(decode(&raw).is_none());
    }
}
