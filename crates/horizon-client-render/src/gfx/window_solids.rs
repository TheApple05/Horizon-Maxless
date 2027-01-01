//! During a flight, the cold part of the solid pass is reading thousands
//! of scattered meshes in camera order. Share those reads and the facing
//! tests. The render thread still owns all cull records and draw order.
use super::{Quads, SectionGpu, Sides, Vec3, facing_runs_from, lod};

#[derive(Default, Clone, Copy)]
pub(super) struct Source {
    pub page: u32,
    pub base: u32,
    pub slot: u32,
    pub tested: Option<[[f32; 3]; 2]>,
    pub translucent: bool,
}

impl Source {
    #[inline]
    pub fn section(mesh: &SectionGpu) -> (Self, &Sides) {
        (
            Self {
                page: mesh.page,
                base: mesh.solid_base(),
                ..Self::default()
            },
            &mesh.sides,
        )
    }

    /// Use the actual stand-in and apply the same fade and depth rules for
    /// a staged draw as for a direct draw. Water sorting remains live.
    #[inline]
    pub fn tile<'a>(tiles: &'a lod::Tiles, v: &lod::Visible, test: bool) -> (Self, &'a Sides) {
        if let Some(draw) = tiles.window_draw(v) {
            let tested = (test && v.fade == 0).then_some(draw.bounds);
            return (
                Self {
                    page: draw.page,
                    base: draw.base,
                    slot: draw.slot,
                    tested,
                    translucent: draw.translucent,
                },
                &draw.sides,
            );
        }
        let tile = tiles.visible_tile(v);
        let mesh = tile.drawn();
        let tested = if test { tile.cull_bounds(v.fade) } else { None };
        (
            Self {
                page: mesh.page,
                base: mesh.solid_base(),
                slot: tile.cull_slot,
                tested,
                translucent: mesh.sorted_indices.is_some(),
            },
            &mesh.sides,
        )
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub source: Source,
    // Fourteen contiguous buckets (seven directions, two parts)
    // can give at most seven disjoint nonempty runs.
    ranges: [(u32, u32); 7],
    len: u8,
}

#[derive(Clone, Copy)]
pub(super) enum Faces<'a> {
    Staged(&'a Plan),
    Live(&'a Sides),
}

impl<'a> Faces<'a> {
    #[inline]
    pub fn select(
        staged: Option<&'a Plan>,
        live: impl FnOnce() -> (Source, &'a Sides),
    ) -> (Source, Self) {
        if let Some(plan) = staged {
            (plan.source, Self::Staged(plan))
        } else {
            let (source, sides) = live();
            (source, Self::Live(sides))
        }
    }

    #[inline]
    pub fn emit(
        self,
        eye: Option<Vec3>,
        low: Option<f32>,
        origin: [f32; 3],
        part: Quads,
        draw: impl FnMut(u32, u32),
    ) {
        match self {
            Self::Staged(plan) => {
                debug_assert_eq!(part, Quads::All);
                plan.emit(draw);
            }
            Self::Live(sides) => facing_runs_from(sides, eye, low, origin, part, draw),
        }
    }
}

impl Plan {
    #[inline]
    pub fn new(
        (source, sides): (Source, &Sides),
        eye: Option<Vec3>,
        low: Option<f32>,
        origin: [f32; 3],
    ) -> Self {
        let mut plan = Self {
            source,
            ..Self::default()
        };
        facing_runs_from(sides, eye, low, origin, Quads::All, |first, count| {
            plan.ranges[usize::from(plan.len)] = (first, count);
            plan.len += 1;
        });
        plan
    }

    #[inline]
    fn emit(&self, mut draw: impl FnMut(u32, u32)) {
        for &(first, count) in &self.ranges[..usize::from(self.len)] {
            draw(first, count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::par;

    #[test]
    fn maxless_flight_draw_ranges_keep_the_serial_mesh_order_through_reversals() {
        let origin = [13., 247., -36.];
        let mut staged = Vec::new();
        par::with_test_pool(par::FOUR_THREADS, || {
            for (count, low) in [(4103, None), (8098, Some(-120.)), (4301, None)] {
                let input = |i: usize| {
                    let sides = Sides::from_parts(
                        std::array::from_fn(|n| (n + 1) as u32 * (i as u32 % 7)),
                        i % 2 == 1,
                        i % 3 == 0,
                        std::array::from_fn(|k| if (i & (1 << k)) != 0 { 9. } else { -9. }),
                    );
                    let eye = (i % 11 != 0).then_some(Vec3::from(origin));
                    (sides, eye)
                };
                par::stage_frame(&mut staged, count, |i| {
                    let (sides, eye) = input(i);
                    let source = Source {
                        slot: i as u32,
                        ..Source::default()
                    };
                    Plan::new((source, &sides), eye, low, origin)
                });
                if par::serial_frame() {
                    assert!(staged.is_empty());
                    continue;
                }
                assert_eq!(staged.len(), count);
                for (i, plan) in staged.iter().enumerate() {
                    let (sides, eye) = input(i);
                    let mut want = Vec::new();
                    facing_runs_from(&sides, eye, low, origin, Quads::All, |a, b| {
                        want.push((a, b))
                    });
                    let (source, faces) = Faces::select(Some(plan), || unreachable!());
                    assert_eq!(source.slot, i as u32);
                    let mut got = Vec::new();
                    faces.emit(eye, low, origin, Quads::All, |a, b| got.push((a, b)));
                    assert_eq!(got, want);
                }
            }
            par::stage_frame(&mut staged, 0, |_| unreachable!());
            assert!(staged.is_empty());
        });
    }
}
