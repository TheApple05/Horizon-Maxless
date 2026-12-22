//! Maxless addresses terrain by absolute integer Y. Simulation, rendering and
//! packets use a bounded local frame, never a floating-point world altitude.
use crate::{Result, save::text};
use horizon_client_core::nbt_value::string;
use horizon_core::nbt::Tag;
pub use num_bigint::BigInt;
use num_traits::ToPrimitive;

pub mod commands;
pub mod compact;
pub mod placement;
mod returns;
pub use returns::return_preview;
pub mod storage;
pub mod terrain;
pub(crate) mod wire;

pub const SERIES: &str = "horizon_maxless_1";
pub const PRESET: &str = "maxless:terrain";
/// Covers density, surface decoration and the placement of sky sources.
/// Never silently stitch different procedural recipes into an existing save.
pub const GENERATOR_VERSION: i32 = 4;
/// Private server cursors. Only registered slots in a Maxless game use these
/// names. Players see the same Overworld key in packets and in player data.
pub const SLOT_PREFIX: &str = "maxless:frame/";

pub fn slot_name(id: &str) -> bool {
    id.strip_prefix(SLOT_PREFIX)
        .is_some_and(|s| s.parse::<u32>().is_ok_and(|n| n != 0))
}
pub static REGISTER_PRESET: std::sync::OnceLock<()> = std::sync::OnceLock::new();
pub const WORLD_TAG: &str = "HorizonMaxless";
pub const PLAYER_TAG: &str = "MaxlessOrigin";
pub(crate) const NETHER_RETURN: &str = "MaxlessNetherReturnY";
pub(crate) const DEATH_ORIGIN: &str = "MaxlessDeathOrigin";
/// Normal solo travel advances eight native sections at a time.
pub const STRIDE: i32 = 128;
/// Ownership in units of one section lets a group move its shared window
/// independently of the solo travel cadence. Forty sections leave a
/// 224-block halo around the preferred band, enough for a 12-chunk view.
pub const SLAB_HEIGHT: i32 = 16;
pub const SLABS: usize = 40;
pub const SHAPE: crate::chunk::LevelShape = crate::chunk::LevelShape {
    min_y: -192,
    height: SLAB_HEIGHT * SLABS as i32,
    logical_height: SLAB_HEIGHT * SLABS as i32,
    ..crate::chunk::LevelShape::OVERWORLD
};

pub fn covers(y: f64) -> bool {
    (f64::from(SHAPE.min_y)..f64::from(SHAPE.max_y())).contains(&y)
}

/// Translate a local position without moving its owning block across a face.
/// The integer sum is exact in a window. The fractional sum can round up
/// when the destination has coarser spacing, e.g. next_down(32) + 128.
pub fn translated_y(local: f64, delta: i32) -> f64 {
    let offset = f64::from(delta);
    let moved = local + offset;
    if moved.floor() > local.floor() + offset {
        moved.next_down()
    } else {
        moved
    }
}

/// A tiny negative coordinate can give a fraction rounded to exactly 1.
fn within_block(block: i32, fraction: f64) -> f64 {
    let bottom = f64::from(block);
    (bottom + fraction).min((bottom + 1.0).next_down())
}

/// Ordinary NBT decimal decoder budget. Signed addresses can carry past it.
pub const MAX_WIRE_DIGITS: usize = 8192;
pub(crate) const INPUT_DIGITS: usize = MAX_WIRE_DIGITS / 2;
/// Charge two independently addressed locations (player and last death)
/// to one native NBT heap allowance. This limits work on untrusted data
/// independent of the number and size of the transport parts.
pub const ADDRESS_BYTES: usize = horizon_core::nbt::NETWORK_NBT_QUOTA as usize / 2;

/// Keep common addresses in the existing human-readable format. At the text
/// boundary, switch to the same minimal signed bytes used by slab keys. The
/// comparison need not format a very large number on each movement update.
pub(crate) fn binary_address(y: &BigInt) -> bool {
    use std::sync::LazyLock;
    static TEXT_END: LazyLock<BigInt> =
        LazyLock::new(|| BigInt::from(10u8).pow(MAX_WIRE_DIGITS as u32));
    y.bits() > MAX_WIRE_DIGITS as u64 * 3 && y.magnitude() >= TEXT_END.magnitude()
}

pub fn encode_y(y: &BigInt) -> Tag {
    if binary_address(y) {
        Tag::ByteArray(y.to_signed_bytes_be())
    } else {
        string(&y.to_string())
    }
}

pub(crate) fn signed_value(bytes: &[u8]) -> Result<BigInt> {
    if bytes.is_empty() || bytes.len() > ADDRESS_BYTES {
        return Err("Invalid Maxless address length".into());
    }
    // Reject sign extension before allocating the magnitude.
    if let [first, next, ..] = bytes
        && ((*first == 0 && *next < 128) || (*first == 255 && *next >= 128))
    {
        return Err("Noncanonical Maxless address".into());
    }
    Ok(BigInt::from_signed_bytes_be(bytes))
}

pub fn decode_y(tag: &Tag) -> Result<BigInt> {
    match tag {
        Tag::ByteArray(bytes) => {
            let y = signed_value(bytes)?;
            if !binary_address(&y) {
                return Err("Expected a decimal Maxless address".into());
            }
            Ok(y)
        }
        Tag::String(s) => read_block_y(&s.to_string_lossy()),
        _ => Err("Missing Maxless address".into()),
    }
}

/// The first and last aligned origins whose *whole* window fits the
/// address allocation budget. Ordinary positions are far enough
/// from either end to skip constructing or comparing these integers.
fn storage_edges(near: &BigInt) -> Option<&'static (BigInt, BigInt)> {
    use std::sync::LazyLock;
    const BITS: usize = ADDRESS_BYTES * 8 - 1;
    if near.bits() < BITS as u64 {
        return None;
    }
    static EDGES: LazyLock<(BigInt, BigInt)> = LazyLock::new(|| {
        let limit = BigInt::from(1_u8) << BITS;
        let shift = SLAB_HEIGHT.trailing_zeros() as usize;
        let low = (-&limit - SHAPE.min_y + (SLAB_HEIGHT - 1)) >> shift;
        let high = (&limit - SHAPE.max_y()) >> shift;
        (low << shift, high << shift)
    });
    Some(&EDGES)
}

pub fn check_frame(origin: &BigInt) -> Result<()> {
    if let Some((low, high)) = storage_edges(origin)
        && (origin < low || origin > high)
    {
        return Err("Maxless position exceeds the address allocation budget".into());
    }
    if i32::from(compact::low16(origin)) % SLAB_HEIGHT != 0 {
        return Err("Misaligned Maxless origin".into());
    }
    Ok(())
}

pub fn decode_origin(tag: &Tag) -> Result<BigInt> {
    let y = decode_y(tag)?;
    check_frame(&y)?;
    Ok(y)
}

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
        Self {
            floor: None,
            ceiling: None,
            spacing: 256,
            structures: true,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        if !(128..=4096).contains(&self.spacing) {
            return Err("Maxless sky spacing must be in 128..=4096".into());
        }
        // Keep the starting meadow and space for a standing player.
        if self.floor.as_ref().is_some_and(|y| y > &BigInt::from(0))
            || self
                .ceiling
                .as_ref()
                .is_some_and(|y| y < &BigInt::from(128))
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
    /// Identifies this save independently from the generator and the seed.
    pub world_id: [u8; 16],
    pub origin: BigInt,
    pub spawn_origin: BigInt,
    pub settings: Settings,
}

// Optional bedrock bounds are tested on every movement tick. Skip a
// subtraction that would copy a wide origin only to reject the result.
// With two bits of separation the smallest such gap is 2^32 - (2^31 - 1).
fn local_bound(bound: &BigInt, origin: &BigInt) -> Option<i32> {
    let (a, b) = (bound.bits(), origin.bits());
    if a.max(b) >= 33 && (a.abs_diff(b) >= 2 || bound.sign() != origin.sign()) {
        return None;
    }
    i32::try_from(bound - origin).ok()
}

/// The compass packet has a signed 12-bit Y. Preserve the true displacement
/// near spawn and keep a distant spawn outside the active frame. Respawns
/// themselves always use the original full address.
pub(crate) fn compass_spawn_y(from: &BigInt, y: i32, to: &BigInt) -> i32 {
    let dy = local_bound(from, to).unwrap_or(if from < to { i32::MIN } else { i32::MAX });
    dy.saturating_add(y).clamp(-2048, 2047)
}

impl Window {
    /// Low 20 bits of the absolute section at local zero, in SectionPos order.
    pub fn packed_section_offset(&self) -> u32 {
        (compact::low64(&self.origin) >> 4) as u32 & 0xF_FFFF
    }

    /// A writer and a view have equal width. Every intersection removes
    /// a prefix or a suffix (or both), leaving at most one interval. Return
    /// that interval in the adjacent frame's own local coordinates.
    pub fn adjacent_visible<'a>(
        &self,
        dy: i32,
        writers: impl Iterator<Item = &'a BigInt>,
    ) -> std::ops::Range<i32> {
        let start = &self.origin + dy;
        if check_frame(&start).is_err() {
            return 0..0;
        }
        let mut visible = SHAPE.min_y..SHAPE.max_y();
        for writer in writers {
            let Some(delta) = local_bound(writer, &start) else {
                continue;
            };
            if delta.unsigned_abs() >= SHAPE.height as u32 {
                continue;
            }
            if delta < 0 {
                visible.start = visible.start.max(SHAPE.max_y() + delta);
            } else {
                visible.end = visible.end.min(SHAPE.min_y + delta);
            }
            if visible.is_empty() {
                return 0..0;
            }
        }
        visible
    }

    pub fn new(settings: Settings) -> Result<Self> {
        settings.validate()?;
        let mut world_id = [0u8; 16];
        getrandom::fill(&mut world_id).map_err(|e| format!("Creating Maxless world ID: {e}"))?;
        Ok(Self {
            world_id,
            origin: BigInt::default(),
            spawn_origin: BigInt::default(),
            settings,
        })
    }

    pub fn to_tag(&self) -> Tag {
        let option =
            |n: &Option<BigInt>| string(&n.as_ref().map(ToString::to_string).unwrap_or_default());
        Tag::compound([
            ("Generator", Tag::Int(GENERATOR_VERSION)),
            ("WorldId", Tag::ByteArray(self.world_id.to_vec())),
            ("Origin", encode_y(&self.origin)),
            ("SpawnOrigin", encode_y(&self.spawn_origin)),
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
        if tag.get("Generator") != Some(&Tag::Int(GENERATOR_VERSION)) {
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
        let Some(Tag::ByteArray(id)) = tag.get("WorldId") else {
            return Err("Missing Maxless world ID".into());
        };
        Ok(Self {
            world_id: id
                .as_slice()
                .try_into()
                .map_err(|_| "Invalid Maxless world ID")?,
            settings,
            origin: decode_origin(tag.get("Origin").ok_or("Missing Maxless origin")?)?,
            spawn_origin: decode_origin(
                tag.get("SpawnOrigin")
                    .ok_or("Missing Maxless spawn origin")?,
            )?,
        })
    }

    /// Auxiliary data that names a whole simulation window (portal tickets,
    /// forced columns and mod tickets) follows its address, not the reusable
    /// server slot. A fixed-width directory name avoids Windows path limits.
    /// The terrain, entity, POI and raid keys in SQLite use the full integer.
    pub fn auxiliary_dir(&self, world_root: &std::path::Path) -> std::path::PathBuf {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(self.origin.to_signed_bytes_be());
        world_root
            .join("maxless")
            .join("windows")
            .join(format!("{digest:x}"))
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
        // Preserve the current section alignment on a regular stride,
        // including after sharing an offset window with other players.
        let bits = STRIDE.trailing_zeros() as usize;
        let mut origin = &self.origin + (((local - STRIDE / 2) >> bits) << bits);
        if let Some((low, high)) = storage_edges(&origin) {
            // A preferred center can lie outside the format while a valid
            // last window still covers this block. Never wrap the address.
            if origin < *low {
                origin.clone_from(low);
            } else if origin > *high {
                origin.clone_from(high);
            }
        }
        let local = (y - &origin)
            .to_i32()
            .filter(|&v| SHAPE.contains_y(v))
            .ok_or("Maxless position exceeds the address allocation budget")?;
        Ok((origin, local))
    }

    /// Resolve the lexical Y of an already permission-checked teleport. Keep
    /// Brigadier's local coordinates for ^ axes and offsets near the player.
    pub fn destination(
        &self,
        raw: Option<&str>,
        resolved: f64,
        relative: bool,
        command: Option<&str>,
    ) -> Result<(BigInt, f64)> {
        let (mut y, fraction) = if !relative && let Some(input) = raw {
            if input.starts_with('#') {
                returns::power_y(command, input).ok_or("Invalid Maxless power address")?
            } else if input.len() > INPUT_DIGITS
                && let Some(absolute) = returns::exact_y(command, input)
            {
                absolute
            } else {
                split_y(input)?
            }
        } else {
            if !resolved.is_finite() || resolved.abs() >= 9_007_199_254_740_992. {
                return Err("Use an exact absolute Maxless coordinate".into());
            }
            (
                BigInt::from(resolved.floor() as i64),
                resolved - resolved.floor(),
            )
        };
        if relative {
            y += &self.origin;
        }
        let (origin, local) = self.locate(&y)?;
        Ok((origin, within_block(local, fraction)))
    }

    /// Restrict writes only when a physical bound intersects this window.
    /// Translate once during level creation, outside the block-update hot path.
    pub fn editable_layers(&self) -> Option<std::ops::Range<i32>> {
        let project = |bound: &BigInt| {
            local_bound(bound, &self.origin).unwrap_or_else(|| {
                if bound < &self.origin {
                    i32::MIN
                } else {
                    i32::MAX
                }
            })
        };
        let low = self
            .settings
            .floor
            .as_ref()
            .map_or(SHAPE.min_y, |b| project(b).saturating_add(1))
            .max(SHAPE.min_y);
        let high = self
            .settings
            .ceiling
            .as_ref()
            .map_or(SHAPE.max_y(), project)
            .min(SHAPE.max_y());
        (low > SHAPE.min_y || high < SHAPE.max_y()).then_some(low..high)
    }

    /// Creative flight and spectator movement may bypass a configured bedrock
    /// skin. Keep the player inside that opt-in world, including in a window
    /// whose origin cannot be represented as a float.
    pub fn clamped_y(&self, local: f64) -> Option<f64> {
        if !local.is_finite() {
            return None;
        }
        if let Some(floor) = &self.settings.floor
            && let Some(edge) = local_bound(floor, &self.origin)
            && local < f64::from(edge) + 1.0
        {
            return Some(f64::from(edge) + 1.0);
        }
        if let Some(ceiling) = &self.settings.ceiling
            && let Some(edge) = local_bound(ceiling, &self.origin)
            && local >= f64::from(edge)
        {
            return Some(f64::from(edge) - 2.0);
        }
        // A custom starting save can exhaust the address allocation budget.
        // Reject outward motion there like any other position correction,
        // before a writer transfer. The player can always turn back.
        if !covers(local)
            && let Some((first, last)) = storage_edges(&self.origin)
        {
            if local < f64::from(SHAPE.min_y) {
                let floor = f64::from((first - &self.origin).to_i32()?) + f64::from(SHAPE.min_y);
                return (local < floor).then_some(floor);
            }
            let end = f64::from((last - &self.origin).to_i32()?) + f64::from(SHAPE.max_y());
            return (local >= end).then_some(end - 2.0);
        }
        None
    }

    /// At either encoding endpoint the last valid window already gives
    /// a solo player the largest possible margin on the constrained side.
    /// Skip replanning every tick there, but never skip a position correction.
    pub fn needs_shift(&self, local: f64, alone: bool) -> bool {
        if (32.0..224.0).contains(&local) {
            return false;
        }
        if alone
            && covers(local)
            && let Some((first, last)) = storage_edges(&self.origin)
        {
            return if local < 32.0 {
                self.origin != *first
            } else {
                self.origin != *last
            };
        }
        true
    }

    /// Copy immutable world data without first duplicating the outgoing
    /// address. The caller has already admitted the replacement origin.
    pub fn with_origin(&self, origin: &BigInt) -> Self {
        Self {
            world_id: self.world_id,
            origin: origin.clone(),
            spawn_origin: self.spawn_origin.clone(),
            settings: self.settings.clone(),
        }
    }

    /// Plan an ordinary solo step directly from a resident foot block.
    /// The caller has already excluded corrections, trips and reservations.
    pub fn solo_step(&self, local: i32) -> Option<placement::Plan> {
        SHAPE
            .contains_y(local)
            .then(|| placement::solo_step(&self.origin, local))
    }

    /// Every point in the center band is at least 224 blocks from a window
    /// edge. Hysteresis lets the player reverse direction without thrashing.
    pub fn recenter(&self, local: f64) -> Option<(BigInt, f64)> {
        if (32.0..224.0).contains(&local) || !local.is_finite() {
            return None;
        }
        let block = local.floor();
        let y = &self.origin + block.to_i64()?;
        let (origin, offset) = self.locate(&y).ok()?;
        Some((origin, within_block(offset, local - block)))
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

pub(crate) fn read_block_y(s: &str) -> Result<BigInt> {
    decimal(s, MAX_WIRE_DIGITS)
}

pub fn read_origin(s: &str) -> Result<BigInt> {
    let origin = read_block_y(s)?;
    check_frame(&origin)?;
    Ok(origin)
}

/// Project a saved death block into the current native Overworld window.
/// A missing origin in a Maxless world is ambiguous. Never interpret an
/// old local block or a retired private slot as the player's current layer.
pub fn projected_death(
    point: Option<&(String, [i32; 3])>,
    recorded: Option<&BigInt>,
    current: Option<&BigInt>,
) -> Option<(String, [i32; 3])> {
    let (dimension, pos) = point?;
    if (recorded.is_none() && current.is_none())
        || (dimension != "minecraft:overworld" && !slot_name(dimension))
    {
        return Some((dimension.clone(), *pos));
    }
    let (from, to) = (recorded?, current?);
    let mut block = *pos;
    if from != to {
        block[1] = i32::try_from(from - to + block[1]).ok()?;
    }
    SHAPE
        .contains_y(block[1])
        .then(|| ("minecraft:overworld".to_owned(), block))
}

/// Parse the whole part separately. In particular, -0.25 is block -1 with
/// fraction 0.75 and remains exact even beyond 2^53.
pub fn split_y(s: &str) -> Result<(BigInt, f64)> {
    split_digits(s, INPUT_DIGITS)
}

fn split_digits(s: &str, digits: usize) -> Result<(BigInt, f64)> {
    let Some((whole, fraction)) = s.split_once('.') else {
        return Ok((decimal(s, digits)?, 0.0));
    };
    if fraction.is_empty() {
        return Ok((decimal(whole, digits)?, 0.0));
    }
    if fraction.len() > 12 || !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return Err("Expected 1 to 12 fractional digits for Maxless Y".into());
    }
    let value = if matches!(whole, "" | "-") {
        BigInt::default()
    } else {
        decimal(whole, digits)?
    };
    let part = fraction.parse::<u64>()? as f64 / 10f64.powi(fraction.len() as i32);
    Ok(if whole.starts_with('-') && part > 0.0 {
        (value - 1i32, 1.0 - part)
    } else {
        (value, part)
    })
}

/// Shorten very long decimal coordinates for the HUD and chat. Retain the
/// sign, the most significant digits, the changing end and the fraction.
/// Commands, click targets, control responses and saves keep every digit.
pub fn abbreviated_y(value: &str) -> Option<String> {
    let whole = value.split('.').next()?;
    if whole.trim_start_matches('-').len() <= 68 || !whole.is_ascii() {
        return None;
    }
    let omitted = whole.len() - 22;
    Some(format!(
        "{}...[{omitted}]...{}",
        &value[..10],
        &value[whole.len() - 12..]
    ))
}

/// Render the integer and fraction together without ever narrowing the origin.
/// Zero decimals returns a block coordinate (floor, including below zero).
pub fn global_y(origin: &BigInt, local: f64, decimals: usize) -> String {
    if !local.is_finite() {
        return local.to_string();
    }
    if decimals == 0 {
        return compact::block(&(origin + local.floor() as i64));
    }
    if let Some(short) = compact::position(origin, local, decimals) {
        return short;
    }
    let digits = decimals.min(12);
    let scale = 10_i64.pow(digits as u32);
    let scaled = origin * scale + (local * scale as f64).round() as i64;
    let sign = if scaled.sign() == num_bigint::Sign::Minus {
        "-"
    } else {
        ""
    };
    let (whole, part) = (
        scaled.magnitude() / scale as u64,
        scaled.magnitude() % scale as u64,
    );
    format!("{sign}{whole}.{part:0digits$}")
}

/// Command and control coordinates. Keep at least the control API's five
/// decimal places, plus any extra precision that can round-trip through a
/// Maxless teleport. The overlay is free to use less precision.
pub fn position_y(origin: &BigInt, local: f64) -> String {
    // Feet can be one binary float below a ceiling. Rounding to the
    // command's twelve decimal places must still name the original block,
    // including when the next block is outside the addressable interval.
    let local = local.min((local.floor() + 1.0) - 1e-12);
    let mut result = global_y(origin, local, 12);
    let keep = result
        .trim_end_matches('0')
        .len()
        .max(result.len().saturating_sub(7));
    result.truncate(keep);
    result
}

/// Relative to sea level, for comparison with small fixed rendering thresholds
/// only. Saturate distant origins without narrowing the player's real address.
pub fn atmosphere_y(origin: &BigInt, local: f64) -> f64 {
    match origin.to_i32() {
        Some(whole) => f64::from(whole) + local,
        None if origin.sign() == num_bigint::Sign::Minus => f64::NEG_INFINITY,
        None => f64::INFINITY,
    }
}

/// At great depths the sky must not show through fog or a clipped camera.
pub fn sky_visibility(origin: &BigInt, local: f64) -> f32 {
    ((atmosphere_y(origin, local) + 128.0) / 128.0).clamp(0.0, 1.0) as f32
}

/// Biome jitter reads bits 24..34 of a polynomial in the absolute quart
/// coordinates. The low 34 quart bits suffice, even for a negative origin.
/// Local zero is aligned to a section, so division by four is exact.
pub fn biome_quart_y(origin: &BigInt) -> i64 {
    (compact::low64(origin) as i64) >> 2
}

/// Cached once per active frame. All weather lookups are then independent
/// of the byte length of the absolute address.
pub fn climate(origin: &BigInt, spacing: u32) -> crate::world::VerticalClimate {
    let (floor, first) = terrain::sky_grid(origin, spacing as i32);
    crate::world::VerticalClimate {
        origin: origin.to_i64().unwrap_or_else(|| {
            if origin.sign() == num_bigint::Sign::Minus {
                i64::MIN
            } else {
                i64::MAX
            }
        }),
        phase: compact::low16(origin) as u8,
        spacing: spacing as u16,
        first_sky: terrain::FIRST_ISLAND + spacing as i32 / 2,
        bands: horizon_world::level::WeatherBands::new(
            SHAPE.min_y.max(floor),
            SHAPE.max_y(),
            first,
            spacing as i32,
        ),
    }
}

#[cfg(test)]
mod tests;
