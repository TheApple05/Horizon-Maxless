//! A projectile tests a point ray but saves the position of its body. Sweep
//! the entire resident part of the ray, even when a miss must stop earlier
//! to keep that body in the current vertical window.
use super::{Aabb, Projectile, Vec3};
use crate::entities::VerticalWindow;

/// The two displacements coincide except at an active window edge.
#[derive(Clone, Copy)]
pub struct FlightPath {
    /// Limit for block, border and entity intersection tests.
    pub ray: Vec3,
    /// Movement on a miss, keeping the projectile in its owning slab.
    pub movement: Vec3,
}

// Starting the next sweep exactly on a voxel face can miss a t = 0
// intersection or start inside the block after VoxelShape.clip's nudge.
// Expand only the leading face so a deflection back inward moves immediately.
fn guarded(body: Aabb, speed_y: f64) -> Aabb {
    if speed_y == 0.0 {
        return body;
    }
    let inset = (1.0_f64 / 64.0).copysign(speed_y);
    body.expand_towards(Vec3::new(0.0, inset, 0.0))
}

impl FlightPath {
    pub fn paused(window: VerticalWindow, body: Aabb, speed_y: f64) -> bool {
        window.paused(guarded(body, speed_y), speed_y)
    }

    pub fn new(
        window: Option<VerticalWindow>,
        from: Vec3,
        wanted: Vec3,
        body: impl FnOnce() -> Aabb,
    ) -> Self {
        let full = Self {
            ray: wanted,
            movement: wanted,
        };
        let Some(window) = window else { return full };
        let dy = window.clip(guarded(body(), wanted.y), wanted).y;
        if dy == wanted.y {
            return full;
        }
        // Shorten the entire vector. Clamping only Y would turn a diagonal
        // shot towards the side and let it hit a block off its real path.
        let along = |y| {
            let fraction = y / wanted.y;
            Vec3::new(wanted.x * fraction, y, wanted.z * fraction)
        };
        let point = Aabb::new(from, from);
        Self {
            ray: along(window.clip(point, wanted).y),
            movement: along(dy),
        }
    }
}

impl Projectile {
    pub fn waits_at_window_edge(&self, window: Option<VerticalWindow>) -> bool {
        window.is_some_and(|w| FlightPath::paused(w, self.bounds(), self.velocity.y))
    }

    pub fn flight_path(&self, window: Option<VerticalWindow>) -> FlightPath {
        FlightPath::new(window, self.position, self.velocity, || self.bounds())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        mobs::Who,
        projectiles::{Hit, ProjectileKind, ProjectileWorld},
        world::World,
    };
    use horizon_core::{geometry::VoxelShape, position::BlockPos};
    use horizon_world::registry::BlockStateId;

    struct View {
        window: VerticalWindow,
        floor: Option<i32>,
    }
    impl ProjectileWorld for View {
        fn vertical_window(&self) -> Option<VerticalWindow> {
            Some(self.window)
        }
        fn clip(&self, from: Vec3, to: Vec3) -> Option<(Vec3, [i32; 3], [i32; 3])> {
            let y = self.floor?;
            let hit = VoxelShape::block().clip(from, to, BlockPos::new(0, y, 0))?;
            Some((hit.location, [0, y, 0], hit.direction.normal()))
        }
        fn in_water(&self, _: Aabb) -> bool {
            false
        }
        fn targets(&self) -> &[(Who, Aabb)] {
            &[]
        }
        fn below_world_y(&self) -> f64 {
            -256.0
        }
    }

    #[test]
    fn maxless_thrown_projectiles_wait_without_triggering_a_false_hit() {
        let mut world = World::new(BlockStateId(0), 0);
        world.shape = crate::maxless::SHAPE;
        world.vertical_window = true;
        let window = VerticalWindow::of(&world).unwrap();
        let before = View {
            window,
            floor: None,
        };
        let after = View {
            window,
            floor: Some(-65),
        };
        for kind in [
            ProjectileKind::Snowball,
            ProjectileKind::Egg,
            ProjectileKind::EnderPearl,
            ProjectileKind::ExperienceBottle,
            ProjectileKind::SmallFireball,
            ProjectileKind::WindCharge,
        ] {
            let mut shot = Projectile::new(kind, Vec3::new(0.5, -191.0, 0.5), None);
            shot.velocity = Vec3::new(0.0, -2.0, 0.0);
            let mut client = shot.clone();
            assert_eq!(shot.tick(&before), (true, Hit::None));
            assert!(shot.position.y > -192.0 && shot.velocity.y < 0.0);
            let held = (shot.position, shot.velocity, shot.age);
            assert_eq!(shot.tick(&before), (true, Hit::None));
            assert_eq!((shot.position, shot.velocity, shot.age), held);
            for _ in 0..2 {
                assert_eq!(client.tick_remote(&before), (true, Hit::None));
                assert_eq!((client.position, client.velocity, client.age), held);
            }
            shot.position.y += 128.0;
            client.position.y += 128.0;
            let result = shot.tick(&after);
            assert!(matches!(
                result,
                (
                    false,
                    Hit::Block {
                        pos: [0, -65, 0],
                        ..
                    }
                )
            ));
            assert_eq!(client.tick_remote(&after), result);
        }
    }
}
