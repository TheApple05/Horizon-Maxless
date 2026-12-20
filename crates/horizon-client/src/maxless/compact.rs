//! A compact coordinate names a 65,536-block interval and an offset.
//! Block commands can verify an address against the current window. Only
//! the authoritative prefix dictionary can turn a stored address into a jump.
use super::{BigInt, returns};
use sha2::{Digest, Sha256};

/// Before storage v7 no durable address was longer than this.
pub const INLINE_BYTES: usize = 4090;
/// Round downward so every ordinary decimal fits even with a negative
/// sign, fraction, destination wrapper and rotation.
const COPY_BITS: u64 = returns::DIGITS as u64 * 100_000 / 30_103;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix {
    pub digest: [u8; 32],
    pub low: u16,
}

/// Low two's-complement bits in constant time, even for a negative
/// power of two with millions of trailing zero bits.
pub(crate) fn low16(y: &BigInt) -> u16 {
    let lo = y.iter_u32_digits().next().unwrap_or_default() as u16;
    if y.sign() == num_bigint::Sign::Minus {
        lo.wrapping_neg()
    } else {
        lo
    }
}

impl Prefix {
    pub(crate) fn digest(high: &[u8]) -> Option<[u8; 32]> {
        (high.len() > INLINE_BYTES - 2).then(|| Sha256::digest(high).into())
    }

    pub fn for_block(y: &BigInt) -> Option<Self> {
        if y.bits() < INLINE_BYTES as u64 * 8 - 1 {
            return None;
        }
        Self::from_height(y, Self::digest)
    }

    /// Two positions must fit in a single chat line. At 240 bits even the
    /// shortest decimal has 72 digits, longer than any block reference.
    /// Inline heights can be verified locally without adding a dictionary row.
    pub(super) fn for_resident_block(y: &BigInt) -> Option<Self> {
        if y.bits() < 240 {
            return None;
        }
        Self::from_height(y, |high| Some(Sha256::digest(high).into()))
    }

    fn from_height(y: &BigInt, digest: impl FnOnce(&[u8]) -> Option<[u8; 32]>) -> Option<Self> {
        let bytes = y.to_signed_bytes_be();
        let (high, &low) = bytes.split_last_chunk::<2>()?;
        Some(Self {
            digest: digest(high)?,
            low: u16::from_be_bytes(low),
        })
    }

    pub fn project(self, origin: &BigInt) -> Option<i32> {
        self.project_with(origin, Self::for_block).map(|(dy, _)| dy)
    }

    /// Keep the verified absolute block for the configured floor/ceiling check.
    pub(super) fn project_resident(self, origin: &BigInt) -> Option<(i32, BigInt)> {
        self.project_with(origin, Self::for_resident_block)
    }

    /// All active windows are shorter than a half interval. There is at
    /// most one local signed difference with this residue. Verify its high
    /// bytes as well before treating the target as reachable.
    fn project_with(
        self,
        origin: &BigInt,
        reference: impl FnOnce(&BigInt) -> Option<Self>,
    ) -> Option<(i32, BigInt)> {
        let here = low16(origin);
        let dy = i32::from(self.low.wrapping_sub(here) as i16);
        let block = origin + dy;
        (reference(&block)? == self).then_some((dy, block))
    }

    /// The offset is unsigned, including in a negative interval. The
    /// fraction counts upwards from that block's lower face.
    pub fn parse(token: &str) -> Option<(Self, f64)> {
        let (key, offset) = token.strip_prefix('#')?.split_once(':')?;
        if key.len() != 64
            || !key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let (whole, tail) = match offset.split_once('.') {
            Some((whole, frac))
                if (1..=12).contains(&frac.len()) && frac.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (
                    whole,
                    frac.parse::<u64>().ok()? as f64 / 10u64.pow(frac.len() as u32) as f64,
                )
            }
            Some(_) => return None,
            None => (offset, 0.0),
        };
        if !(1..=5).contains(&whole.len())
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || whole.starts_with('0') && whole.len() > 1
        {
            return None;
        }
        let mut digest = [0; 32];
        for (i, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&key[2 * i..2 * i + 2], 16).ok()?;
        }
        Some((
            Self {
                digest,
                low: whole.parse().ok()?,
            },
            tail,
        ))
    }
}

impl std::fmt::Display for Prefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("#")?;
        for byte in self.digest {
            write!(f, "{byte:02x}")?;
        }
        write!(f, ":{}", self.low)
    }
}

/// A log line never needs the entire base-10 expansion. Keep the sign,
/// magnitude bit count and low 64 bits to distinguish adjacent windows.
/// Exact values remain available through the control interface.
pub fn log_y(y: &BigInt) -> String {
    if y.bits() <= 224 {
        return y.to_string();
    }
    let sign = if y.sign() == num_bigint::Sign::Minus {
        "-"
    } else {
        "+"
    };
    let low = y.iter_u64_digits().next().unwrap_or_default();
    format!("{sign}{}bits..{low:016x}", y.bits())
}

pub fn block(y: &BigInt) -> String {
    if y.bits() > COPY_BITS
        && let Some(prefix) = Prefix::for_block(y)
    {
        return prefix.to_string();
    }
    y.to_string()
}

/// Keep decimal commands through the return grammar's useful range.
/// Even at the exact decimal carry, rounding is done in the local frame.
pub(super) fn position(origin: &BigInt, local: f64, decimals: usize) -> Option<String> {
    if origin.bits() < COPY_BITS.saturating_sub(1) {
        return None;
    }
    let digits = decimals.min(12);
    let scale = 10_i128.pow(digits as u32);
    let scaled = (local * scale as f64).round() as i128;
    let y = origin + scaled.div_euclid(scale);
    if y.bits() <= COPY_BITS {
        return None;
    }
    let prefix = Prefix::for_block(&y)?;
    let fraction = scaled.rem_euclid(scale);
    Some(format!("{prefix}.{fraction:0digits$}"))
}

/// Keep the full signed integer recoverable for control programs without
/// requesting a multi-million digit base-10 conversion from the game loop.
pub fn status(row: &mut serde_json::Value, origin: &BigInt) {
    if origin.bits() > COPY_BITS {
        row["origin_hex"] = origin.to_str_radix(16).into();
    }
    row["origin_y"] = block(origin).into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxless::{SHAPE, position_y};

    #[test]
    fn maxless_log_identifies_neighboring_frames_without_decimal_expansion() {
        assert_eq!(super::log_y(&(-128).into()), "-128");
        let high = BigInt::from(1) << (crate::maxless::ADDRESS_BYTES * 8 - 1);
        assert_eq!(
            super::log_y(&(-&high)),
            format!(
                "-{}bits..0000000000000000",
                crate::maxless::ADDRESS_BYTES * 8
            )
        );
        let a = &high - 448;
        let b = &a - 128;
        assert!(super::log_y(&a).len() < 40);
        assert_ne!(super::log_y(&a), super::log_y(&b));
    }

    #[test]
    fn compact_projection_round_trips_signs_carries_and_local_fractions() {
        let h = BigInt::from(1u8) << (COPY_BITS as usize + 1);
        for origin in [h.clone(), -h] {
            for dy in [SHAPE.min_y, -1, 0, 1, SHAPE.max_y() - 1] {
                let block = &origin + dy;
                let want = Prefix::for_block(&block).unwrap();
                assert_eq!(want.project(&origin), Some(dy));
                for gap in [-65536, 65536] {
                    assert!(want.project(&(&origin + gap)).is_none());
                }
                let raw = position_y(&origin, dy as f64 + 0.125);
                assert!(raw.starts_with('#') && raw.len() < 90);
                assert_eq!(Prefix::parse(&raw), Some((want, 0.125)));
                assert_eq!(Prefix::parse(&want.to_string()), Some((want, 0.0)));
            }
        }
    }

    #[test]
    fn resident_block_keys_leave_inline_addresses_out_of_the_return_dictionary() {
        // SHA-256 of the signed big-endian prefix of 2^1024 - 1: the
        // leading sign byte followed by 126 bytes of 0xff.
        let raw = "#1b7921135708277d5d7eb400e07d4d4c5c059231817569ed39b6cdd9a2e531ba:65535";
        let (key, _) = Prefix::parse(raw).unwrap();
        let origin = BigInt::from(1u8) << 1024usize;
        let target = &origin - 1i32;
        assert_eq!(Prefix::for_resident_block(&target), Some(key));
        assert_eq!(block(&target), target.to_string());
        assert!(Prefix::for_block(&target).is_none());
        assert!(key.project(&origin).is_none());
        assert!(key.project_resident(&(&origin + 65536)).is_none());
        assert_eq!(key.project_resident(&origin), Some((-1, target)));
    }

    #[test]
    fn reject_invalid_compact_offsets_and_ambiguous_spelling() {
        let hash = "ab".repeat(32);
        for offset in [
            "",
            "-1",
            "+1",
            "4.",
            "4..1",
            "5.0000000000001",
            "65536",
            "00",
            "3e2",
            " 3",
        ] {
            assert!(Prefix::parse(&format!("#{hash}:{offset}")).is_none());
        }
        assert!(Prefix::parse(&format!("{}:0", hash)).is_none());
        assert!(Prefix::parse(&format!("#{}:0", &hash[1..])).is_none());
        assert!(Prefix::parse(&format!("#{}:0", hash.to_uppercase())).is_none());
    }
}
