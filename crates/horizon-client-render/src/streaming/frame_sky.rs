//! Resident and proto-edge inputs to a rolling world's skylight solver.
use super::Streaming;
use crate::{chunk::sky_frame::SkyFrame, world::World};
use std::sync::Arc;

impl Streaming {
    /// Also include the proto views used to light the last ring of full chunks.
    pub fn frame_sky<'a>(&'a self, world: &'a World, key: (i32, i32)) -> Option<&'a Arc<SkyFrame>> {
        world
            .chunks
            .get(&key)
            .or_else(|| self.light_views.get(&key))?
            .sky_frame
            .as_ref()
    }

    pub fn frame_sky_columns<'a>(
        &'a self,
        world: &'a World,
    ) -> impl Iterator<Item = (i32, i32)> + 'a {
        world.chunks.keys().chain(self.light_views.keys()).copied()
    }

    /// A load that began before an upper frame retired may still publish its
    /// previous boundary later (a proto can feed both a view and a full chunk).
    pub fn pending_frame_sky(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.generating
            .iter()
            .chain(self.finishing.iter())
            .chain(self.protos.keys())
            .copied()
    }

    pub fn has_pending_frame_sky(&self, key: (i32, i32)) -> bool {
        self.generating.contains(&key)
            || self.finishing.contains(&key)
            || self.protos.contains_key(&key)
    }

    /// Install a new absolute sky boundary only on the exact column it was
    /// requested for. Light workers snapshot a 3x3 region, so discard every
    /// outstanding solve that could publish light from the old boundary.
    pub fn replace_frame_sky(
        &mut self,
        world: &mut World,
        key: (i32, i32),
        expected: &Arc<SkyFrame>,
        next: Arc<SkyFrame>,
    ) {
        if **expected == *next
            || !self
                .frame_sky(world, key)
                .is_some_and(|frame| Arc::ptr_eq(frame, expected))
        {
            return;
        }
        if world.chunks.contains_key(&key) {
            world
                .chunks
                .mutate_chunk(key, |chunk| Arc::make_mut(chunk).sky_frame = Some(next));
            let top = world.layout().sections() - 1;
            if let Some(log) = &mut world.light_log {
                log.entry(key).or_default().insert(top);
            }
            Self::light_updated(world, key.0, key.1, &[top]);
        } else if let Some(view) = self.light_views.get_mut(&key) {
            Arc::make_mut(view).sky_frame = Some(next);
        }
        for dz in -1..=1 {
            for dx in -1..=1 {
                let col = (key.0 + dx, key.1 + dz);
                if world.chunks.contains_key(&col) {
                    self.lighting.remove(&col);
                    self.light_snapshots.remove(&col);
                    world.dirty_light.insert(col);
                }
            }
        }
        self.prune_light_log();
    }
}
