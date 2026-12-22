//! Read-only coarse terrain outside live simulation windows. The caller
//! revokes views before admitting an intersecting writer. Pending edits
//! cannot cover these sections, even where writers share a physical page.
use super::*;
use crate::{
    assets::Assets,
    biome::Biomes,
    lod::{Column, Span, Surface},
    maxless::check_frame,
    streaming::{ChunkGenerator, LodSampler, LodSource},
};
use horizon_core::nbt::Tag;
use std::{ops::Range, sync::Weak};

#[cfg(test)]
mod tests;

// Five whole pages, or four whole pages and two partial edges. NULL
// bindings keep the slot of a missing prefix without allocating a new one.
type Pages = [Option<address::Key>; 6];
const _: () = assert!(COUNT == 5 * page::WIDTH);

struct Source {
    save: Weak<save::SaveDir>,
    band: ReadBand,
    terrain: Arc<Terrain>,
    assets: Arc<Assets>,
    biomes: Arc<Biomes>,
}

struct ReadBand {
    pages: Pages,
    visible: Range<i32>,
    reader: Arc<Mutex<Connection>>,
}

struct Sampler {
    source: Arc<Source>,
    natural: Box<dyn LodSampler>,
    reported: bool,
}

impl save::SaveDir {
    /// An integrated viewer's first or second 640-block band on either
    /// side. Only aligned 16×16 grids at stride 1, 2, 4, 8 or 16 are supported.
    /// Heights remain local to the adjacent band. An empty vector means no
    /// usable tile, whereas 256 empty columns are a valid view of air.
    pub fn adjacent_lod(
        self: &Arc<Self>,
        owner: &Window,
        seed: i64,
        dy: i32,
        visible: Range<i32>,
        assets: Arc<Assets>,
        biomes: Arc<Biomes>,
    ) -> Result<Arc<dyn LodSource>> {
        let store = self.maxless_store().ok_or("missing Maxless owner")?;
        let (origin, band) = store.adjacent_pages(owner, seed, dy, visible)?;
        let mut terrain =
            Terrain::for_lod(seed, &origin, assets.registry, &biomes, &owner.settings)?;
        terrain.connect_lod(owner, Some(store));
        Ok(Arc::new(Source {
            save: Arc::downgrade(self),
            band,
            terrain: Arc::new(terrain),
            assets,
            biomes,
        }))
    }
}

impl Store {
    fn adjacent_pages(
        &self,
        owner: &Window,
        seed: i64,
        dy: i32,
        visible: Range<i32>,
    ) -> Result<(BigInt, ReadBand)> {
        self.check()?;
        let height = SHAPE.height as u32;
        if ![height, height * 2].contains(&dy.unsigned_abs()) {
            return Err("invalid adjacent Maxless offset".into());
        }
        if visible.is_empty()
            || visible.start < BOTTOM
            || visible.end > SHAPE.max_y()
            || visible.start % HEIGHT != 0
            || visible.end % HEIGHT != 0
        {
            return Err("invalid adjacent Maxless interval".into());
        }
        // Moving by whole windows preserves the phase, including below zero.
        let base = BOTTOM - self.phase as i32 * HEIGHT;
        if owner.origin != self.owner {
            return Err("wrong adjacent Maxless owner".into());
        }
        let origin = &owner.origin + dy;
        check_frame(&origin)?;
        let reader = self.observer(seed, owner)?;
        let mut pages: Pages = Default::default();
        {
            let db = reader.lock().map_err(|_| "Maxless observer poisoned")?;
            let mut bind = address::reader(&db, &origin);
            for (i, key) in pages.iter_mut().enumerate().take(self.page_count()) {
                let bottom = base + (i * page::SPAN) as i32;
                if bottom < visible.end && bottom + page::SPAN as i32 > visible.start {
                    *key = bind(bottom)?;
                }
            }
        }
        Ok((
            origin,
            ReadBand {
                pages,
                visible,
                reader,
            },
        ))
    }
}

impl LodSource for Source {
    fn sampler(self: Arc<Self>) -> Box<dyn LodSampler> {
        Box::new(Sampler {
            natural: self.terrain.clone().lod_sampler(),
            source: self,
            reported: false,
        })
    }
}

impl LodSampler for Sampler {
    fn sample(&mut self, _: i32, _: i32) -> Option<Surface> {
        None
    }

    fn grid(&mut self, x: i32, z: i32, stride: i32, side: usize) -> Vec<Column> {
        if side != 16
            || !matches!(stride, 1 | 2 | 4 | 8 | 16)
            || (x | z) & 15 != 0
            || x.checked_add(15 * stride).is_none()
            || z.checked_add(15 * stride).is_none()
        {
            return Vec::new();
        }
        let Some(save) = self.source.save.upgrade() else {
            return Vec::new();
        };
        let Some(store) = save.maxless_store() else {
            return Vec::new();
        };
        let mut columns = self.natural.grid(x, z, stride, side);
        if columns.len() != 256 {
            return Vec::new();
        }
        for column in &mut columns {
            if column
                .spans
                .windows(2)
                .any(|pair| pair[0].max > pair[1].min)
            {
                resolve_overlap(column);
            }
        }
        if let Err(error) = self
            .source
            .project(store, x >> 4, z >> 4, stride, &mut columns)
        {
            if !self.reported {
                log::warn!("Skipping adjacent Maxless terrain at {x} {z}: {error}");
                self.reported = true;
            }
            return Vec::new();
        }
        // Apply the same cut to generated and saved columns, including
        // the all-unvisited fast path and narrow strips for liquid edges.
        let visible = &self.source.band.visible;
        if visible.start != BOTTOM || visible.end != SHAPE.max_y() {
            for column in &mut columns {
                let original = std::mem::take(column);
                for &span in &original.spans {
                    let min = span.min.max(visible.start as i16);
                    let max = span.max.min(visible.end as i16);
                    if min < max {
                        column.push(Span { min, max, ..span });
                    }
                }
            }
        }
        columns
    }
}

impl Source {
    fn bindings(&self) -> [Option<&[u8]>; 6] {
        self.band
            .pages
            .each_ref()
            .map(|k| k.as_ref().map(address::Key::stored))
    }

    /// The only SQL work for an untouched tile. Equality on X keeps the
    /// Z interval bounded by the composite index. The active reader's
    /// temporary frame and sky-probe keys are never changed or consulted.
    fn coverage(&self, x: i32, z: i32, width: i32) -> Result<[u16; 16]> {
        let mut covered = [0u16; 16];
        let [a, b, c, d, e, f] = self.bindings();
        let db = self
            .band
            .reader
            .lock()
            .map_err(|_| "Maxless observer poisoned")?;
        let mut query = db.prepare_cached(
            "WITH dx(i) AS (VALUES (0),(1),(2),(3),(4),(5),(6),(7),
                                   (8),(9),(10),(11),(12),(13),(14),(15)),
                  band(bottom) AS (VALUES (?1),(?2),(?3),(?4),(?5),(?6))
             SELECT dx.i, s.z-?8 FROM dx CROSS JOIN band CROSS JOIN slabs AS s
             WHERE dx.i<?9 AND s.kind='region' AND s.bottom=band.bottom
             AND s.x=?7+dx.i AND s.z>=?8 AND s.z<?8+?9",
        )?;
        let mut rows = query.query(params![a, b, c, d, e, f, x, z, width])?;
        while let Some(row) = rows.next()? {
            let dx = usize::from(row.get::<_, u8>(0)?);
            let dz: u8 = row.get(1)?;
            covered[dx] |= 1 << dz;
        }
        Ok(covered)
    }

    /// Borrow the query-only connection for one column at a time. Release
    /// it before decompressing, verifying or projecting any sections.
    fn sections(
        &self,
        store: &Store,
        key: Coord,
        budget: &mut usize,
    ) -> Result<([bool; COUNT], Vec<Tag>)> {
        let [a, b, c, d, e, f] = self.bindings();
        let mut blobs = Vec::new();
        let allowance = (*budget).min(Limits::saved().max_bytes);
        let mut remaining = allowance;
        {
            let db = self
                .band
                .reader
                .lock()
                .map_err(|_| "Maxless observer poisoned")?;
            let mut query = db.prepare_cached(
                "WITH band(slot,bottom) AS (VALUES (0,?1),(1,?2),(2,?3),(3,?4),(4,?5),(5,?6))
                 SELECT band.slot, CASE WHEN length(s.payload)<=?9 THEN s.payload END
                 FROM band CROSS JOIN slabs AS s
                 WHERE s.kind='region' AND s.bottom=band.bottom AND s.x=?7 AND s.z=?8",
            )?;
            let mut rows = query.query(params![a, b, c, d, e, f, key.0, key.1, page::maximum()])?;
            while let Some(row) = rows.next()? {
                let slot = usize::from(row.get::<_, u8>(0)?);
                let data = row.get_ref(1)?.as_blob()?;
                remaining = remaining
                    .checked_sub(data.len())
                    .ok_or("oversized far tile")?;
                blobs.push((slot, data.to_vec()));
            }
        }
        let mut present = [false; COUNT];
        let mut sections = Vec::new();
        for (slot, blob) in blobs {
            let bottom = self.band.pages[slot]
                .as_ref()
                .ok_or("missing far page key")?;
            page::visit("region", key, bottom, &blob, |n, source, raw| {
                remaining = remaining
                    .checked_sub(raw.len())
                    .ok_or("oversized far tile")?;
                let index = store.first(slot) + n as i32;
                // Validate and charge the whole page, but do not decode
                // blocks from a live writer's half of a shared page.
                if self.band.visible.contains(&(BOTTOM + index * HEIGHT)) {
                    let index = index as usize;
                    present[index] = true;
                    sections.push(slabs::far_section(
                        key,
                        page::decode_record(source, raw)?,
                        index,
                    )?);
                }
                Ok(())
            })?;
        }
        *budget -= allowance - remaining;
        Ok((present, sections))
    }

    fn project(
        &self,
        store: &Store,
        x: i32,
        z: i32,
        stride: i32,
        out: &mut [Column],
    ) -> Result<()> {
        store.check()?;
        if self.band.pages.iter().all(Option::is_none) {
            return Ok(());
        }
        let covered = self.coverage(x, z, stride)?;
        let width = stride as usize;
        let cells = 16 / width;
        // Work is bounded by one tile of at most 256 candidate columns.
        // Charge compressed and decoded bytes, one save budget per
        // column and four per tile, even for exceptionally dense NBT.
        let mut budget = 4 * Limits::saved().max_bytes;
        for (dx, mut bits) in covered.into_iter().enumerate() {
            while bits != 0 {
                let dz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let (occupied, sections) =
                    self.sections(store, (x + dx as i32, z + dz as i32), &mut budget)?;
                if sections.is_empty() {
                    continue;
                }
                let mut saved = save::decode_lod_sections(
                    &sections,
                    &self.assets,
                    &self.biomes,
                    SHAPE.column(),
                    SHAPE.sky_light,
                    store
                        .far_light()
                        .map(|(_, tables)| (self.terrain.far_sky, tables)),
                )
                .ok_or("invalid adjacent Maxless section palette")?;
                // Saved pages omit all transient lighting. Use this
                // band's projection, not the live frame's local Y.
                self.terrain.shade_saved(
                    (x + dx as i32, z + dz as i32),
                    Arc::make_mut(&mut saved),
                    Some(&occupied),
                );
                for row in 0..cells {
                    for col in 0..cells {
                        let i = (dz * cells + row) * 16 + dx * cells + col;
                        let reduced = Column::reduced(&saved, col * width, row * width, width);
                        out[i] = overlay(&out[i], reduced, &occupied);
                    }
                }
            }
        }
        Ok(())
    }
}

/// A low island can cut through a tall peak. As in native generation,
/// the island's later runs replace the mainland only where they overlap.
fn resolve_overlap(column: &mut Column) {
    let mut layers = [None; SHAPE.height as usize];
    for &span in &column.spans {
        let low = (i32::from(span.min) - BOTTOM) as usize;
        let high = (i32::from(span.max) - BOTTOM) as usize;
        layers[low..high].fill(Some(span));
    }
    *column = Column::default();
    for (i, layer) in layers.into_iter().enumerate() {
        if let Some(span) = layer {
            let min = (BOTTOM + i as i32) as i16;
            column.push(Span {
                min,
                max: min + 1,
                ..span
            });
        }
    }
}

/// A saved all-air section removes every procedural face in its interval.
/// A missing section keeps the same far sample as an unvisited column
/// without generating a gameplay chunk.
fn overlay(natural: &Column, saved: Column, present: &[bool; COUNT]) -> Column {
    if !present.contains(&false) {
        return saved;
    }
    let mut result = Column::default();
    let mut first = 0;
    while first < COUNT {
        let mut end = first + 1;
        while end < COUNT && present[end] == present[first] {
            end += 1;
        }
        let from = (BOTTOM + first as i32 * HEIGHT) as i16;
        let to = (BOTTOM + end as i32 * HEIGHT) as i16;
        let source = if present[first] { &saved } else { natural };
        for &span in &source.spans {
            let min = span.min.max(from);
            let max = span.max.min(to);
            if min < max {
                result.push(Span { min, max, ..span });
            }
        }
        first = end;
    }
    result
}
