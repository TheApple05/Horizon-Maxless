use super::super::*;
use crate::chunk::sky_frame::SkyFrame;

fn world(planes: &[i32], floor: i32, incoming: Option<u32>) -> HashMap<(i32, i32), Arc<Chunk>> {
    let mut map = HashMap::new();
    for z in -1..=1 {
        for x in -1..=1 {
            let mut c = Chunk::with_layout(x, z, ColumnLayout::new(0, 48).unwrap());
            c.sky_frame = Some(Arc::new(SkyFrame::new(
                planes.into(),
                floor,
                [incoming; 256],
            )));
            c.lit = true;
            map.insert((x, z), Arc::new(c));
        }
    }
    map
}

fn fresh(
    map: &HashMap<(i32, i32), Arc<Chunk>>,
    cx: i32,
    cz: i32,
    tables: &LightTables,
) -> Vec<Light> {
    let r = std::array::from_fn(|z| {
        std::array::from_fn(|x| {
            map.get(&(cx + x as i32 - 1, cz + z as i32 - 1))
                .map(Arc::as_ref)
        })
    });
    light_chunk(&r, tables, true)
}

#[test]
fn clipped_cavern_has_block_light_without_sunlight() {
    let t = tests::tables();
    let mut w = world(&[], 48, None);
    Arc::make_mut(w.get_mut(&(0, 0)).unwrap()).set(8, 40, 8, 2);
    let lights = fresh(&w, 0, 0, &t);
    assert_eq!(lights[2].get(index(8, 40, 8)), 14);
    assert_eq!(lights[2].get(index(8, 47, 8)) >> 4, 0);
}

#[test]
fn separate_skies_shadow_below_a_roof_and_incremental_edits_match_full_solve() {
    let t = tests::tables();
    let mut w = world(&[10, 38], -1, None);
    for dz in -1..=1 {
        for dx in -1..=1 {
            let c = Arc::make_mut(w.get_mut(&(dx, dz)).unwrap());
            for z in 0..16 {
                for x in 0..16 {
                    c.set(x, 22, z, 1);
                }
            }
        }
    }
    for dz in -1..=1 {
        for dx in -1..=1 {
            let light = fresh(&w, dx, dz, &t);
            apply_lighting(Arc::make_mut(w.get_mut(&(dx, dz)).unwrap()), light);
        }
    }
    let c = &w[&(0, 0)];
    assert_eq!(c.light(8, 11, 8) >> 4, 14); // diffuse light immediately above the lower plane
    assert_eq!(c.light(8, 18, 8) >> 4, 7);
    assert_eq!(c.light(8, 10, 8) >> 4, 15);
    assert_eq!(c.light(8, 23, 8) >> 4, 15);
    assert_eq!(c.light(8, 39, 8) >> 4, 14);
    for state in [0, 1] {
        Arc::make_mut(w.get_mut(&(0, 0)).unwrap()).set(8, 22, 8, state);
        relight(
            &mut w,
            &t,
            true,
            &[(8, 22, 8)],
            false,
            &mut LightChanges::default(),
        );
        let c = &w[&(0, 0)];
        assert_eq!(c.light(8, 18, 8) >> 4, if state == 0 { 15 } else { 7 });
        for (i, expected) in fresh(&w, 0, 0, &t).iter().enumerate() {
            assert!(
                c.sections[i].light.same_as(expected),
                "section {i}, roof {state}"
            );
        }
    }
}

#[test]
fn an_overhead_roof_has_the_same_shadow_after_a_window_shift() {
    let t = tests::tables();
    let solve = |offset: i32| {
        // The world has an intrinsic sky at absolute 30, another at 70,
        // and a projecting stone roof at 54. The first frame must take its
        // incoming lanes from the offscreen roof, the second can see it.
        let mut w = world(&[], -100, None);
        for (&(cx, cz), chunk) in &mut w {
            let c = Arc::make_mut(chunk);
            let mut top = [Some(0); 256];
            for z in 0..16 {
                for x in 0..16 {
                    let gx = cx * 16 + x;
                    let gz = cz * 16 + z;
                    if gx < 10 && gz < 12 {
                        if 54 - offset >= 48 {
                            top[(z * 16 + x) as usize] = None;
                        } else {
                            c.set(x, 54 - offset, z, 1);
                        }
                    }
                }
            }
            let planes = [30, 70]
                .iter()
                .map(|p| p - offset)
                .filter(|p| (0..48).contains(p))
                .collect::<Vec<_>>();
            c.sky_frame = Some(Arc::new(SkyFrame::new(
                planes.into_boxed_slice(),
                -100,
                top,
            )));
        }
        fresh(&w, 0, 0, &t)
    };
    let lower = solve(0);
    let upper = solve(16);
    // At 31..32, outside-of-frame scattered sources cannot reach the cell
    // from either top or bottom edge, even along a fully transparent ray.
    for y in 31..=32 {
        for z in 0..16 {
            for x in 0..16 {
                assert_eq!(
                    lower[(y / 16) as usize].get(index(x, y, z)),
                    upper[((y - 16) / 16) as usize].get(index(x, y - 16, z))
                );
            }
        }
    }
}

#[test]
fn transparent_overhead_state_can_occlude_the_top_edge_by_shape() {
    let t = tests::tables();
    // The bottom face of the slab above the frame seals the edge into air.
    let w = world(&[], 0, Some(3));
    let light = fresh(&w, 0, 0, &t);
    assert_eq!(light[2].get(index(8, 47, 8)) >> 4, 0);
}
