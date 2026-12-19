//! Direct daylight starts at stable planes in the world's coordinate system.
//! Between planes, it follows the same vertical occlusion rules as vanilla.
use super::*;
use crate::chunk::sky_frame::SkyFrame;
use std::ops::Range;
#[cfg(test)]
mod tests;

pub(super) type Runs = smallvec::SmallVec<[Range<i32>; 4]>;

fn runs(
    frame: Option<&SkyFrame>,
    x: i32,
    z: i32,
    min: i32,
    end: i32,
    tables: &LightTables,
    mut state: impl FnMut(i32) -> u16,
) -> Runs {
    let mut runs = Runs::new();
    let floor = frame.map_or(min, |f| min.max(f.min_direct));
    let mut scan = |low: i32, high: i32, above: Option<u32>| {
        let Some(above) = above else { return };
        let mut previous = tables.packed_of(above as usize);
        let mut y = high;
        while y > low {
            let block = state(y - 1);
            if tables.packed_edge_occluded(previous, block) {
                break;
            }
            previous = block;
            y -= 1;
        }
        if y < high {
            runs.push(y..high);
        }
    };
    let mut high = end;
    let mut above = frame.map_or(Some(0), |f| f.above(x, z));
    if let Some(frame) = frame {
        for &plane in frame.planes.iter().rev() {
            if !(floor..high).contains(&plane) {
                continue;
            }
            scan(plane + 1, high, above);
            high = plane + 1;
            above = Some(0);
        }
    }
    scan(floor, high, above);
    runs
}

pub(super) fn resident_runs(world: &Region<'_, '_>, tables: &LightTables, x: i32, z: i32) -> Runs {
    let (cx, cz) = (x >> 4, z >> 4);
    let frame = world.world.sky_frame(cx, cz);
    let min = world.layout.min_y();
    runs(frame, x, z, min, world.layout.max_y(), tables, |y| {
        let s = ((y - min) >> 4) as usize;
        world.world.section(cx, s, cz).map_or(0, |section| {
            tables.packed_of(section.get(index(x, y, z)) as usize)
        })
    })
}

pub(super) fn mark_changed(
    world: &Region<'_, '_>,
    x: i32,
    z: i32,
    runs: &Runs,
    seeds: &mut Vec<Pos>,
) {
    let (cx, cz) = (x >> 4, z >> 4);
    for s in 0..world.layout.sections() {
        let Some(section) = world.world.section(cx, s, cz) else {
            continue;
        };
        let base = world.layout.section_y(s);
        for y in base..base + 16 {
            let source = runs.iter().any(|run| run.contains(&y));
            if (section.light(index(x, y, z)) >> 4 == 15) != source {
                seeds.push((x, y, z));
            }
        }
    }
}

pub(super) fn fill(
    region: &[[Option<&Chunk>; 3]; 3],
    tables: &LightTables,
    states: &[u16],
    light: &mut [u8],
    queue: &mut Vec<u32>,
    present: &[bool],
    h: usize,
) {
    let min = region[1][1].expect("center column").min_y();
    for z in 0..W {
        for x in 0..W {
            let Some(c) = region[z / 16][x / 16] else {
                continue;
            };
            let col = z * W + x;
            let at = |y: i32| (y - min) as usize * W * W + col;
            let sources = runs(
                c.sky_frame.as_deref(),
                x as i32,
                z as i32,
                min,
                min + h as i32,
                tables,
                |y| states[at(y)],
            );
            for range in sources {
                for y in range {
                    light[at(y)] |= 0xf0;
                }
            }
        }
    }
    // Source runs can end on either side of a plane. Queue only their faces
    // against darker cells; the existing flood handles attenuation and shapes.
    for y in 0..h {
        for z in 0..W {
            for x in 0..W {
                let col = z * W + x;
                let p = y * W * W + col;
                if light[p] >> 4 != 15 {
                    continue;
                }
                let darker = |q: usize| light[q] >> 4 < 15 && states[q] & 15 < 15;
                if (y > 0 && darker(p - W * W))
                    || (y + 1 < h && darker(p + W * W))
                    || (x > 0 && present[col - 1] && darker(p - 1))
                    || (x + 1 < W && present[col + 1] && darker(p + 1))
                    || (z > 0 && present[col - W] && darker(p - W))
                    || (z + 1 < W && present[col + W] && darker(p + W))
                {
                    queue.push(pack_pos(x, y, z));
                }
            }
        }
    }
}
