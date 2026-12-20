//! Motion at the temporary ends of a vertical simulation window.
//!
//! The last resident slab keeps ownership until the next window contains
//! more terrain. Clip the requested move before resolving collisions so
//! real blocks can still stop it and the window itself never causes a
//! landing, bounce or impact. Position and outward velocity survive in the
//! ordinary entity record. Reloading in the same window keeps the pause,
//! while projection into a larger overlap automatically releases it.

use super::{Aabb, ItemEntity, Vec3, World};

#[derive(Clone, Copy)]
pub struct VerticalWindow {
    bottom: f64,
    top: f64,
}

impl VerticalWindow {
    #[inline]
    pub fn of(world: &World) -> Option<Self> {
        world.vertical_window.then(|| Self {
            bottom: f64::from(world.shape.min_y),
            top: f64::from(world.shape.max_y()),
        })
    }

    /// Bodies already outside the window (e.g. an older save) must not
    /// fall any farther. An inward push at a face releases a waiting body.
    #[inline]
    pub fn paused(self, body: Aabb, speed_y: f64) -> bool {
        let feet = body.min_position().y;
        feet < self.bottom
            || feet >= self.top
            || (speed_y < 0.0 && feet == self.bottom)
            || (speed_y > 0.0
                && (body.max_position().y >= self.top || feet == self.top.next_down()))
    }

    /// Keep the whole body in the current slab set. For a zero-height body
    /// the feet still have to belong to the top section. Never reverse an
    /// existing move if the box already straddles a face.
    #[inline]
    pub fn clip(self, body: Aabb, mut movement: Vec3) -> Vec3 {
        let feet = body.min_position().y;
        // A displacement spanning most of a window can have less
        // precision than either endpoint. Check the actual sum before
        // committing it so its floor still belongs to this writer.
        if movement.y < 0.0 {
            movement.y = movement.y.max((self.bottom - feet).min(0.0));
            if movement.y < 0.0 && feet + movement.y < self.bottom {
                movement.y = movement.y.next_up();
            }
        } else if movement.y > 0.0 {
            let high = body.max_position().y;
            let room = (self.top - high).min(self.top.next_down() - feet);
            movement.y = movement.y.min(room.max(0.0));
            if movement.y > 0.0 && (feet + movement.y >= self.top || high + movement.y > self.top) {
                movement.y = movement.y.next_down();
            }
        }
        movement
    }

    /// A walking mob can also step up during horizontal collision resolution.
    /// Rounding the available space to a float must not raise the ceiling.
    pub(crate) fn step_height(self, body: Aabb, step: f32) -> f32 {
        let room = (self.top - body.max_position().y).max(0.0);
        let height = step.min(room as f32);
        if f64::from(height) > room {
            height.next_down()
        } else {
            height
        }
    }
}

impl ItemEntity {
    /// The serial turn, parallel prediction and item hooks share eligibility.
    /// Empty stacks still take their usual removal path.
    #[inline]
    pub fn waits_at_window_edge(&self, world: &World) -> bool {
        VerticalWindow::of(world).is_some_and(|window| {
            !self.stack.is_empty() && window.paused(self.bounds(), self.velocity.y)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_world::registry::BlockStateId;

    fn body(y: f64, height: f64) -> Aabb {
        Aabb::new(Vec3::new(0.0, y, 0.0), Vec3::new(0.5, y + height, 0.5))
    }

    #[test]
    fn a_tall_dimension_has_no_moving_edges_until_enabled() {
        let mut world = World::new(BlockStateId(0), 0);
        world.shape = crate::maxless::SHAPE;
        assert!(VerticalWindow::of(&world).is_none());
        world.vertical_window = true;
        let view = VerticalWindow::of(&world.stand_in()).unwrap();
        // Physical bedrock, if present, is in the loaded volume and still
        // stops actual collision resolution before either of these faces.
        for (at, dy, edge) in [(-191.0, -3.0, -192.0), (447.0, 3.0, 447.75)] {
            let start = body(at, 0.25);
            let moved = view.clip(start, Vec3::new(0.1, dy, -0.2));
            let stopped = start.move_by(moved);
            assert_eq!(stopped.min_position().y, edge);
            assert_eq!((moved.x, moved.z), (0.1, -0.2));
            assert!(view.paused(stopped, dy));
            assert!(!view.paused(stopped, -dy));
            let translated = stopped.move_by(Vec3::new(0.0, -dy.signum() * 128.0, 0.0));
            assert!(!view.paused(translated, dy));
        }
    }

    #[test]
    fn a_box_crossing_the_top_never_reverses_or_steps_through_it() {
        let view = VerticalWindow {
            bottom: -192.0,
            top: 448.0,
        };
        let up = Vec3::new(0.0, 2.0, 0.0);
        let crossing = body(447.9, 0.25);
        assert_eq!(view.clip(crossing, up).y, 0.0);
        assert_eq!(view.clip(crossing, up.scale(-1.0)).y, -2.0);
        assert_eq!(view.step_height(crossing, 0.6), 0.0);
        let marker = body(447.0, 0.0);
        let clipped = marker.move_by(view.clip(marker, up));
        assert!(clipped.min_position().y < 448.0);
        assert!(view.paused(clipped, up.y));
    }

    #[test]
    fn a_long_move_cannot_round_into_the_next_writers_slab() {
        let view = VerticalWindow {
            bottom: -192.0,
            top: 448.0,
        };
        let low = body(view.bottom, 0.0);
        let high = body(f64::from_bits(340_f64.to_bits() + 3), 0.25);
        for (start, dy) in [(low, 800.0), (high, -800.0)] {
            let clipped = view.clip(start, Vec3::new(0.0, dy, 0.0));
            let foot = start.move_by(clipped).min_position().y;
            assert!(crate::maxless::covers(foot));
        }
    }
}
