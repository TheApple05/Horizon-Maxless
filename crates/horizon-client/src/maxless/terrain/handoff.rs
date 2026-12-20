//! A single adjacent-frame transfer. The server captures the old resident
//! sections after the durable save barrier. The destination store determines
//! which slabs have authoritative rows before either generation entry point.
use super::{
    Chunk, FIRST_ISLAND, HEIGHT, ISLAND_REACH, MAINLAND_REACH, MAX, MIN, SLAB_SECTIONS, Section,
    Terrain, noise,
};
use crate::chunk::Light;
use crate::maxless::{SHAPE, SLABS, STRIDE, Settings, Window};
use num_bigint::BigInt;
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// A full 29-by-29 square of dense cave columns can retain about 61 MiB.
// This is a limit on existing snapshot references, not a new allocation
// per transition or player. A worker consumes each column at most once.
const MAX_BYTES: usize = 64 * 1024 * 1024;
const OVERLAP: usize = HEIGHT / 16 - SLAB_SECTIONS;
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
    /// A 12-chunk view plus two streaming rings. Players share the same
    /// column and byte budgets, regardless of their configured view distance.
    pub const RADIUS: i32 = 14;
    pub const MAX_COLUMNS: usize = (2 * Self::RADIUS as usize + 1).pow(2);

    /// Number of columns admitted under both retention limits.
    pub fn columns(&self) -> usize {
        self.overlap.admitted
    }

    /// Call after the old window's durable save completes, in interest order.
    pub fn capture<'a>(
        old: &Window,
        next: &Window,
        columns: impl IntoIterator<Item = &'a Arc<Chunk>>,
    ) -> Option<Self> {
        if old.world_id != next.world_id
            || old.settings != next.settings
            || !(128..=4096).contains(&next.settings.spacing)
            || &old.origin % STRIDE != BigInt::ZERO
        {
            return None;
        }
        let delta = i32::try_from(&next.origin - &old.origin).ok()?;
        if delta != -STRIDE && delta != STRIDE {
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
        let (source, first) = if delta == STRIDE {
            (SLAB_SECTIONS, 0)
        } else {
            (0, SLAB_SECTIONS)
        };
        let mut retained = 0;
        let mut entries = HashMap::new();
        let fixed = OVERLAP * (size_of::<Section>() + 2 * size_of::<usize>());
        for c in columns.into_iter().take(Self::MAX_COLUMNS) {
            if fixed > MAX_BYTES - retained {
                break;
            }
            if c.layout() != SHAPE.column() {
                continue;
            }
            let slab = &c.sections[source..source + OVERLAP];
            // Conservatively charge shared allocations once per slot. The map
            // itself is bounded independently by MAX_COLUMNS.
            let bytes = fixed + slab.iter().map(|s| s.heap_bytes()).sum::<usize>();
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

    pub(super) fn fill(&self, chunk: &mut Chunk, mut missing: [bool; SLABS]) -> [bool; SLABS] {
        if !self.pending() {
            return missing;
        }
        let first_slab = self.first / SLAB_SECTIONS;
        let overlap = first_slab..first_slab + SLABS - 1;
        let sections = {
            let mut entries = self.entries.lock().expect("Maxless handoff");
            let Some(sections) = entries.columns.remove(&(chunk.x, chunk.z)) else {
                return missing;
            };
            if missing[overlap.clone()].contains(&true) {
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
            if !missing[pos / SLAB_SECTIONS] {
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
        missing[overlap].fill(false);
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
