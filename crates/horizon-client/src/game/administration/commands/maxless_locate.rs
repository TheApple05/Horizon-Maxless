//! The moving Overworld has no vanilla generator to query. Search its
//! resident biome cells in the same column and layer order as /locate biome.
use horizon_client::{
    maxless::{BigInt, abbreviated_y},
    text::Text,
    world::World,
};
use horizon_world::worldgen::generator::{BiomeSearch, out_from_origin, spiral_around};
use std::collections::HashMap;

pub(super) fn resident_biome<'a>(
    world: &World,
    search: &BiomeSearch<'_>,
    name: impl Fn(u16) -> Option<&'a str>,
) -> Option<(String, [i32; 3])> {
    let [x, y, z] = search.origin;
    // A result must be a legal teleport destination, including at an
    // optional floor or ceiling. Do not clamp an out-of-range sample to
    // the last stored biome and then offer to teleport outside the world.
    let (mut low, mut high) = (search.min_y, search.max_y);
    if let Some(layers) = &world.editable_y {
        low = low.max(layers.start);
        high = high.min(layers.end.saturating_sub(1));
    }
    if low > high {
        return None;
    }
    let heights = out_from_origin(y, low, high, search.vertical);
    let mut matched_biomes = HashMap::new();
    let mut column = |x: i32, z: i32| {
        let chunk = world.chunks.get_chunk(x >> 4, z >> 4)?;
        for &y in &heights {
            // F3 reads this same noise cell. Use live edits and evaluate
            // the command's biome or tag predicate only once per id.
            let id = chunk.biome(x, y, z);
            let found = matched_biomes
                .entry(id)
                .or_insert_with(|| name(id).filter(|n| (search.allowed)(n)));
            if let Some(biome) = *found {
                return Some((biome.to_owned(), [x, y, z]));
            }
        }
        None
    };
    // The first sample is the exact block at the source's feet.
    if let Some(hit) = column(x, z) {
        return Some(hit);
    }
    // Stop the spiral beyond the farthest resident column, even if the
    // full 6400-block search radius would allow many more empty rings.
    let farthest = world
        .chunks
        .keys()
        .map(|&(cx, cz)| cx.abs_diff(x >> 4).max(cz.abs_diff(z >> 4)))
        .max()?;
    let range = i64::from(search.radius).min(16 * i64::from(farthest) + 15) as i32;
    let radius = range.div_euclid(search.horizontal);
    spiral_around(radius).skip(1).find_map(|[sx, sz]| {
        column(
            x.checked_add(sx * search.horizontal)?,
            z.checked_add(sz * search.horizontal)?,
        )
    })
}

/// The native coordinate component, using the exact absolute block height.
pub(super) fn teleport_link(x: i32, y: &BigInt, z: i32) -> Text {
    let exact = horizon_client::maxless::compact::block(y);
    let label = abbreviated_y(&exact);
    Text::teleport_link_with_height(x, &exact, z, label.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::{chunk::Chunk, maxless::SHAPE};
    use horizon_world::registry::BlockStateId;
    use std::sync::Arc;

    fn world() -> World {
        let mut world = World::new(BlockStateId(0), 0);
        world.shape = SHAPE;
        world.vertical_window = true;
        world
    }

    fn paint(world: &mut World, [x, y, z]: [i32; 3], id: u16) {
        let key = (x >> 4, z >> 4);
        if !world.chunks.contains_key(&key) {
            let chunk = Chunk::with_layout(key.0, key.1, world.layout());
            world.chunks.insert(key, Arc::new(chunk));
        }
        let chunk = Arc::make_mut(world.chunks.get_mut(&key).unwrap());
        chunk.set_biome_cell((x & 15) >> 2, (y - SHAPE.min_y) >> 2, (z & 15) >> 2, id);
    }

    fn locate(world: &World, origin: [i32; 3]) -> Option<(String, [i32; 3])> {
        let search = BiomeSearch {
            allowed: &|name| matches!(name, "minecraft:forest" | "minecraft:taiga"),
            origin,
            radius: 64,
            horizontal: 32,
            vertical: 64,
            min_y: world.bottom_y(),
            max_y: world.top_y() - 1,
        };
        resident_biome(world, &search, |id| match id {
            0 => Some("minecraft:plains"),
            1 => Some("minecraft:forest"),
            2 => Some("minecraft:taiga"),
            _ => None,
        })
    }

    #[test]
    fn maxless_locate_samples_the_current_block_and_live_edits() {
        let mut world = world();
        let p = [-3, SHAPE.min_y, 19];
        paint(&mut world, p, 1);
        assert_eq!(locate(&world, p), Some(("minecraft:forest".into(), p)));
        paint(&mut world, p, 2);
        assert_eq!(locate(&world, p), Some(("minecraft:taiga".into(), p)));
        paint(&mut world, p, 0);
        paint(&mut world, [p[0] + 96, p[1], p[2]], 1);
        assert_eq!(locate(&world, p), None);
        assert_eq!(world.chunks.len(), 2);
    }

    #[test]
    fn maxless_locate_uses_native_order_inside_playable_layers() {
        let mut world = world();
        let origin = [1, 80, 1];
        let (up, down) = ([1, 144, 1], [1, 16, 1]);
        let (east, south) = ([33, 80, 1], [1, 80, 33]);
        for p in [down, up, south, east] {
            paint(&mut world, p, 1);
        }
        assert_eq!(locate(&world, origin).unwrap().1, up);
        world.editable_y = Some(16..144);
        assert_eq!(locate(&world, origin).unwrap().1, down);
        world.editable_y = Some(17..144);
        assert_eq!(locate(&world, origin).unwrap().1, east);
        world.chunks.remove(&(2, 0));
        assert_eq!(locate(&world, origin).unwrap().1, south);
    }

    #[test]
    fn maxless_locate_links_keep_exact_absolute_heights() {
        let origin = BigInt::from(1) << 64usize;
        let link = teleport_link(-3, &(origin + 85), 19).component();
        assert_eq!(link["extra"][0]["with"][1]["text"], "18446744073709551701");
        assert_eq!(link["click_event"]["action"], "suggest_command");
        assert_eq!(
            link["click_event"]["command"],
            "/tp @s -3 18446744073709551701 19"
        );
        let fits = 256 - "/tp @s 1 -1 -2".len() as u32;
        for zeros in [fits, fits + 1] {
            let y = -BigInt::from(10u32).pow(zeros);
            let command = format!("/tp @s 1 {y} -2");
            let link = teleport_link(1, &y, -2).component();
            let label = abbreviated_y(&y.to_string()).unwrap();
            assert_eq!(link["extra"][0]["with"][1]["text"], label);
            let click = &link["click_event"];
            if zeros == fits {
                assert_eq!(click["action"], "suggest_command");
                assert_eq!(click["command"], command);
            } else {
                assert_eq!(click["action"], "copy_to_clipboard");
                assert_eq!(click["value"], command);
            }
        }
    }
}
