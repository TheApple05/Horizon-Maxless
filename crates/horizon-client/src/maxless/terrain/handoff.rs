//! A transfer between overlapping windows. The server captures the old resident
//! sections after the durable save barrier. The destination store determines
//! which slabs have authoritative rows before either generation entry point.
use super::{
    Chunk, FIRST_ISLAND, HEIGHT, ISLAND_REACH, MAINLAND_REACH, MAX, MIN, Section, Terrain, low16,
    sky_phase,
};
use crate::chunk::Light;
use crate::maxless::{SHAPE, SLAB_HEIGHT, SLABS, Settings, Window, placement::writer_gap};
use num_bigint::BigInt;
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// A full 29-by-29 square of dense cave columns can retain about 61 MiB.
// This is a limit on existing snapshot references, not a new allocation
// per transition or player. A worker consumes each column at most once.
const MAX_BYTES: usize = 64 * 1024 * 1024;
type Sections = Box<[Arc<Section>]>;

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
    len: usize,
    admitted: usize,
    remaining: AtomicUsize,
    entries: Mutex<Entries>,
}

struct Entries {
    columns: HashMap<(i32, i32), Sections>,
    reused: usize,
}

impl Handoff {
    /// Match the client's 32-chunk transfer plus its mesh halo. Sparse sky
    /// can reuse the whole view. Dense columns still stop at the same 64 MiB
    /// byte limit, nearest first, shared between all players.
    pub const RADIUS: i32 = 33;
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
            || i32::from(low16(&old.origin)) % SLAB_HEIGHT != 0
        {
            return None;
        }
        let delta = if next.origin < old.origin {
            -writer_gap(&next.origin, &old.origin)
        } else {
            writer_gap(&old.origin, &next.origin)
        };
        if delta == 0 || delta % SLAB_HEIGHT != 0 || delta.unsigned_abs() >= HEIGHT as u32 {
            return None;
        }
        // A long, empty sky band costs only the sixteen continental climate
        // samples. The phase already tells us the next possible belt. Avoid
        // constructing its (possibly enormous) absolute lattice index.
        if next.origin > BigInt::from(MAINLAND_REACH - MIN)
            && next
                .settings
                .floor
                .as_ref()
                .is_none_or(|y| y < &(&next.origin + MIN))
            && next
                .settings
                .ceiling
                .as_ref()
                .is_none_or(|y| y > &(&next.origin + MAX))
        {
            let spacing = next.settings.spacing as i32;
            let reach = ISLAND_REACH + (spacing / 16).min(24);
            let phase = sky_phase(&next.origin, spacing);
            let distance = (FIRST_ISLAND + reach - MIN - phase).rem_euclid(spacing);
            if distance > HEIGHT as i32 - 1 + 2 * reach {
                return None;
            }
        }
        let shift = delta / SLAB_HEIGHT;
        let source = shift.max(0) as usize;
        let first = (-shift).max(0) as usize;
        let len = SLABS - source - first;
        let mut retained = 0;
        let columns = columns.into_iter().take(Self::MAX_COLUMNS);
        let mut entries = HashMap::with_capacity(columns.size_hint().0);
        let fixed = len * (size_of::<Section>() + 3 * size_of::<usize>());
        for c in columns {
            if fixed > MAX_BYTES - retained {
                break;
            }
            if c.layout() != SHAPE.column() {
                continue;
            }
            let slab = &c.sections[source..source + len];
            // Conservatively charge shared allocations once per slot. The map
            // itself is bounded independently by MAX_COLUMNS.
            let bytes = fixed + slab.iter().map(|s| s.heap_bytes()).sum::<usize>();
            if bytes > MAX_BYTES - retained {
                continue;
            }
            retained += bytes;
            entries.insert((c.x, c.z), slab.into());
        }
        (!entries.is_empty()).then(|| Self {
            id: next.world_id,
            destination: next.origin.clone(),
            settings: next.settings.clone(),
            overlap: Overlap {
                first,
                len,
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
        let overlap = self.first..self.first + self.len;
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
            if !missing[pos] {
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
