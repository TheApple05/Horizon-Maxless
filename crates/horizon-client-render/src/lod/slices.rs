//! A Maxless shift exposes a strip of caves or sky. Keep unrelated quads
//! in independent, slab-local uploads. Classify only finished faces, after
//! material selection, neighbor visibility, lighting and near cutouts.
//! The mesher can cut opaque walls on world-aligned planes. Any face
//! that still straddles a plane stays in the ordinary tile upload,
//! alongside all translucent quads in their original sort domain.
use crate::mesher::{SectionMesh, TerrainVertex};

const HEIGHT: i32 = 128;
const BOTTOM: i32 = -192;
const TOP: i32 = 448;
// The key also carries the render origin. An offset halfway through
// a storage slab keeps every origin distinct from the primary (zero)
// and the adjacent preview bands, even at a shared 16-block shift.
const OFFSET: i32 = 8;
const MAX_PARTS: usize = 6;

/// Keep the original horizontal cut planes fixed in the world. Multi-player
/// window placement can move in units of 16, not just the solo 128. At most
/// two partial end bands and four full bands fit. No global height is needed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Grid(i32);

impl Grid {
    pub(crate) fn shifted(self, delta: i32) -> Self {
        debug_assert_eq!(delta % 16, 0);
        Self((self.0 + delta.rem_euclid(HEIGHT)).rem_euclid(HEIGHT))
    }

    pub(crate) fn is_anchor(dy: i32) -> bool {
        ((BOTTOM - HEIGHT + 16 + OFFSET)..TOP).contains(&dy) && dy.rem_euclid(16) == OFFSET
    }

    pub(super) fn interior(base: i32) -> Option<std::ops::Range<i32>> {
        let lo = base - OFFSET;
        let hi = lo + HEIGHT;
        (lo >= BOTTOM && hi <= TOP).then_some(lo..hi)
    }

    pub(super) fn bit(self, y: i16) -> u8 {
        let index = (i32::from(y) - BOTTOM + self.0).div_euclid(HEIGHT);
        if (0..MAX_PARTS as i32).contains(&index) {
            1 << index
        } else {
            0
        }
    }

    /// All layers a segment can affect. A horizontal top exactly
    /// on a plane belongs to the layer above it (see slot).
    pub(super) fn mask(self, low: i16, high: i16) -> u8 {
        let bit = |y| self.bit(y);
        let first = bit(low);
        let last = bit(high);
        if first == 0 || last < first {
            return u8::MAX;
        }
        last * 2 - first
    }

    pub(super) fn end(self, y: f32) -> f32 {
        let row = y.floor() as i32;
        (row + HEIGHT - (row - BOTTOM + self.0).rem_euclid(HEIGHT)) as f32
    }

    fn base(self, n: usize) -> i32 {
        BOTTOM - self.0 + n as i32 * HEIGHT + OFFSET
    }

    pub(crate) fn levels(self) -> impl Iterator<Item = i32> {
        (0..5 + usize::from(self.0 != 0)).map(move |n| self.base(n))
    }
}

// Tiny fragments cost more in draw setup than in vertex storage.
const MIN_VERTICES: usize = 16 * 4;

fn slot(grid: Grid, face: &[TerrainVertex]) -> Option<usize> {
    let min = face.iter().map(|v| v.pos[1]).fold(f32::INFINITY, f32::min);
    if !(BOTTOM as f32..TOP as f32).contains(&min) {
        return None;
    }
    let index = (min.floor() as i32 - BOTTOM + grid.0).div_euclid(HEIGHT) as usize;
    let base = grid.base(index) as f32;
    face.iter()
        .all(|v| {
            let y = v.pos[1] - base;
            (-(OFFSET as f32)..=(HEIGHT - OFFSET) as f32).contains(&y)
                && v.pos[1] <= TOP as f32
                && y + base == v.pos[1]
        })
        .then_some(index)
}

impl SectionMesh {
    /// A split tile, a stand-in and a restored mesh can be visible
    /// independently. Each has to wake the sprites it actually contains.
    pub(crate) fn rebuild_far_layers(&mut self) {
        self.sprite_layers.clear();
        for i in (0..self.solid.len()).step_by(4) {
            self.note_sprite_layer(self.solid[i].layer);
        }
        for i in (0..self.translucent.len()).step_by(4) {
            self.note_sprite_layer(self.translucent[i].layer);
        }
        self.finish_sprite_layers();
    }

    /// The base upload anchors the existing replacement, fade and water
    /// lifecycle. Leave at least one solid group there when it has no
    /// crossing faces or water. This never manufactures a placeholder.
    pub(crate) fn group_maxless_faces(&mut self, grid: Grid) {
        if self.solid.len() < MIN_VERTICES
            || !self.solid.len().is_multiple_of(4)
            || !self.solid_sources.is_empty()
            || !self.solid_looks.is_empty()
            || !self.translucent_sources.is_empty()
            || !self.translucent_looks.is_empty()
            || !self.meshlets.is_empty()
            || self.far_match.is_some()
            || !self.far_slices.is_empty()
        {
            return;
        }
        let mut sizes = [0usize; MAX_PARTS];
        let mut main = 0;
        let groups: Vec<u8> = self
            .solid
            .chunks_exact(4)
            .map(|quad| {
                if let Some(n) = slot(grid, quad) {
                    sizes[n] += 4;
                    n as u8
                } else {
                    main += 4;
                    u8::MAX
                }
            })
            .collect();
        for count in &mut sizes {
            if *count < MIN_VERTICES {
                main += *count;
                *count = 0;
            }
        }
        if main == 0
            && self.translucent.is_empty()
            && let Some((_, n)) = sizes
                .iter()
                .enumerate()
                .filter(|(_, len)| **len > 0)
                .map(|(n, len)| (*len, n))
                .min()
        {
            main = sizes[n];
            sizes[n] = 0;
        }
        if sizes.iter().all(|&n| n == 0) {
            return;
        }
        let mut parts = sizes.map(Vec::with_capacity);
        let mut rest = Vec::with_capacity(main);
        for (face, &id) in self.solid.chunks_exact(4).zip(&groups) {
            let n = usize::from(id);
            if sizes.get(n).is_none_or(|&len| len == 0) {
                rest.extend_from_slice(face);
            } else {
                let base = grid.base(n) as f32;
                parts[n].extend(face.iter().copied().map(|mut vertex| {
                    vertex.pos[1] -= base;
                    vertex
                }));
            }
        }
        self.solid = rest;
        self.rebuild_far_layers();
        self.far_slices = grid
            .levels()
            .zip(parts)
            .filter_map(|(base, solid)| {
                if solid.is_empty() {
                    return None;
                }
                let mut mesh = SectionMesh {
                    solid,
                    ..Default::default()
                };
                mesh.rebuild_far_layers();
                mesh.sort_solid_for_lod();
                super::packed::lay_out(&mut mesh);
                Some((base, mesh))
            })
            .collect();
    }

    /// A capture or a near cutout requiring a stand-in still uses the
    /// original one-mesh contract. The stand-in keeps its old parts until
    /// the replacement becomes visible.
    pub(crate) fn joined_maxless_faces(&self) -> Self {
        let mut whole = SectionMesh {
            solid: self.solid.clone(),
            translucent: self.translucent.clone(),
            keep: self.keep,
            ..Default::default()
        };
        whole.solid.reserve(
            self.far_slices
                .iter()
                .map(|(_, mesh)| mesh.solid.len())
                .sum(),
        );
        for (base, mesh) in &self.far_slices {
            let materialized = mesh.far_fallback();
            let mesh = materialized.as_ref().unwrap_or(mesh);
            whole.solid.extend(mesh.solid.iter().copied().map(|mut v| {
                v.pos[1] += *base as f32;
                v
            }));
        }
        whole.rebuild_far_layers();
        whole.sort_solid_for_lod();
        super::packed::lay_out(&mut whole);
        whole
    }
}
