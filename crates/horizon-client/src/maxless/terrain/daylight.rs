use super::*;
use crate::chunk::sky_frame::SkyFrame;
use crate::light::LightTables;
use std::collections::BTreeMap;

// Direct skylight loses one level per block of water. Bound the bed
// without splitting the surface or brightening an existing shadow.
pub(super) fn bed_sky(depth: i32) -> u16 {
    ((15 - depth.clamp(0, 15)) as u16) << 4
}

/// Maxless has one illuminated sky per island belt. The continental surface
/// shares the first belt's sun; its daylight can enter cave mouths and shafts
/// to this global depth. Below it, ordinary light propagation still applies.
pub(super) const LOWEST_SUN: i32 = -256;

#[derive(Default)]
pub(super) struct Daylight {
    planes: Box<[i32]>,
    floor: i32,
    scan_top: i32,
    /// Only windows that can contain geometry between our top and its sky.
    above: Vec<(i32, Terrain)>,
}

/// Lowest possible direct sky and the first source plane at or above the
/// window bottom. Weather and light must always agree on the same grid.
pub(crate) fn sky_grid(origin: &BigInt, spacing: i32) -> (i32, i32) {
    let first = FIRST_ISLAND + spacing / 2;
    let zero = mainland_zero(origin);
    let plane = if zero + first >= MIN {
        zero + first
    } else {
        MIN + (first - MIN - sky_phase(origin, spacing)).rem_euclid(spacing)
    };
    (zero + LOWEST_SUN, plane)
}

/// Limits the sky component of the coarse mesh. A configured bedrock sheet
/// seals every column up to the next source. Even empty air loses one level
/// per block beyond the last direct source. A face can use an adjacent cell.
#[derive(Clone, Copy)]
pub(crate) struct FarSky {
    floor: i32,
    top: i32,
}

impl FarSky {
    pub(super) fn new(origin: &BigInt, zero: i32, spacing: i32, ceiling: i32) -> Self {
        let top = if ceiling <= zero + FIRST_ISLAND + spacing / 2 {
            // The mainland shares the first sky. Even that sky is sealed.
            MIN - 16
        } else if ceiling > MAX + spacing {
            // Common case, including unlimited worlds. No large remainder.
            MAX
        } else {
            // A cap on a source plane blocks that source too. Work from
            // the local grid even when the origin is wider than a machine word.
            let (_, plane) = sky_grid(origin, spacing);
            ceiling - 1 - (ceiling - 1 - plane).rem_euclid(spacing)
        };
        Self {
            floor: zero + LOWEST_SUN,
            top,
        }
    }

    pub(crate) fn light(self, y: i32) -> u16 {
        let distance = (self.floor - y).max(y - self.top);
        ((16 - distance).clamp(0, 15) as u16) << 4
    }

    /// The natural surface and crowns are above the lowest direct sky.
    /// Only the 14 rows of indirect light can require single-row runs.
    pub(super) fn surface(self, low: i32, high: i32, mut emit: impl FnMut(i32, i32, u16)) {
        debug_assert!(low >= self.floor);
        let lit = high.min(self.top + 1);
        if low <= lit {
            emit(low, lit, 0xf0);
        }
        for y in low.max(self.top + 2)..=high.min(self.top + 15) {
            emit(y, y, self.light(y));
        }
        let dark = low.max(self.top + 16);
        if dark <= high {
            emit(dark, high, 0);
        }
    }
}

/// A far mainland preview has no light engine. Project the natural
/// footprint of the first island belt onto its sky-lit surface. Nearby
/// open lanes lend one less level per lateral block. This estimates the
/// shortest path along the four axes without generating neighboring chunks.
/// The saved overlay and received lighting still own their actual cells.
#[derive(Default)]
pub(super) struct MainlandShade(Option<(i32, u16)>);

impl MainlandShade {
    /// Reuse the natural shadow already projected on the mainland.
    /// Upper belts have their own independent daylight source.
    pub(super) fn underside(&self, layer: SkyLayer, x: i64, z: i64) -> u16 {
        if layer.first
            && let Some((_, sky)) = self.0
        {
            return sky;
        }
        Self::under(layer, x, z)
    }

    fn under(layer: SkyLayer, x: i64, z: i64) -> u16 {
        let mut nearest: i64 = 15;
        for (dx, dz) in [(1_i64, 0_i64), (-1, 0), (0, 1), (0, -1)] {
            let open = |n: i64| layer.land(x + n * dx, z + n * dz).is_none();
            let mut lower = 0;
            // Stop as soon as this direction cannot beat the best
            // known opening. Probe intermediate gaps across arches.
            for step in [3, 8, 14] {
                let upper = step.min(nearest - 1);
                if upper <= lower {
                    break;
                }
                if open(upper) {
                    nearest = upper;
                    while lower + 1 < nearest {
                        let mid = (lower + nearest) / 2;
                        if open(mid) {
                            nearest = mid;
                        } else {
                            lower = mid;
                        }
                    }
                    break;
                }
                lower = upper;
            }
            if nearest == 1 {
                break;
            }
        }
        ((15 - nearest) as u16) << 4
    }

    pub(super) fn limit(&mut self, terrain: &Terrain, x: i64, z: i64, y: i32, light: u16) -> u16 {
        if light & 0xff == 0 || y > terrain.zero + MAINLAND_REACH + 32 {
            return light;
        }
        let Some(layer) = terrain.first_sky else {
            return light;
        };
        let (bottom, sky) = *self.0.get_or_insert_with(|| {
            let Some(land) = layer.land(x, z) else {
                return (i32::MIN, 0xf0);
            };
            (land.bottom, Self::under(layer, x, z))
        });
        if y < bottom {
            (light & 0xff00) | (light & 0xff).min(sky)
        } else {
            light
        }
    }
}

/// Optional join data for the renderer. The server's movement limits and
/// chunk contents remain authoritative. Reproject only on a window change.
pub struct CeilingSky {
    last_source: Option<BigInt>,
    local_top: f64,
}

impl CeilingSky {
    pub fn from_hint(data: &[u8], origin: &BigInt, spacing: u16) -> Option<Self> {
        if !horizon_protocol::packets::custom_payload::valid_maxless_ceiling(data)
            || !(128..=4096).contains(&spacing)
        {
            return None;
        }
        // Camera interpolation and spectator offsets can put the eye just
        // outside the block interval. Keep the exact source across rebases.
        let spacing = i32::from(spacing);
        let first = FIRST_ISLAND + spacing / 2;
        let end = BigInt::from_bytes_be(Sign::Plus, data) - 1i32;
        let last_source = (end >= BigInt::from(first)).then(|| {
            let offset = (&end - first) % spacing;
            end - offset
        });
        let mut sky = Self {
            last_source,
            local_top: f64::NEG_INFINITY,
        };
        sky.project(origin);
        Some(sky)
    }

    pub fn project(&mut self, origin: &BigInt) {
        self.local_top = match &self.last_source {
            Some(source) => match super::super::local_bound(source, origin) {
                Some(local) => f64::from(local),
                None if source > origin => f64::INFINITY,
                None => f64::NEG_INFINITY,
            },
            None => f64::NEG_INFINITY,
        };
    }

    pub fn visibility(&self, local: f64) -> f32 {
        ((self.local_top + 16.0 - local) / 16.0).clamp(0.0, 1.0) as f32
    }
}

impl Daylight {
    pub(super) fn new(
        seed: i64,
        origin: &BigInt,
        settings: &crate::maxless::Settings,
        terrain: &Terrain,
    ) -> Self {
        let spacing = settings.spacing as i32;
        let (floor, mut plane) = sky_grid(origin, spacing);
        if floor > MAX {
            return Self {
                floor,
                scan_top: MAX,
                ..Self::default()
            };
        }
        let mut planes = Vec::new();
        while plane < MAX && plane < terrain.ceiling {
            planes.push(plane);
            plane += spacing;
        }
        if plane >= terrain.ceiling {
            // A fixed bedrock lid cannot be opened. Do not light the air
            // outside it: a resident column's distant summary uses the
            // brightest adjacent cell for both faces of a one-block slab.
            // No source above the window also means no external scan.
            plane = MAX;
        } else if plane == MAX {
            planes.push(plane);
        }
        let mut above = Vec::new();
        let mut offset = HEIGHT as i32;
        while offset + MIN <= plane {
            let low = offset + MIN;
            let high = (offset + MAX).min(plane);
            // The source plane is half a spacing above its nominal island
            // belt. Bounds include the belt's maximum 24 blocks of drift
            // and the terrain/trees' 130-block envelope on either side.
            let reach = ISLAND_REACH + (spacing / 16).min(24);
            let nominal = low - reach + (plane - spacing / 2 - (low - reach)).rem_euclid(spacing);
            let possible_land = low <= terrain.zero + MAINLAND_REACH
                || (nominal <= high + reach && high + reach >= terrain.zero + FIRST_ISLAND);
            let cap =
                (low..=high).contains(&terrain.floor) || (low..=high).contains(&terrain.ceiling);
            if high < terrain.floor || low > terrain.ceiling || !(possible_land || cap) {
                offset += HEIGHT as i32;
                continue;
            }
            let neighbor = Terrain::geometry(
                seed,
                &(origin + offset),
                settings,
                terrain.mat.clone(),
                terrain.biomes.clone(),
            );
            let upper = MAX.min(plane - offset);
            let can_contain_terrain = neighbor.zero + MAINLAND_REACH >= MIN
                || neighbor
                    .layers
                    .iter()
                    .any(|l| l.datum + ISLAND_REACH >= MIN && l.datum - ISLAND_REACH <= upper);
            if can_contain_terrain || cap {
                above.push((offset, neighbor));
            }
            offset += HEIGHT as i32;
        }
        Self {
            planes: planes.into_boxed_slice(),
            floor,
            scan_top: plane,
            above,
        }
    }
}

impl Terrain {
    /// The page codec deliberately omits transient light. A saved chunk
    /// under an island must not become a square skylight among otherwise
    /// identical procedural samples. Only limit the sky, never emission.
    pub(crate) fn shade_saved(
        &self,
        (cx, cz): (i32, i32),
        columns: &mut [Column; 256],
        present: Option<&[bool; SLABS]>,
    ) {
        for (i, column) in columns.iter_mut().enumerate() {
            if column.spans.is_empty() {
                continue;
            }
            // Reconstructed pages may contain edited or drained rivers.
            // Use only consecutive water actually present above a face.
            let mut depth = 0;
            let mut bottom = None;
            for span in column.spans.iter_mut().rev() {
                if bottom != Some(span.max) {
                    depth = 0;
                }
                if span.state.0 == self.mat.id(Block::Water) {
                    depth += i32::from(span.max) - i32::from(span.min);
                } else if depth > 0 {
                    span.light = (span.light & 0xff00) | (span.light & 0xff).min(bed_sky(depth));
                    depth = 0;
                }
                bottom = Some(span.min);
            }
            let x = i64::from(cx) * 16 + (i % 16) as i64;
            let z = i64::from(cz) * 16 + (i / 16) as i64;
            // The first roof can be above this window. Higher belts
            // have independent skies and shade only their own rock.
            for layer in self.first_sky.into_iter().chain(
                self.layers
                    .iter()
                    .copied()
                    .filter(|l| !l.first || self.first_sky.is_none()),
            ) {
                let Some(land) = layer.land(x, z) else {
                    continue;
                };
                // A completely excavated roof lets light through. An
                // omitted slab, however, still contains procedural rock.
                if land.bottom >= MIN
                    && land.top <= MAX
                    && present.is_none_or(|mask| {
                        let slab = |y| ((y - MIN) / SLAB_HEIGHT) as usize;
                        mask[slab(land.bottom)..=slab(land.top)].iter().all(|&v| v)
                    })
                    && !column
                        .spans
                        .iter()
                        .any(|s| i32::from(s.max) > land.bottom && i32::from(s.min) <= land.top)
                {
                    continue;
                }
                // Match geology's upper four sunlit rows. A saved run
                // may cross the light boundary without changing material.
                let lo = if layer.first { MIN } else { land.bottom };
                let hi = (land.top - 3).max(land.bottom);
                if lo >= hi
                    || !column.spans.iter().any(|s| {
                        i32::from(s.min) < hi && i32::from(s.max) > lo && s.light & 0xff != 0
                    })
                {
                    continue;
                }
                let sky = MainlandShade::under(layer, x, z);
                for cut in [lo, hi] {
                    if let Some(i) = column.spans.iter().position(|s| {
                        i32::from(s.min) < cut && cut < i32::from(s.max) && s.light & 0xff > sky
                    }) {
                        let mut upper = column.spans[i];
                        upper.min = cut as i16;
                        column.spans[i].max = upper.min;
                        column.spans.push(upper);
                        column.spans[i + 1..].rotate_right(1);
                    }
                }
                for span in &mut column.spans {
                    if i32::from(span.min) >= lo && i32::from(span.max) <= hi {
                        span.light = (span.light & 0xff00) | (span.light & 0xff).min(sky);
                    }
                }
            }
        }
    }

    /// Inclusive local block Y of the sky plane controlling the top of this
    /// window. A value within the window requires no saved overhead sections.
    pub fn sky_probe_end(&self) -> i32 {
        self.daylight.scan_top
    }

    /// Rebuild the transient daylight boundary after constructing a column
    /// from absolute saved sections, using the untouched procedural terrain.
    pub fn attach_sky(&self, chunk: &mut Chunk) {
        self.install_sky(
            chunk,
            std::iter::empty(),
            |above, below| self.stops_generated_sky(above, below),
            |_| false,
        );
    }

    /// Saved sections are complete replacements (including excavated air)
    /// keyed by local section Y, starting just above this frame.
    /// Only sections up to and including the sky plane can affect the result.
    pub fn attach_sky_with(
        &self,
        chunk: &mut Chunk,
        tables: &LightTables,
        overrides: impl IntoIterator<Item = (i32, Arc<Section>)>,
        blocks_rain: impl Fn(u32) -> bool,
    ) {
        self.install_sky(
            chunk,
            overrides,
            |a, b| tables.stops_sky_ray(a, b),
            blocks_rain,
        );
    }

    fn install_sky(
        &self,
        chunk: &mut Chunk,
        overrides: impl IntoIterator<Item = (i32, Arc<Section>)>,
        occludes: impl Fn(u32, u32) -> bool,
        blocks_rain: impl Fn(u32) -> bool,
    ) {
        let d = &self.daylight;
        // Test motion during the same bounded scan as sunlight. A solid
        // glass roof transmits light but must still keep the player dry.
        let mut shelter = [0u64; 4];
        let incoming = d.incoming(chunk.x, chunk.z, overrides, occludes, |i, state| {
            if state != 0 && blocks_rain(state) {
                shelter[i / 64] |= 1u64 << (i % 64);
            }
        });
        if shelter != [0; 4] {
            for (i, lane) in incoming.iter().enumerate() {
                if lane.is_none() {
                    shelter[i / 64] &= !(1u64 << (i % 64));
                }
            }
        }
        let frame = SkyFrame::new(d.planes.clone(), d.floor, incoming).with_rain_shelter(shelter);
        chunk.sky_frame = Some(Arc::new(frame));
    }
}

impl Daylight {
    fn incoming(
        &self,
        cx: i32,
        cz: i32,
        overrides: impl IntoIterator<Item = (i32, Arc<Section>)>,
        occludes: impl Fn(u32, u32) -> bool,
        weather: impl FnMut(usize, u32),
    ) -> [Option<u32>; 256] {
        if self.floor > MAX || self.scan_top == MAX {
            return [None; 256];
        }
        let range = (MAX + 1) / 16..=self.scan_top.div_euclid(16);
        let mut sections = BTreeMap::new();
        for (sy, section) in overrides {
            if range.contains(&sy) {
                sections.insert(sy, section);
            }
        }
        if self.sealed_below_mainland(cx, cz, &sections, &occludes) {
            return [None; 256];
        }
        for (offset, neighbor) in &self.above {
            // Only the sections up to this belt's daylight plane can affect a ray.
            let end = (self.scan_top - offset).div_euclid(16) * 16 + 16;
            let generated = if end > MAX {
                neighbor.base_column(cx, cz)
            } else {
                let probe = ColumnLayout::new(MIN, end - MIN).expect("aligned sky probe");
                neighbor.generate_band::<true>(cx, cz, probe)
            };
            for (i, section) in generated.sections.into_iter().enumerate() {
                let sy = (offset + MIN) / 16 + i as i32;
                if sy * 16 <= self.scan_top && !section.is_uniform(0) {
                    sections.entry(sy).or_insert(section);
                }
            }
        }
        above_frame(&sections, self.scan_top, occludes, weather)
    }

    /// Every lane must contain an actual blocked downward edge between the
    /// frame and its source. The first block's unseen neighbor is unknown.
    fn sealed_below_mainland(
        &self,
        cx: i32,
        cz: i32,
        saved: &BTreeMap<i32, Arc<Section>>,
        occludes: &impl Fn(u32, u32) -> bool,
    ) -> bool {
        let Some((offset, neighbor)) = self.above.first() else {
            return false;
        };
        // Absolute -64..-17 lies in the generator's inexpensive deep branch.
        // Use the same clipped, decorated geometry as an exposed handoff band.
        let low = neighbor.zero - 64;
        let end = neighbor.zero - 16;
        if low < MIN || end > MAX + 1 || offset + low <= MAX || offset + end - 1 > self.scan_top {
            return false;
        }
        let Ok(layout) = ColumnLayout::new(low, end - low) else {
            return false;
        };
        let sy = (offset + low) / 16..(offset + end) / 16;
        // A stored all-air section is as authoritative as a stored roof.
        if saved.range(sy).next().is_some() {
            return false;
        }
        let band = neighbor.generate_band::<true>(cx, cz, layout);
        (0..256).all(|lane| {
            let mut previous = None;
            for section in band.sections.iter().rev() {
                for y in (0..16).rev() {
                    let block = section.get(y * 256 + lane);
                    if previous.is_some_and(|top| occludes(top, block)) {
                        return true;
                    }
                    previous = Some(block);
                }
            }
            false
        })
    }
}

fn above_frame(
    sections: &BTreeMap<i32, Arc<Section>>,
    top: i32,
    occludes: impl Fn(u32, u32) -> bool,
    mut weather: impl FnMut(usize, u32),
) -> [Option<u32>; 256] {
    let mut lanes = [Some(0); 256];
    let mut next = top;
    let mut row = |lanes: &mut [Option<u32>; 256], block: &dyn Fn(usize) -> u32| {
        let mut any = false;
        for (i, lane) in lanes.iter_mut().enumerate() {
            if let Some(prev) = *lane {
                let b = block(i);
                *lane = (!occludes(prev, b)).then_some(b);
                if lane.is_some() {
                    weather(i, b);
                    any = true;
                }
            }
        }
        any
    };
    for (&sy, section) in sections.iter().rev() {
        let low = sy * 16;
        if next > low + 15 && !row(&mut lanes, &|_| 0) {
            return lanes;
        }
        let high = next.min(low + 15);
        if section.blocks.bits() == 0 {
            let b = section.get(0);
            if !row(&mut lanes, &|_| b) || (high > low && !row(&mut lanes, &|_| b)) {
                return lanes;
            }
        } else {
            for y in (low..=high).rev() {
                if !row(&mut lanes, &|i| section.get((y - low) as usize * 256 + i)) {
                    return lanes;
                }
            }
        }
        next = low - 1;
    }
    if next > MAX {
        row(&mut lanes, &|_| 0);
    }
    lanes
}

#[cfg(test)]
mod tests {
    use super::*;
    fn terrain(origin: i32) -> Terrain {
        Terrain::with_materials(
            1337,
            &origin.into(),
            &crate::maxless::Settings {
                floor: None,
                ceiling: None,
                spacing: 256,
                structures: true,
            },
            Materials::for_test(),
            BiomeIds::for_test(),
        )
    }

    #[test]
    fn a_fixed_roof_stops_external_and_in_window_sources_but_keeps_the_lower_sky() {
        // The first two skies sit at 361 and 623. The bedrock plane
        // lies outside, exactly on, then inside the top row of the frame.
        for origin in [144, 176, 256] {
            let t = Terrain::with_materials(
                1337,
                &origin.into(),
                &crate::maxless::Settings {
                    ceiling: Some(623.into()),
                    floor: None,
                    spacing: 262,
                    structures: true,
                },
                Materials::for_test(),
                BiomeIds::for_test(),
            );
            let c = t.column(0, 0);
            let frame = c.sky_frame.as_ref().unwrap();
            assert_eq!(frame.above(0, 0), None);
            assert!(!frame.admits_rain(0, 0));
            assert_eq!(frame.planes.as_ref(), &[361 - origin]);
        }
    }

    #[test]
    fn saved_out_of_frame_roof_only_blocks_its_own_lanes() {
        let origin = 319 - MAX; // keep the first sky plane above the receiver
        let t = terrain(origin);
        assert_eq!(t.sky_probe_end(), 358 - origin);
        let mut c = t.column(0, 0);
        assert_eq!(c.sky_frame.as_ref().unwrap().above(8, 8), Some(0));
        let mut roof = Section::default();
        let y = 336 - origin;
        roof.set(crate::chunk::index(8, y, 8), 1);
        t.install_sky(&mut c, [(y / 16, Arc::new(roof))], |_, b| b != 0, |_| false);
        let frame = c.sky_frame.as_ref().unwrap();
        assert_eq!(frame.above(8, 8), None);
        assert_eq!(frame.above(9, 8), Some(0));
    }

    #[test]
    fn excavating_an_offscreen_generated_island_reopens_the_light_path() {
        let t = terrain(447 - MAX); // below the second island belt
        let (x, z) = t
            .daylight
            .above
            .iter()
            .find_map(|(shift, g)| {
                g.layers.iter().find_map(|layer| {
                    (0..240).step_by(8).find_map(|x| {
                        (0..240).step_by(8).find_map(|z| {
                            let land = layer.land(x, z)?;
                            (land.top + shift > MAX && land.top + shift < t.sky_probe_end())
                                .then_some((x as i32, z as i32))
                        })
                    })
                })
            })
            .unwrap();
        let mut c = t.column(x >> 4, z >> 4);
        assert_eq!(c.sky_frame.as_ref().unwrap().above(x, z), None);
        let air = Arc::new(Section::default());
        t.install_sky(
            &mut c,
            ((MAX + 1) / 16..=t.sky_probe_end() / 16).map(|sy| (sy, Arc::clone(&air))),
            |_, b| b != 0,
            |_| false,
        );
        assert_eq!(c.sky_frame.as_ref().unwrap().above(x, z), Some(0));
    }

    #[test]
    fn mainland_probe_matches_the_decorated_neighbor() {
        for origin in [-640, -512] {
            let t = terrain(origin);
            let (offset, neighbor) = &t.daylight.above[0];
            let low = neighbor.zero - 64;
            let layout = ColumnLayout::new(low, 48).unwrap();
            assert_eq!(origin + offset + low, -64);
            for (x, z) in [(0, 0), (-7, 13), (29, -87)] {
                let band = neighbor.generate_band::<true>(x, z, layout);
                let full = neighbor.base_column(x, z);
                let start = ((low - MIN) / 16) as usize;
                for (i, section) in band.sections.iter().enumerate() {
                    for cell in 0..4096 {
                        assert_eq!(section.get(cell), full.sections[start + i].get(cell));
                    }
                }
            }
        }
    }

    #[test]
    fn saved_air_through_the_mainland_probe_reopens_direct_sky() {
        let t = terrain(-640);
        let air = Arc::new(Section::default());
        let mut replacements: Vec<_> = ((MAX + 1) / 16..=t.sky_probe_end() / 16)
            .map(|sy| (sy, Arc::clone(&air)))
            .collect();
        let mut roof = Section::default();
        roof.set(crate::chunk::index(3, 3, 7), 1);
        roof.set(crate::chunk::index(3, 4, 7), 1);
        replacements.push(((640 - 64) / 16, Arc::new(roof)));
        let rays = t
            .daylight
            .incoming(0, 0, replacements, |a, b| a != 0 && b != 0, |_, _| {});
        for (i, value) in rays.into_iter().enumerate() {
            assert_eq!(value, (i != 7 * 16 + 3).then_some(0));
        }
    }
}
