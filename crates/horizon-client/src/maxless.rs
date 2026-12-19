//! Maxless addresses terrain by absolute integer Y. Simulation, rendering and
//! packets use a bounded local frame, never a floating-point world altitude.
use crate::{Result, save::text};
use horizon_core::nbt::Tag;
use horizon_client_core::nbt_value::string;
pub use num_bigint::BigInt;
use num_traits::ToPrimitive;

pub mod commands;
pub mod storage;
pub mod terrain;

pub const SERIES: &str = "horizon_maxless_1";
pub const PRESET: &str = "maxless:terrain";
pub static REGISTER_PRESET: std::sync::OnceLock<()> = std::sync::OnceLock::new();
pub const WORLD_TAG: &str = "HorizonMaxless";
pub const PLAYER_TAG: &str = "MaxlessOrigin";
pub const STRIDE: i32 = 128;
/// Decoder budget for an untrusted origin packet or save tag, not a dense extent.
pub const MAX_WIRE_DIGITS: usize = horizon_protocol::packets::custom_payload::MAXLESS_WIRE_DIGITS;
const INPUT_DIGITS: usize = MAX_WIRE_DIGITS / 2;

/// The generator recipe is immutable once any section has been generated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub floor: Option<BigInt>,
    pub ceiling: Option<BigInt>,
    pub spacing: u32,
    pub structures: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { floor: None, ceiling: None, spacing: 256, structures: true }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        if !(128..=4096).contains(&self.spacing) {
            return Err("Maxless sky spacing must be in 128..=4096".into());
        }
        // Keep the starting meadow and space for a standing player.
        if self.floor.as_ref().is_some_and(|y| y > &BigInt::from(0))
            || self.ceiling.as_ref().is_some_and(|y| y < &BigInt::from(128))
        {
            return Err("Maxless bounds must include the spawn region from Y=0 through 128".into());
        }
        Ok(())
    }

    pub fn contains(&self, y: &BigInt) -> bool {
        self.floor.as_ref().is_none_or(|min| y > min)
            && self.ceiling.as_ref().is_none_or(|max| y < max)
    }
}

/// Immutable for the lifetime of a stream and its deferred save queue. A new
/// window is published only after the previous writer has completed its barrier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub origin: BigInt,
    pub spawn_origin: BigInt,
    pub settings: Settings,
}

impl Window {
    pub fn new(settings: Settings) -> Result<Self> {
        settings.validate()?;
        Ok(Self { origin: BigInt::default(), spawn_origin: BigInt::default(), settings })
    }

    pub fn to_tag(&self) -> Tag {
        let option = |n: &Option<BigInt>| string(&n.as_ref().map(ToString::to_string).unwrap_or_default());
        Tag::compound([
            ("Generator", Tag::Int(1)),
            ("Origin", string(&self.origin.to_string())),
            ("SpawnOrigin", string(&self.spawn_origin.to_string())),
            ("Floor", option(&self.settings.floor)),
            ("Ceiling", option(&self.settings.ceiling)),
            ("Spacing", Tag::Int(self.settings.spacing as i32)),
            ("Structures", Tag::Byte(i8::from(self.settings.structures))),
        ])
    }

    pub fn from_tag(tag: &Tag) -> Result<Self> {
        let field = |key| text(tag.get(key)).ok_or("Missing Maxless field");
        let optional = |key| -> Result<Option<BigInt>> {
            let value = field(key)?;
            (!value.is_empty()).then(|| integer(&value)).transpose()
        };
        if tag.get("Generator") != Some(&Tag::Int(1)) {
            return Err("Unsupported Maxless generator version".into());
        }
        let Some(Tag::Int(spacing)) = tag.get("Spacing") else {
            return Err("Missing Maxless spacing".into());
        };
        let settings = Settings {
            floor: optional("Floor")?,
            ceiling: optional("Ceiling")?,
            spacing: u32::try_from(*spacing)?,
            structures: match tag.get("Structures") {
                Some(Tag::Byte(value @ (0 | 1))) => *value != 0,
                _ => return Err("Invalid Maxless structure choice".into()),
            },
        };
        settings.validate()?;
        Ok(Self { settings, origin: read_origin(&field("Origin")?)?, spawn_origin: read_origin(&field("SpawnOrigin")?)? })
    }

    /// Return the frame and exact bounded Y for a destination, including at
    /// negative slab boundaries. Arithmetic right shift rounds toward -infinity.
    pub fn locate(&self, y: &BigInt) -> Result<(BigInt, i32)> {
        if !self.settings.contains(y) {
            return Err("Outside the configured Maxless boundaries".into());
        }
        let local = y - &self.origin;
        if let Some(v @ 32..=223) = local.to_i32() {
            return Ok((self.origin.clone(), v));
        }
        let origin: BigInt = ((y - 64i32) >> 7usize) << 7usize;
        let local = (y - &origin).to_i32().expect("destination within one slab");
        Ok((origin, local))
    }

    /// Resolve the lexical Y of an already permission-checked teleport. Keep
    /// Brigadier's local coordinates for ^ axes and offsets near the player.
    pub fn destination(&self, raw: Option<&str>, resolved: f64, relative: bool) -> Result<(BigInt, f64)> {
        let (mut y, fraction) = if !relative && let Some(input) = raw {
            split_y(input)?
        } else {
            if !resolved.is_finite() || resolved.abs() >= 9_007_199_254_740_992. {
                return Err("Use an exact absolute Maxless coordinate".into());
            }
            (BigInt::from(resolved.floor() as i64), resolved - resolved.floor())
        };
        if relative {
            y += &self.origin;
        }
        let (origin, local) = self.locate(&y)?;
        Ok((origin, f64::from(local) + fraction))
    }

    /// Every point in the middle slab is at least 128 blocks from a window
    /// edge. Hysteresis lets the player reverse direction without thrashing.
    pub fn recenter(&self, local: f64) -> Option<(BigInt, f64)> {
        if (32.0..224.0).contains(&local) || !local.is_finite() {
            return None;
        }
        let block = local.floor();
        let y = &self.origin + block.to_i64()?;
        let (origin, offset) = self.locate(&y).ok()?;
        Some((origin, offset as f64 + (local - block)))
    }
}

fn decimal(s: &str, digits: usize) -> Result<BigInt> {
    let body = s.strip_prefix('-').unwrap_or(s);
    if body.is_empty() || body.len() > digits || !body.bytes().all(|c| c.is_ascii_digit()) {
        return Err("Expected a signed decimal integer for Maxless Y".into());
    }
    Ok(s.parse()?)
}

pub fn integer(s: &str) -> Result<BigInt> {
    decimal(s, INPUT_DIGITS)
}

pub fn read_origin(s: &str) -> Result<BigInt> {
    let origin = decimal(s, MAX_WIRE_DIGITS)?;
    if (&origin % STRIDE) != BigInt::default() {
        return Err("Misaligned Maxless origin".into());
    }
    Ok(origin)
}

/// Parse the whole part separately. In particular, -0.25 is block -1 with
/// fraction 0.75 and remains exact even beyond 2^53.
pub fn split_y(s: &str) -> Result<(BigInt, f64)> {
    let Some((whole, fraction)) = s.split_once('.') else {
        return Ok((integer(s)?, 0.0));
    };
    if fraction.is_empty() {
        return Ok((integer(whole)?, 0.0));
    }
    if fraction.len() > 12 || !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return Err("Expected 1 to 12 fractional digits for Maxless Y".into());
    }
    let value = if matches!(whole, "" | "-") { BigInt::default() } else { integer(whole)? };
    let part = fraction.parse::<u64>()? as f64 / 10f64.powi(fraction.len() as i32);
    Ok(if whole.starts_with('-') && part > 0.0 {
        (value - 1i32, 1.0 - part)
    } else {
        (value, part)
    })
}

/// Render the integer and fraction together without ever narrowing the origin.
/// Zero decimals returns a block coordinate (floor, including below zero).
pub fn global_y(origin: &BigInt, local: f64, decimals: usize) -> String {
    if !local.is_finite() {
        return local.to_string();
    }
    if decimals == 0 {
        return (origin + local.floor() as i64).to_string();
    }
    let digits = decimals.min(12);
    let scale = 10_i64.pow(digits as u32);
    let scaled = origin * scale + (local * scale as f64).round() as i64;
    let sign = if scaled.sign() == num_bigint::Sign::Minus { "-" } else { "" };
    let (whole, part) = (scaled.magnitude() / scale as u64, scaled.magnitude() % scale as u64);
    format!("{sign}{whole}.{part:0digits$}")
}

#[cfg(test)]
mod tests;
