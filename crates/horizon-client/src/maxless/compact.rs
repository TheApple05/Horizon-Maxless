//! A compact coordinate names a 65,536-block interval and an offset.
//! Block commands can verify an address against the current window. Only
//! the authoritative prefix dictionary can turn a stored address into a jump.
use super::{BigInt, returns};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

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
pub(super) fn low64(y: &BigInt) -> u64 {
    let lo = y.iter_u64_digits().next().unwrap_or_default();
    if y.sign() == num_bigint::Sign::Minus {
        lo.wrapping_neg()
    } else {
        lo
    }
}

pub(crate) fn low16(y: &BigInt) -> u16 {
    low64(y) as u16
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

/// The canonical high bytes change at most once across the signed 16-bit
/// projection range. Keep both digests with the active origin rather than
/// encoding and hashing its full address for each tracked item.
pub struct FramePrefixes {
    first_low: u16,
    first: Option<[u8; 32]>,
    second: Option<[u8; 32]>,
}

impl FramePrefixes {
    fn new(origin: &BigInt, low: u16) -> Self {
        let first_low = low.wrapping_add(1 << 15);
        let first = Prefix::for_block(&(origin + i32::from(i16::MIN))).map(|prefix| prefix.digest);
        let second = if first_low == 0 {
            None
        } else {
            Prefix::for_block(&(origin + i32::from(i16::MAX))).map(|prefix| prefix.digest)
        };
        Self {
            first_low,
            first,
            second,
        }
    }
}

/// Borrows a frame and, when provided, a cache owned by that exact frame.
#[derive(Clone, Copy)]
pub struct Projection<'a> {
    origin: &'a BigInt,
    prefixes: Option<&'a OnceLock<FramePrefixes>>,
}

impl<'a> Projection<'a> {
    pub fn cached(origin: &'a BigInt, prefixes: &'a OnceLock<FramePrefixes>) -> Self {
        Self {
            origin,
            prefixes: Some(prefixes),
        }
    }

    pub fn uncached(origin: &'a BigInt) -> Self {
        Self {
            origin,
            prefixes: None,
        }
    }

    pub fn origin(self) -> &'a BigInt {
        self.origin
    }

    /// A marker in an active frame can name its absolute interval without
    /// re-reading the origin's high bytes. Inline positions have no prefix.
    pub fn prefix(self, local: i16) -> Option<Prefix> {
        if self.origin.bits() < (INLINE_BYTES * 8 - 2) as u64 {
            return None;
        }
        let Some(cache) = self.prefixes else {
            return Prefix::for_block(&(self.origin + i32::from(local)));
        };
        let here = low16(self.origin);
        let low = here.wrapping_add_signed(local);
        let keys = cache.get_or_init(|| FramePrefixes::new(self.origin, here));
        let digest = if low >= keys.first_low {
            keys.first
        } else {
            keys.second
        }?;
        Some(Prefix { digest, low })
    }

    pub fn project(self, prefix: Prefix) -> Option<i32> {
        let local = prefix.low.wrapping_sub(low16(self.origin)) as i16;
        (self.prefix(local)? == prefix).then_some(i32::from(local))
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

/// A typed power remains recognizable after flying into a different frame.
/// The low limb of the magnitude is either an excess above a single high
/// bit, or the end of a borrow through every higher limb. Reject a partial
/// run, even when the first and last words happen to look like a power.
fn near_power(origin: &BigInt) -> Option<(u64, i128)> {
    if origin.bits() <= 192 {
        return None;
    }
    let mut limbs = origin.iter_u64_digits();
    let low = i128::from(limbs.next()?);
    let high = limbs.next_back()?;
    let (exponent, offset) = match limbs.next()? {
        0 if high.is_power_of_two() && limbs.all(|x| x == 0) => (origin.bits() - 1, low),
        u64::MAX if high & high.wrapping_add(1) == 0 && limbs.all(|x| x == u64::MAX) => {
            (origin.bits(), low - (1i128 << 64))
        }
        _ => return None,
    };
    let signed = if origin.sign() == num_bigint::Sign::Minus {
        -offset
    } else {
        offset
    };
    Some((exponent, signed))
}

/// The debug pane shows an exact signed offset where possible. Inspect the
/// limbs once for the camera's position, block and section lines. Copy
/// commands and control coordinates use the full address independently.
pub(crate) struct Overlay<'a> {
    origin: &'a BigInt,
    power: Option<(u64, i128)>,
}

/// Status overlays cannot carry clickable return addresses. Use the same
/// bounded label as the debug pane for the block a player is looking at.
pub fn block_label(origin: &BigInt, local: i32) -> String {
    Overlay::new(origin).block(local)
}

impl<'a> Overlay<'a> {
    pub(crate) fn new(origin: &'a BigInt) -> Self {
        Self {
            origin,
            power: near_power(origin),
        }
    }

    pub(crate) fn position(&self, local: f64) -> String {
        self.height(local, 5, 0)
    }

    pub(crate) fn block(&self, local: i32) -> String {
        self.height(f64::from(local), 0, 0)
    }

    pub(crate) fn section(&self, local: i32) -> String {
        self.height(f64::from(local), 0, 4)
    }

    fn height(&self, local: f64, decimals: usize, shift: u32) -> String {
        if !local.is_finite() {
            return local.to_string();
        }
        let origin = self.origin;
        let bits = origin.bits().saturating_sub(u64::from(shift));
        const DECIMAL_BITS: u64 = (super::INPUT_DIGITS as u64 * 100_000).div_ceil(30_103);
        if self.power.is_none() && bits <= DECIMAL_BITS {
            let section;
            let base = if shift == 0 {
                origin
            } else {
                section = origin >> shift;
                &section
            };
            let number = super::global_y(base, local, decimals);
            return super::abbreviated_y(&number).unwrap_or(number);
        }

        let scale = 10_i128.pow(decimals as u32);
        let delta = i128::from((local * scale as f64).round() as i64);
        let negative = origin.sign() == num_bigint::Sign::Minus;
        let value = |amount: i128| {
            let whole = amount / scale;
            if decimals == 0 {
                whole.to_string()
            } else {
                let part = amount % scale;
                format!("{whole}.{part:0decimals$}")
            }
        };
        if let Some((power, offset)) = self.power {
            let sign = if negative { "-" } else { "" };
            let exponent = power - u64::from(shift);
            let change = (offset >> shift) * scale + delta;
            if change == 0 && decimals == 0 {
                return format!("{sign}2^{exponent}");
            }
            let op = if change < 0 { '-' } else { '+' };
            return format!("{sign}2^{exponent}{op}{}", value(change.abs()));
        }

        // Outside both power neighborhoods a local move preserves the sign
        // and bit count. Show the distance above a 65,536-unit boundary.
        // The bottom 20 bits suffice even for a signed section coordinate.
        let sign = if negative { "-" } else { "+" };
        let low = origin.iter_u32_digits().next().unwrap_or_default();
        let signed = if negative { low.wrapping_neg() } else { low };
        let offset =
            (i128::from((signed >> shift) as u16) * scale + delta).rem_euclid(65536 * scale);
        format!("{sign}{bits} bits @{}", value(offset))
    }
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
    fn maxless_overlay_shows_the_scale_direction_borrows_and_rounding() {
        for bits in [
            193usize, 207, 225, 255, 256, 257, 13_608, 107_999, 108_000, 8_388_607,
        ] {
            let magnitude = BigInt::from(1u8) << bits;
            for sign in [-1i32, 1] {
                let signed = &magnitude * sign;
                let prefix = if sign < 0 { "-" } else { "" };
                let base = format!("{prefix}2^{bits}");
                for offset in [-448i32, -128, 0, 192, 65536] {
                    let origin = &signed + offset;
                    let here = -f64::from(offset);
                    let view = Overlay::new(&origin);
                    assert_eq!(
                        view.section(-offset / 16),
                        format!("{prefix}2^{}", bits - 4)
                    );
                    assert_eq!(
                        view.section(-offset / 16 - 1),
                        format!("{prefix}2^{}-1", bits - 4)
                    );
                    assert_eq!(view.block(-offset), base);
                    assert_eq!(view.block(-offset - 1), format!("{base}-1"));
                    assert_eq!(view.position(here + 0.125), format!("{base}+0.12500"));
                    assert_eq!(view.position(here - 0.125), format!("{base}-0.12500"));
                    assert_eq!(view.position(here - 0.000001), format!("{base}+0.00000"));
                    assert_eq!(view.position(here + 0.999999), format!("{base}+1.00000"));
                }
            }
        }
    }

    #[test]
    fn maxless_overlay_does_not_promise_a_power_when_a_middle_bit_differs() {
        let y = (BigInt::from(1u8) << 108_000usize) + (BigInt::from(1u8) << 128usize);
        assert_eq!(
            Overlay::new(&y).position(-0.125),
            "+108001 bits @65535.87500"
        );
        assert_eq!(
            Overlay::new(&(-&y)).position(0.125),
            "-108001 bits @0.12500"
        );
        assert_eq!(Overlay::new(&(-&y)).block(-1), "-108001 bits @65535");
        assert_eq!(
            Overlay::new(&(&y - 16)).position(15.999999),
            "+108001 bits @0.00000"
        );
        assert_eq!(
            Overlay::new(&(-&y - 16i32)).section(0),
            "-107997 bits @65535"
        );
        let gap = (BigInt::from(1u8) << 108_000usize) - (BigInt::from(1u8) << 128usize);
        assert_eq!(Overlay::new(&gap).block(0), "+108000 bits @0");
    }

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
    fn maxless_cached_projection_checks_exact_signed_prefixes() {
        let wide = BigInt::from(1u8) << (crate::maxless::ADDRESS_BYTES * 8 - 2);
        // Just above the signed-byte width threshold, one side of a frame
        // can still hold inline addresses.
        let threshold = BigInt::from(1u8) << (INLINE_BYTES * 8 - 1);
        for base in [wide.clone(), -wide, threshold.clone(), -threshold] {
            for origin_offset in [0i32, 32768] {
                let origin = &base + origin_offset;
                let cache = OnceLock::new();
                let frame = Projection::cached(&origin, &cache);
                for dy in [i16::MIN as i32, -1, 0, 1, i16::MAX as i32] {
                    let absolute = &origin + dy;
                    let full = Prefix::for_block(&absolute);
                    assert_eq!(frame.prefix(dy as i16), full);
                    if let Some(prefix) = full {
                        assert_eq!(frame.project(prefix), Some(dy));
                    }
                    if let Some(distant) = Prefix::for_block(&(&absolute + 65536i32)) {
                        assert_eq!(frame.project(distant), None);
                    }
                }
            }
        }
    }

    #[test]
    fn compact_projection_round_trips_signs_carries_and_local_fractions() {
        let h = BigInt::from(1u8) << (COPY_BITS as usize + 1);
        for origin in [h.clone(), -h] {
            let edge = f64::from(SHAPE.max_y());
            let below = Prefix::for_block(&(&origin + SHAPE.max_y() - 1i32)).unwrap();
            assert_eq!(
                Prefix::parse(&position_y(&origin, edge.next_down())),
                Some((below, 0.999999999999))
            );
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
