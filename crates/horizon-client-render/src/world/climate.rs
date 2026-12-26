//! Small, exact projections needed by weather in a moving vertical window.
//! The temperature, cloud and precipitation rules use separate coordinate
//! systems. None of them is allowed to change the local block address.
use super::World;
use horizon_world::{level::WeatherBands, registry::BlockStateId};

#[derive(Clone, Copy, Debug)]
pub struct VerticalClimate {
    /// Local zero in global coordinates. Saturated only beyond i64.
    pub origin: i64,
    /// True low eight bits, retained even if the offset saturates.
    pub phase: u8,
    pub spacing: u16,
    /// Absolute height of the independent sky over the first island belt.
    pub first_sky: i32,
    pub bands: WeatherBands,
}

impl VerticalClimate {
    /// The visual layer stays at the pack's global altitude across window shifts.
    pub fn cloud_height(self, base: f32) -> f32 {
        (f64::from(base) - self.origin as f64) as f32
    }

    /// Preserve the happy ghast's existing healing bands every 256 blocks.
    /// The low bits of the origin stay exact even beyond the i64 range.
    pub fn healing_cloud_height(self, local: f64, base: f32) -> f32 {
        if self.origin as f64 + local < f64::from(base) {
            return self.cloud_height(base);
        }
        let base = f64::from(base);
        let delta = (base - f64::from(self.phase) - local + 128.0).rem_euclid(256.0) - 128.0;
        (local + delta) as f32
    }
}

impl World {
    /// Project a global altitude test into local block space. Only compare this
    /// value with resident positions. Clamp outside the frame with room for
    /// the sea-level offsets (-33 through +4) used by spawn predicates, so a
    /// downward water scan also stays bounded at an arbitrary negative origin.
    pub fn height_threshold(&self, global: i32) -> i32 {
        self.vertical_climate.map_or(global, |climate| {
            i64::from(global).saturating_sub(climate.origin).clamp(
                i64::from(self.shape.min_y) - 64,
                i64::from(self.shape.max_y()) + 64,
            ) as i32
        })
    }

    /// The mainland keeps absolute temperature heights. Each independent
    /// sky above it repeats the same cooling curve relative to its source.
    /// Otherwise even a warm biome far above spawn could never have rain.
    pub fn weather_y(&self, y: i32) -> i32 {
        self.vertical_climate.map_or(y, |climate| {
            let absolute = climate.origin.saturating_add(i64::from(y));
            if absolute <= i64::from(climate.first_sky) {
                absolute.max(i64::from(i32::MIN)) as i32
            } else {
                climate.first_sky - climate.bands.below_sky(y)
            }
        })
    }

    pub fn weather_bands(&self, x: i32, z: i32) -> Option<WeatherBands> {
        let bands = self.vertical_climate?.bands;
        let open = self
            .chunks
            .get_chunk(x >> 4, z >> 4)
            .and_then(|chunk| chunk.sky_frame.as_deref())
            .is_some_and(|frame| frame.admits_rain(x, z));
        Some(if open { bands } else { bands.sheltered() })
    }

    /// Range of falling precipitation in the source band containing y.
    /// A higher belt cannot block rain from this one. A roof above the
    /// resident volume still can. Ordinary heightmaps stay unchanged.
    pub fn rain_span(
        &self,
        x: i32,
        y: i32,
        z: i32,
        blocks: impl Fn(BlockStateId) -> bool,
    ) -> Option<std::ops::Range<i32>> {
        let band = self.weather_bands(x, z)?.at(y)?;
        let chunk = self.chunks.get_chunk(x >> 4, z >> 4)?;
        let top = chunk.height_in_band(x & 15, z & 15, band.clone(), |s| blocks(BlockStateId(s)));
        (top < band.end && self.light(x, top.max(y), z) >> 4 == 15).then_some(top..band.end)
    }
}
