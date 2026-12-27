//! Membership and revisions of block entities attached to section meshes.
use super::*;
impl Renderer {
    /// Register section metadata for both a new upload and an existing mesh
    /// moved to a different section key.
    pub(super) fn set_mesh_facts(&mut self, key: SectionKey, mesh: &MeshFacts) {
        self.occlusion.set(key, mesh.visibility);
        let changed = if mesh.block_entities.is_empty() {
            self.block_entities.remove(&key).is_some()
        } else {
            let old = self
                .block_entities
                .insert(key, mesh.block_entities.to_vec());
            old.as_deref() != Some(mesh.block_entities)
        };
        if changed {
            self.block_entity_revision = next_block_entity_revision();
            self.block_entity_membership_revisions
                .insert(key, self.block_entity_revision);
        }
        if !mesh.block_entities.is_empty()
            || self.block_entity_membership_revisions.contains_key(&key)
        {
            // Packed light can change with an unchanged BE list. Keep a
            // tombstone for formerly occupied sections until unload so a
            // deleted last entity invalidates only its own cached section.
            self.block_entity_section_revisions
                .insert(key, next_block_entity_revision());
        }
        let lights_changed = if mesh.lights.is_empty() {
            self.light_blocks.remove(&key).is_some()
        } else {
            let old = self.light_blocks.insert(key, mesh.lights.into());
            old.as_deref() != Some(mesh.lights)
        };
        if lights_changed {
            self.light_revision += 1;
        }
        if !self.lod_retiring.is_empty() {
            self.lod_retiring.remove(&key);
        }
    }

    /// A new upload releases the old mesh but keeps its fade.
    pub(super) fn before_mesh(&mut self, key: SectionKey, mesh: &MeshFacts) -> Option<Instant> {
        self.set_mesh_facts(key, mesh);
        let was_resident = self.sections.contains(key);
        self.shrink_gate.mesh_arrived(Instant::now(), was_resident);
        let fading = match self.sections.find(key) {
            Some(old) => old.fading,
            // The new grid starts empty on a vertical shift, but the
            // previous grid is still on screen. Cover it with the real
            // near mesh, never a fresh section of fog. Hidden reserves
            // are not visible terrain and do not count as a handoff.
            None if !self.lods.base_is_empty() || self.lod_handoff().is_some() => {
                let now = std::time::Instant::now();
                self.newest_lod_fade = Some(now);
                Some(now)
            }
            None => None,
        };
        if fading.is_none() && !self.section_uploaded.contains_key(&key) {
            let now = std::time::Instant::now();
            self.section_uploaded.insert(key, now);
            self.newest_upload = Some(now);
        }
        self.release_section(key);
        fading
    }

    /// A moving payload must disappear immediately, before the asynchronous remesh arrives.
    pub fn invalidate_block_entity_position(&mut self, pos: [i32; 3]) {
        let Some(sy) = self.layout.section_index(pos[1]) else {
            return;
        };
        let key = (pos[0] >> 4, sy as i32, pos[2] >> 4);
        if let Some(entries) = self.block_entities.get_mut(&key) {
            entries.retain(|(at, _)| *at != pos);
        }
        let revision = next_block_entity_revision();
        self.block_entity_revision = revision;
        self.block_entity_membership_revisions.insert(key, revision);
        self.block_entity_section_revisions.insert(key, revision);
    }
}
