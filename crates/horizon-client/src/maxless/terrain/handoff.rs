//! A single adjacent-frame transfer. The server captures the old resident
//! sections after the durable save barrier. The destination store determines
//! which slabs have authoritative rows before either generation entry point.
use super::{
    Chunk, FIRST_ISLAND, HEIGHT, ISLAND_REACH, MAINLAND_REACH, MAX, MIN, Section, Terrain, noise,
};
use crate::chunk::Light;
use crate::maxless::{Settings, Window};
use num_bigint::BigInt;
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const OVERLAP: usize = 16;
type Sections = [Arc<Section>; OVERLAP];

/// Immutable section snapshots for exactly one destination. No entities,
/// heightmaps, fluid or block-entity records, or work queues cross this boundary.
pub struct Handoff {
    id: [u8; 16],
    destination: BigInt,
    settings: Settings,
    overlap: Overlap,
}

pub(super) struct Overlap {
    first: usize,
    admitted: usize,
    remaining: AtomicUsize,
    entries: Mutex<Entries>,
}

struct Entries {
    columns: HashMap<(i32, i32), Sections>,
    reused: usize,
}

impl Handoff {
    /// Maximum previous columns examined during one frame transition.
    pub const MAX_COLUMNS: usize = 128;

    /// Number of columns admitted under both retention limits.
    pub fn columns(&self) -> usize {
        self.overlap.admitted
    }

    /// Call after the old window's durable save completes, in interest order.
    /// If either window is entirely outside a bound, its empty biome palette
    /// may differ from the slice of an intersecting window.
    pub fn capture<'a>(
        old: &Window,
        next: &Window,
        columns: impl IntoIterator<Item = &'a Arc<Chunk>>,
    ) -> Option<Self> {
        if old.world_id != next.world_id
            || old.settings != next.settings
            || !(128..=4096).contains(&next.settings.spacing)
            || &old.origin % 128 != BigInt::ZERO
        {
            return None;
        }
        let intersects = |w: &Window| {
            w.settings
                .floor
                .as_ref()
                .is_none_or(|floor| floor <= &(&w.origin + MAX))
                && w.settings
                    .ceiling
                    .as_ref()
                    .is_none_or(|ceiling| ceiling >= &(&w.origin + MIN))
        };
        let delta = i32::try_from(&next.origin - &old.origin).ok()?;
        if !matches!(delta, -128 | 128) || intersects(old) != intersects(next) {
            return None;
        }
        // A long, empty sky band costs only the sixteen continental climate
        // samples. Rebuilding that baseline is cheaper than retaining Arcs.
        let low = &next.origin + MIN;
        let high = &next.origin + MAX;
        let no_cap = next.settings.floor.as_ref().is_none_or(|y| y < &low)
            && next.settings.ceiling.as_ref().is_none_or(|y| y > &high);
        if low > BigInt::from(MAINLAND_REACH) && no_cap {
            let spacing = next.settings.spacing as i32;
            let reach = ISLAND_REACH + (spacing / 16).min(24);
            let (_, rem) = noise::split(&(&low - FIRST_ISLAND - reach), spacing);
            if (spacing - rem) % spacing > HEIGHT as i32 - 1 + 2 * reach {
                return None;
            }
        }
        let (source, first) = if delta == 128 { (8, 0) } else { (0, 8) };
        let mut retained = 0;
        let mut entries = HashMap::new();
        for c in columns.into_iter().take(Self::MAX_COLUMNS) {
            if c.layout() != crate::chunk::ColumnLayout::VANILLA {
                continue;
            }
            let slab = &c.sections[source..source + OVERLAP];
            // Conservatively charge shared allocations once per slot. The map
            // itself is bounded independently by MAX_COLUMNS.
            let bytes = slab
                .iter()
                .map(|s| size_of::<Section>() + 2 * size_of::<usize>() + s.heap_bytes())
                .sum::<usize>();
            if bytes > MAX_BYTES - retained {
                continue;
            }
            retained += bytes;
            entries.insert((c.x, c.z), std::array::from_fn(|i| Arc::clone(&slab[i])));
        }
        (!entries.is_empty()).then(|| Self {
            id: next.world_id,
            destination: next.origin.clone(),
            settings: next.settings.clone(),
            overlap: Overlap {
                first,
                admitted: entries.len(),
                remaining: AtomicUsize::new(entries.len()),
                entries: Mutex::new(Entries {
                    columns: entries,
                    reused: 0,
                }),
            },
        })
    }
}

impl Terrain {
    /// Install on the new world-scoped generator before sharing it with the
    /// destination's store or streaming workers. A different target falls
    /// back to ordinary procedural generation.
    pub fn install_handoff(&mut self, window: &Window, handoff: Option<Handoff>) {
        self.handoff = handoff
            .filter(|h| {
                h.id == window.world_id
                    && h.settings == window.settings
                    && h.destination == window.origin
                    && h.destination == self.frame_origin
            })
            .map(|h| h.overlap);
    }
}

impl Overlap {
    pub(super) fn pending(&self) -> bool {
        self.remaining.load(Ordering::Relaxed) != 0
    }

    pub(super) fn fill(&self, chunk: &mut Chunk, mut missing: [bool; 3]) -> [bool; 3] {
        if !self.pending() {
            return missing;
        }
        let sections = {
            let mut entries = self.entries.lock().expect("Maxless handoff");
            let Some(sections) = entries.columns.remove(&(chunk.x, chunk.z)) else {
                return missing;
            };
            if missing[self.first / 8..self.first / 8 + 2].contains(&true) {
                entries.reused += 1;
            }
            let remaining = entries.columns.len();
            self.remaining.store(remaining, Ordering::Relaxed);
            if remaining == 0 {
                self.report(entries.reused, remaining);
            }
            sections
        };
        for (i, mut section) in sections.into_iter().enumerate() {
            let pos = self.first + i;
            if !missing[pos / 8] {
                continue;
            }
            // Preserve only geometry. A source-window fringe, a temporary
            // emitter, or an edited roof can change either light nibble.
            if !matches!(section.light, Light::Uniform(0xf0)) {
                if let Some(unique) = Arc::get_mut(&mut section) {
                    unique.light = Light::Uniform(0xf0);
                } else {
                    section = Arc::new(Section {
                        blocks: section.blocks.clone(),
                        biomes: section.biomes.clone(),
                        light: Light::Uniform(0xf0),
                    });
                }
            }
            chunk.sections[pos] = section;
        }
        missing[self.first / 8..self.first / 8 + 2].fill(false);
        missing
    }

    fn report(&self, reused: usize, remaining: usize) {
        log::debug!(
            "Maxless handoff: {} columns admitted, {} reused, {} unrequested",
            self.admitted,
            reused,
            remaining
        );
    }
}

impl Drop for Overlap {
    fn drop(&mut self) {
        if let Ok(entries) = self.entries.get_mut() {
            let (used, remaining) = (entries.reused, entries.columns.len());
            if remaining > 0 {
                self.report(used, remaining);
            }
        }
    }
}
