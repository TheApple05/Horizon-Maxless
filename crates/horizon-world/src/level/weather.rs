//! Biome weather queries for a live level: `ServerLevel.tickPrecipitation`'s
//! inputs (`Biome.shouldFreeze`, `shouldSnow`, `getPrecipitationAt`) and
//! `Level.isRainingAt`, from the biome temperatures of the worldgen bundle.
use super::{Behaviours, LevelAccess, Precipitation, PrecipitationKind};
use crate::{
    fluid::FluidKind,
    worldgen::biome_temperature::{BiomeTemperatureSettings, Precipitation as BiomePrecipitation},
};
use horizon_core::{geometry::Direction, position::BlockPos};

/// Consecutive precipitation volumes inside one column. Each contains
/// its own inclusive source plane. An offscreen roof can only close the
/// last, incomplete volume. Positions are always local, even on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WeatherBands {
    start: i32,
    end: i32,
    plane: i32,
    spacing: i32,
}

impl WeatherBands {
    /// The first plane controls the lowest exposed block in the column.
    pub fn new(start: i32, end: i32, plane: i32, spacing: i32) -> Self {
        debug_assert!(plane >= start || start >= end);
        debug_assert!(spacing > 0);
        Self {
            start,
            end,
            plane: plane.max(start),
            spacing: spacing.max(1),
        }
    }

    /// A solid or transparent barrier above the active column cannot
    /// block a lower sky which originates inside the column.
    pub fn sheltered(mut self) -> Self {
        if self.plane >= self.end {
            self.end = self.start;
        } else {
            let extra = (i64::from(self.end) - 1 - i64::from(self.plane)) % i64::from(self.spacing);
            self.end -= extra as i32;
        }
        self
    }

    /// Distance below the source, for positions in the repeating belts.
    pub fn below_sky(&self, y: i32) -> i32 {
        (i64::from(self.plane) - i64::from(y)).rem_euclid(i64::from(self.spacing)) as i32
    }

    pub fn at(mut self, y: i32) -> Option<std::ops::Range<i32>> {
        self.find(|span| span.contains(&y))
    }
}

impl Iterator for WeatherBands {
    type Item = std::ops::Range<i32>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.start >= self.end {
            return None;
        }
        let end = self.end.min(self.plane.saturating_add(1));
        let range = self.start..end;
        self.start = end;
        self.plane = self.plane.saturating_add(self.spacing);
        Some(range)
    }
}

fn climate<L: LevelAccess + ?Sized>(level: &L, pos: BlockPos) -> BlockPos {
    BlockPos::new(pos.x, level.weather_y(pos.y), pos.z)
}

fn sea_level<L: LevelAccess + ?Sized>(level: &L) -> i32 {
    level.sea_level()
}

impl Behaviours {
    fn biome_settings<L: LevelAccess + ?Sized>(
        &self,
        level: &L,
        pos: BlockPos,
    ) -> Option<BiomeTemperatureSettings> {
        let features = self.live_features()?;
        let biome = features.biome_id(level.biome_name(pos)?)?;
        features.biome_temperature(biome)
    }
    /// `Biome.getPrecipitationAt(pos, seaLevel)`.
    fn precipitation_kind(
        settings: BiomeTemperatureSettings,
        pos: BlockPos,
        sea: i32,
    ) -> BiomePrecipitation {
        if !settings.has_precipitation {
            BiomePrecipitation::None
        } else if settings.height_adjusted(pos, sea) < 0.15 {
            BiomePrecipitation::Snow
        } else {
            BiomePrecipitation::Rain
        }
    }
    /// `getHeightmapPos(MOTION_BLOCKING, pos)`: the sea level + 1 outside
    /// -30000000 <= x, z < 30000000 (`Level.getHeight`), else scanning down
    /// from the world surface (air neither blocks motion nor holds a fluid).
    pub fn motion_blocking_top<L: LevelAccess + ?Sized>(
        &self,
        level: &L,
        pos: BlockPos,
    ) -> BlockPos {
        if !(pos.x >= -30000000 && pos.z >= -30000000 && pos.x < 30000000 && pos.z < 30000000) {
            return BlockPos::new(pos.x, sea_level(level).wrapping_add(1), pos.z);
        }
        self.motion_top_in(level, pos, level.min_y()..level.max_y())
    }

    fn motion_top_in<L: LevelAccess + ?Sized>(
        &self,
        level: &L,
        pos: BlockPos,
        band: std::ops::Range<i32>,
    ) -> BlockPos {
        let blocks = self.tag("minecraft:blocks_motion_in_heightmap");
        let top = level.world_surface(pos.x, pos.z).min(band.end);
        for y in (band.start..top).rev() {
            let state = level.block_state(BlockPos::new(pos.x, y, pos.z));
            let fluid = self.fluid(state).kind() != FluidKind::Empty;
            if fluid || blocks.is_some_and(|t| t.contains(self.block(state))) {
                return BlockPos::new(pos.x, y + 1, pos.z);
            }
        }
        BlockPos::new(pos.x, band.start, pos.z)
    }
    /// Answers for one `ServerLevel.tickPrecipitation` at the column of `pos`;
    /// None without live features or a biome.
    pub fn precipitation_info<L: LevelAccess + ?Sized>(
        &self,
        level: &L,
        pos: BlockPos,
    ) -> Option<Precipitation> {
        let top = if let Some(bands) = level.weather_bands(pos.x, pos.z) {
            let band = bands.at(pos.y)?;
            let top = self.motion_top_in(level, pos, band.clone());
            // Do not freeze, fill or place snow outside this sky or inside
            // a cave just because its actual roof is in the next window.
            if top.y <= band.start || top.y >= band.end || level.sky_light(top) < 15 {
                return None;
            }
            top
        } else {
            self.motion_blocking_top(level, pos)
        };
        let below = BlockPos::new(top.x, top.y - 1, top.z);
        let settings = self.biome_settings(level, top)?;
        let sea = sea_level(level);
        let inside = |p: BlockPos| p.y >= level.min_y() && p.y < level.max_y();
        // Biome.shouldFreeze(level, below, true)
        let freezes_below = settings.height_adjusted(climate(level, below), sea) < 0.15
            && inside(below)
            && level.block_light(below) < 10
            && {
                let state = level.block_state(below);
                self.block(state) == self.named.water && self.fluid(state).is_source()
            }
            && [
                Direction::West,
                Direction::East,
                Direction::North,
                Direction::South,
            ]
            .into_iter()
            .any(|d| {
                let n = super::update::rel(below, d);
                !self.is_water_fluid(self.fluid(level.block_state(n)).kind())
            });
        // Biome.shouldSnow(level, top)
        let snows_at_top = Self::precipitation_kind(settings, climate(level, top), sea)
            == BiomePrecipitation::Snow
            && inside(top)
            && level.block_light(top) < 10
            && {
                let state = level.block_state(top);
                (self.is_air(state) || self.block(state) == self.named.snow)
                    && self.snow_survives(level, top)
            };
        let kind = match Self::precipitation_kind(settings, climate(level, below), sea) {
            BiomePrecipitation::None => PrecipitationKind::None,
            BiomePrecipitation::Rain => PrecipitationKind::Rain,
            BiomePrecipitation::Snow => PrecipitationKind::Snow,
        };
        Some(Precipitation {
            top,
            freezes_below,
            snows_at_top,
            kind,
        })
    }
    /// `SnowLayerBlock.canSurvive` for a default snow layer at `pos`.
    fn snow_survives<L: LevelAccess + ?Sized>(&self, level: &L, pos: BlockPos) -> bool {
        let below = level.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z));
        let block = self.block(below);
        if self.tags.cannot_support_snow_layer.contains(block) {
            return false;
        }
        if self.tags.support_override_snow_layer.contains(block) {
            return true;
        }
        self.collision_face_full(below, Direction::Up)
            || (block == self.named.snow && self.table.int(below, self.props.layers) == 8)
    }
    /// `Level.isRainingAt(pos)`.
    pub fn is_raining_at<L: LevelAccess + ?Sized>(&self, level: &L, pos: BlockPos) -> bool {
        if !level.is_raining() || level.sky_light(pos) < 15 {
            return false;
        }
        let top = if let Some(bands) = level.weather_bands(pos.x, pos.z) {
            let Some(band) = bands.at(pos.y) else {
                return false;
            };
            self.motion_top_in(level, pos, band)
        } else {
            self.motion_blocking_top(level, pos)
        };
        if top.y > pos.y {
            return false;
        }
        self.biome_settings(level, pos).is_some_and(|s| {
            Self::precipitation_kind(s, climate(level, pos), sea_level(level))
                == BiomePrecipitation::Rain
        })
    }
}
