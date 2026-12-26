//! Skip face emission and merging for a previous opaque layer. Decide
//! *after* gap filling and liquid preparation. A change well above this
//! band may still affect its air gaps or the light on a side.
use super::{CELLS, Direction, EdgeColumn, FaceKey, Rect, Segment, TileKey, WorkerContext};
use crate::{
    lod::{
        reuse::{Inputs, MAX_INPUT, Previous},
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
    // A mixed band reuses its opaque upload, but still walks the
    // segments that feed the root's ordered translucent pass.
    wet: u8,
    parts: Vec<Part>,
}

// Describe the intersection after gap filling and material preparation.
// Horizontal faces belong to the layer beginning on their plane. Walls
// are cut at exactly the same planes before merging. Spans outside the
// interval can still affect the sky on an exposed wall (see add_side).
fn describe<L>(
    band: Range<i32>,
    columns: &[Vec<Segment<'_, L>>],
    edges: &[Vec<EdgeColumn<'_>>; 4],
    bytes: &mut Vec<u8>,
) -> Option<bool> {
    bytes.clear();
    let mut occupied = false;
    let mut wet = false;
    for (i, column) in columns.iter().enumerate() {
        if i == CELLS * CELLS && !occupied {
            return None;
        }
        let top = column.last().map(|segment| segment.span);
        let (position, sky) = match top {
            None => (0, 0),
            Some(s) if i32::from(s.max) < band.start => (1, s.light as u8),
            // add_side clamps the sky transition to the wall. At the
            // upper plane the result below it is identical to a higher
            // transition. The next layer still checks the actual cap.
            Some(s) if i32::from(s.max) >= band.end => (2, s.light as u8),
            Some(s) => (3, s.light as u8),
        };
        bytes.extend([position, sky]);
        for segment in column {
            let span = segment.span;
            let (lo, hi) = (i32::from(span.min), i32::from(span.max));
            if hi < band.start || lo >= band.end {
                continue;
            }
            // Water only contributes to the translucent root. Keep
            // its exact span in the dependency record. Lava has a
            // fractional opaque cap, so retain the unsplit path for it.
            if segment.material.fluid == 1 {
                wet |= i < CELLS * CELLS;
            } else if segment.material.fluid != 0
                || segment
                    .material
                    .faces
                    .iter()
                    .flatten()
                    .any(|p| p.translucent)
            {
                return None;
            }
            if i < CELLS * CELLS {
                occupied = true;
            }
            // Zero ends the column. A crossing segment has no cap at
            // the cut. A real top on the lower edge remains drawable.
            // A run crossing the lower plane can add two internal caps
            // exactly on that plane. A layer beginning there cannot. Its
            // original height also decides whether internal caps exist.
            let interior = segment.interior_caps();
            bytes.extend([
                (lo.max(band.start) - band.start + 1) as u8,
                (hi.min(band.end) - band.start) as u8,
                u8::from(segment.bottom && lo >= band.start)
                    | (u8::from(segment.top && hi < band.end) << 1)
                    | (u8::from(segment.material.fluid == 1 && segment.top && hi == band.end) << 2)
                    | ((segment.material.leaf as u8) << 3)
                    | (u8::from(interior) << 5)
                    | (u8::from(interior && lo < band.start) << 6)
                    | (u8::from(segment.material.occlusion.casts()) << 7),
            ]);
            bytes.extend(span.state.0.to_le_bytes());
            bytes.extend(span.biome.to_le_bytes());
            bytes.extend(span.light.to_le_bytes());
            // An adjacent biome near a slab boundary can change the
            // blended colour even when the clipped span stays identical.
            if i < CELLS * CELLS && segment.material.fluid == 0 {
                for paint in segment.material.faces.iter().flatten() {
                    bytes.extend(paint.color.to_le_bytes());
                }
            }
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
    Some(wet)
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
            wet: 0,
            parts: Vec::new(),
        };
        let mut bytes = Vec::new();
        let mut present = 0;
        for segment in columns[..CELLS * CELLS].iter().flatten() {
            present |= grid.mask(segment.span.min, segment.span.max);
        }
        for base in grid.levels() {
            let bit = grid.bit(base as i16);
            if present & bit == 0 {
                continue;
            }
            let Some(band) = Grid::interior(base) else {
                continue;
            };
            let Some(wet) = describe(band, columns, edges, &mut bytes) else {
                continue;
            };
            if bytes.len() > MAX_INPUT {
                continue;
            }
            if wet {
                result.wet |= bit;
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

    pub(super) fn includes(&self, low: i16, high: i16) -> bool {
        let mask = self.grid.mask(low, high);
        mask & (!self.hits | self.wet) == 0
    }

    /// Split before the horizontal merge so the geometry on one
    /// side of a cut cannot change the tessellation on the other.
    /// An integer cut preserves the texture phase of a tiled face.
    pub(super) fn partition(&self, key: FaceKey, rects: &mut Vec<Rect>) -> Option<Grid> {
        if key.translucent {
            return None;
        }
        if matches!(key.direction, Direction::Up | Direction::Down) {
            let y = f32::from_bits(key.plane).floor() as i16;
            if self.hits & self.grid.bit(y) != 0 {
                rects.clear();
            }
            return None;
        }
        for i in 0..rects.len() {
            let face = rects[i];
            let mut v0 = face.v0;
            let mut first = true;
            while v0 < face.v1 {
                let v1 = face.v1.min(self.grid.end(v0));
                if self.hits & self.grid.bit(v0.floor() as i16) == 0 {
                    let rect = Rect { v0, v1, ..face };
                    if first {
                        rects[i] = rect;
                        first = false;
                    } else {
                        rects.push(rect);
                    }
                }
                v0 = v1;
            }
            if first {
                rects[i].v1 = face.v0;
            }
        }
        if self.any() {
            rects.retain(|r| r.v0 < r.v1);
        }
        Some(self.grid)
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
                // The mixed path always rebuilds transparent faces.
                // A dry hit can skip whole segments, so it still needs
                // to exclude any incidental translucent paint.
                let range = Grid::interior(part.base).unwrap();
                if self.wet & self.grid.bit(part.base as i16) != 0
                    || !mesh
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxless_unchanged_layers_cut_sides_exactly_and_leave_water_together() {
        let wall = Rect {
            u0: 2.,
            v0: -126.5,
            u1: 3.,
            v1: 246.75,
        };
        let mut key = FaceKey {
            uv: super::super::FaceUv::Normal,
            direction: Direction::East,
            plane: 0,
            overlay: 0,
            layer: 0,
            light: 0,
            color: 0,
            translucent: false,
        };
        let mut parts = Parts {
            grid: Grid::default(),
            hits: 0,
            wet: 0,
            parts: Vec::new(),
        };
        let mut rects = vec![wall];
        let grid = parts.partition(key, &mut rects);
        super::super::merge(&mut rects, grid);
        assert_eq!(rects.len(), 4);
        assert_eq!(rects[0].v0, wall.v0);
        assert_eq!(rects.last().unwrap().v1, wall.v1);
        for pair in rects.windows(2) {
            assert_eq!(pair[0].v1, pair[1].v0);
        }
        parts.hits = parts.grid.bit(0);
        rects = vec![wall];
        let grid = parts.partition(key, &mut rects);
        super::super::merge(&mut rects, grid);
        assert_eq!(rects.len(), 3);
        assert_eq!((rects[0].v1, rects[1].v0), (-64., 64.));
        key.translucent = true;
        rects = vec![wall];
        assert!(parts.partition(key, &mut rects).is_none());
        assert_eq!(rects, [wall]);
    }
}
