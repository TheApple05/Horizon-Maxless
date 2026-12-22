//! Skip face emission and merging for a previous opaque layer. Decide
//! *after* gap filling and liquid preparation. A change well above this
//! band may still affect its air gaps or the light on a side.
use super::{CELLS, EdgeColumn, Segment, TileKey, WorkerContext};
use crate::{
    lod::{
        reuse::{Inputs, Previous},
        slices::Grid,
    },
    mesher::SectionMesh,
};
use std::{ops::Range, sync::Arc};

struct Part {
    base: i32,
    inputs: Arc<Inputs>,
    found: Option<SectionMesh>,
}

pub(super) struct Parts {
    grid: Grid,
    hits: u8,
    parts: Vec<Part>,
}

// A layer needs air on both sides. Greedy merging cannot cross that air,
// and no face outside the layer can land in its upload. Encode the full
// neighbor intervals, including unknown portions. The last span controls
// lighting even when it is outside this layer (see add_side).
fn describe<L>(
    band: Range<i32>,
    columns: &[Vec<Segment<'_, L>>],
    edges: &[Vec<EdgeColumn<'_>>; 4],
    bytes: &mut Vec<u8>,
) -> Option<()> {
    bytes.clear();
    let mut occupied = false;
    for (i, column) in columns.iter().enumerate() {
        if i == CELLS * CELLS && !occupied {
            return None;
        }
        let top = column.last().map(|segment| segment.span);
        let (position, sky) = match top {
            None => (0, 0),
            Some(s) if i32::from(s.max) < band.start => (1, s.light as u8),
            Some(s) if i32::from(s.max) > band.end => (2, s.light as u8),
            Some(s) => (3, s.light as u8),
        };
        bytes.extend([position, sky]);
        for segment in column {
            let span = segment.span;
            let (lo, hi) = (i32::from(span.min), i32::from(span.max));
            if hi < band.start || lo > band.end {
                continue;
            }
            // The shared upload must contain every face of the layer.
            // Material and texture choices are fixed by the same context,
            // state, biome, light, direction and horizontal location.
            if lo <= band.start || hi >= band.end || segment.material.fluid != 0 {
                return None;
            }
            if i < CELLS * CELLS {
                occupied = true;
            }
            // The minimum is strictly positive. Zero ends this column.
            bytes.extend([
                (lo - band.start) as u8,
                (hi - band.start) as u8,
                u8::from(segment.bottom) | (u8::from(segment.top) << 1),
            ]);
            bytes.extend(span.state.0.to_le_bytes());
            bytes.extend(span.biome.to_le_bytes());
            bytes.extend(span.light.to_le_bytes());
        }
        bytes.push(0);
    }
    if !occupied {
        return None;
    }
    for side in edges {
        bytes.extend((side.len() as u32).to_le_bytes());
        for edge in side {
            bytes.extend(edge.start.to_le_bytes());
            bytes.extend(edge.end.to_le_bytes());
            bytes.push(u8::from(edge.unknown));
        }
    }
    Some(())
}

impl Parts {
    pub(super) fn prepare<L>(
        key: TileKey,
        previous: &Previous,
        context: &WorkerContext,
        columns: &[Vec<Segment<'_, L>>],
        edges: &[Vec<EdgeColumn<'_>>; 4],
    ) -> Self {
        let grid = previous.grid.get().copied().unwrap_or_default();
        let mut result = Self {
            grid,
            hits: 0,
            parts: Vec::new(),
        };
        let mut bytes = Vec::new();
        let mut present = 0;
        for segment in columns[..CELLS * CELLS].iter().flatten() {
            present |= grid.bit(segment.span.min);
        }
        for base in grid.levels() {
            let bit = grid.bit(base as i16);
            if present & bit == 0 {
                continue;
            }
            let Some(band) = Grid::interior(base) else {
                continue;
            };
            if describe(band, columns, edges, &mut bytes).is_none() {
                continue;
            }
            let inputs = Arc::new(Inputs::encoded(context, 0, &bytes));
            let found = previous.recover_part(key, base, &inputs);
            if found.is_some() {
                result.hits |= bit;
            }
            result.parts.push(Part {
                base,
                inputs,
                found,
            });
        }
        result
    }

    pub(super) fn any(&self) -> bool {
        self.hits != 0
    }

    pub(super) fn includes(&self, y: i16) -> bool {
        self.hits & self.grid.bit(y) != 0
    }

    pub(super) fn finish(mut self, mesh: &mut SectionMesh) {
        if self.parts.is_empty() {
            return;
        }
        // The primary must own real geometry. For a window now consisting
        // entirely of recovered parts, return the smallest one to it.
        if mesh.solid.is_empty() && mesh.translucent.is_empty() {
            let smallest = self
                .parts
                .iter()
                .enumerate()
                .filter_map(|(i, part)| {
                    Some((
                        part.found.as_ref()?.far_match.as_ref()?.prior.solid_quads,
                        i,
                    ))
                })
                .min();
            let Some((_, i)) = smallest else { return };
            let part = self.parts.swap_remove(i);
            let old = part.found.unwrap().far_fallback().unwrap();
            mesh.solid = old.solid;
            for v in &mut mesh.solid {
                v.pos[1] += part.base as f32;
            }
            mesh.rebuild_far_layers();
        } else {
            mesh.group_maxless_faces(self.grid);
        }
        let mut pieces = std::mem::take(&mut mesh.far_slices).into_vec();
        for part in self.parts {
            if let Some(mut hit) = part.found {
                hit.far_inputs = Some(part.inputs);
                pieces.push((part.base, hit));
            } else if let Some((_, slot)) = pieces.iter_mut().find(|(y, _)| *y == part.base) {
                // Any transparent paint in this interval stays on the
                // primary. Never let its opaque sibling replace both.
                let range = Grid::interior(part.base).unwrap();
                if !mesh
                    .translucent
                    .iter()
                    .any(|v| v.pos[1] >= range.start as f32 && v.pos[1] <= range.end as f32)
                {
                    slot.far_inputs = Some(part.inputs);
                }
            }
        }
        pieces.sort_unstable_by_key(|(base, _)| *base);
        mesh.far_slices = pieces.into_boxed_slice();
    }
}
