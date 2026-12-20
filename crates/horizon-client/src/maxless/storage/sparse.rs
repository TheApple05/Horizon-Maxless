//! Very high power-of-two travel often leaves a megabyte of sign extension
//! between a handful of leading bits and the changing low coordinates.
//! An existing wide prefix is at least 31 bytes. A short one is 3..=16:
//! the sign of the base and its 23-bit exponent, then a minimal signed
//! displacement of at most 104 bits. The zero displacement has no bytes.
//!
//! Only the dictionary's physical storage uses this code. The page keys,
//! CRCs and return digests still use the same original signed addresses.
use super::super::ADDRESS_BYTES;
use crate::Result;
use smallvec::SmallVec;

const MIN_BYTES: usize = 4096;
const SIGN: u32 = 1 << 23;
const TAIL: usize = 13;
const HEAD: usize = 3;
const MAX_CODE: usize = HEAD + TAIL;
pub(super) type Code = SmallVec<[u8; MAX_CODE]>;

/// Remove only redundant sign bytes, leaving a distinct empty zero.
fn minimal(mut bytes: &[u8]) -> &[u8] {
    while let [a, b, ..] = bytes
        && ((*a == 0 && *b < 0x80) || (*a == 0xff && *b >= 0x80))
    {
        bytes = &bytes[1..];
    }
    if bytes == [0] { &[] } else { bytes }
}

/// Input is the canonical high part of an already admitted page. A page
/// base or a sky probe can extend one sign byte past the player range.
pub(super) fn encode(prefix: &[u8]) -> Option<Code> {
    let n = prefix.len();
    if !(MIN_BYTES..=ADDRESS_BYTES - 1).contains(&n) {
        return None;
    }
    let (body, tail) = prefix.split_at(n - TAIL);
    let borrow = tail[0] >= 0x80;
    let fill = if borrow { 0xff } else { 0 };
    // Removing a negative displacement carries into the signed leading
    // word. Widen first: the resulting coefficient can equal +32768.
    let head = i32::from(i16::from_be_bytes([body[0], body[1]])) + i32::from(borrow);
    if !head.unsigned_abs().is_power_of_two() || body[2..].iter().any(|&b| b != fill) {
        return None;
    }
    let exponent = 8 * (n as u32 - 2) + head.unsigned_abs().trailing_zeros();
    if exponent >= SIGN {
        return None;
    }
    let tag = exponent | if head < 0 { SIGN } else { 0 };
    let mut code = Code::from_slice(&tag.to_be_bytes()[1..]);
    code.extend_from_slice(minimal(tail));
    Some(code)
}

/// Expand only after checking the entire length and the canonical tail.
/// Reconstruct the leading sign with the inverse carry. The shift is 7..=15.
pub(super) fn expand(code: &[u8], limit: usize) -> Result<Vec<u8>> {
    if !(HEAD..=MAX_CODE).contains(&code.len()) {
        return Err("Invalid Maxless prefix code length".into());
    }
    let tail = &code[HEAD..];
    if minimal(tail) != tail {
        return Err("Noncanonical Maxless prefix displacement".into());
    }
    let tag = u32::from_be_bytes([0, code[0], code[1], code[2]]);
    let negative = tag & SIGN != 0;
    let exponent = (tag & !SIGN) as usize;
    let borrow = tail.first().is_some_and(|&b| b >= 0x80);
    // For a negative signed number it is the bit length of its complement
    // that determines the minimum number of bytes.
    let n = (exponent + usize::from(negative == borrow)) / 8 + 1;
    if !(MIN_BYTES..=limit.min(ADDRESS_BYTES - 1)).contains(&n) {
        return Err("Maxless prefix exceeds the permitted address width".into());
    }
    let shift = exponent - 8 * (n - 2);
    let head = (if negative { -1i32 } else { 1i32 }) << shift;
    let head = i16::try_from(head - i32::from(borrow))?;
    let mut full = vec![if borrow { 0xff } else { 0 }; n];
    full[..2].copy_from_slice(&head.to_be_bytes());
    full[n - tail.len()..].copy_from_slice(tail);
    Ok(full)
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigInt;
    use std::collections::BTreeMap;

    #[test]
    fn maxless_power_prefixes_are_injective_across_every_byte_phase_and_borrow() {
        let mut seen = BTreeMap::new();
        let mut deltas = vec![-(1i128 << 103), (1i128 << 103) - 1, 0];
        for bit in (7..=95).step_by(8) {
            let d = 1i128 << bit;
            deltas.extend([-d - 1, -d, -d + 1, d - 1, d, d + 1]);
        }
        for e in 32_752..32_777usize {
            for sign in [1i32, -1] {
                let base = BigInt::from(sign) << e;
                for &delta in &deltas {
                    let original = (&base + delta).to_signed_bytes_be();
                    if original.len() < MIN_BYTES {
                        assert!(encode(&original).is_none());
                        continue;
                    }
                    let key = encode(&original).unwrap();
                    let width = if delta == 0 {
                        0
                    } else {
                        BigInt::from(delta).to_signed_bytes_be().len()
                    };
                    assert_eq!(key.len(), 3 + width);
                    assert_eq!(expand(&key, ADDRESS_BYTES - 2).unwrap(), original);
                    assert!(seen.insert(key, (e, sign, delta)).is_none());
                }
                for extra in [-(1i128 << 103) - 1, 1i128 << 103] {
                    assert!(encode(&(&base + extra).to_signed_bytes_be()).is_none());
                }
            }
        }
        let mut ordinary = vec![0x6a; MIN_BYTES];
        assert!(encode(&ordinary).is_none());
        ordinary.fill(0);
        ordinary[0] = 0x20;
        ordinary[MIN_BYTES / 2] = 1;
        assert!(encode(&ordinary).is_none());
    }

    #[test]
    fn maxless_power_prefix_decoder_rejects_padding_as_a_return_before_expanding() {
        // The neighboring physical keys exist beyond both player endpoints.
        for (key, valid) in [
            (&[0x7f, 0xff, 0xef][..], false),
            (&[0x7f, 0xff, 0xef, 0xff][..], true),
            (&[0xff, 0xff, 0xef][..], true),
            (&[0xff, 0xff, 0xef, 0xff][..], false),
        ] {
            assert_eq!(expand(key, ADDRESS_BYTES - 2).is_ok(), valid);
            let high = expand(key, ADDRESS_BYTES - 1).unwrap();
            assert_eq!(encode(&high).unwrap().as_slice(), key);
        }
        for bad in [
            &[][..],
            &[0x80, 1],
            &[0, 0, 0],
            &[0, 0x80, 0, 0],
            &[0, 0x80, 0, 0, 1],
            &[0, 0x80, 0, 255, 128],
            &[0x7f, 255, 255],
            &[0xff, 255, 255],
            &[1; 17],
        ] {
            assert!(expand(bad, ADDRESS_BYTES - 2).is_err());
        }
    }
}
