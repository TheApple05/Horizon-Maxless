//! A Maxless shift exposes a strip of caves or sky. Keep unrelated quads
//! in independent, slab-local uploads. Classify only finished faces, after
//! material selection, neighbor visibility, lighting and near cutouts.
//! A face straddling a cut is never split. All translucent quads stay in
//! one sort domain. Both kinds remain in the ordinary tile upload.
use crate::mesher::{SectionMesh, TerrainVertex};

pub(crate) const LEVELS: [i32; 5] = [-192, -64, 64, 192, 320];
const HEIGHT: i32 = 128;
// Tiny fragments cost more in draw setup than in vertex storage.
const MIN_VERTICES: usize = 16 * 4;

fn slot(face: &[TerrainVertex]) -> Option<usize> {
    let min = face.iter().map(|v| v.pos[1]).fold(f32::INFINITY, f32::min);
    let index = ((min.floor() as i32).checked_sub(LEVELS[0])?).div_euclid(HEIGHT) as usize;
    let base = *LEVELS.get(index)? as f32;
    face.iter()
        .all(|v| {
            let y = v.pos[1] - base;
            (0.0..=HEIGHT as f32).contains(&y) && y + base == v.pos[1]
        })
        .then_some(index)
}

impl SectionMesh {
    /// A split tile, a stand-in and a restored mesh can be visible
    /// independently. Each has to wake the sprites it actually contains.
    pub(super) fn rebuild_far_layers(&mut self) {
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
    pub(crate) fn group_maxless_faces(&mut self) {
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
        let mut sizes = [0usize; LEVELS.len()];
        let mut main = 0;
        let groups: Vec<u8> = self
            .solid
            .chunks_exact(4)
            .map(|quad| {
                if let Some(n) = slot(quad) {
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
                let base = LEVELS[n] as f32;
                parts[n].extend(face.iter().copied().map(|mut vertex| {
                    vertex.pos[1] -= base;
                    vertex
                }));
            }
        }
        self.solid = rest;
        self.rebuild_far_layers();
        self.far_inputs = None;
        self.far_slices = LEVELS
            .into_iter()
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
