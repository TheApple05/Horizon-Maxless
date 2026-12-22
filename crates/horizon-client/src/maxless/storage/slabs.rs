//! Move existing Horizon NBT into the slabs that own it. Only coordinates
//! with known world-space semantics are translated. An item stack, a motion
//! vector or a mod's private compound is not a block position.
use super::{BOTTOM, COUNT, Coord, Fragment, HEIGHT, Overrides, Parts};
use crate::{
    Result,
    chunk::{Section, block_strategy},
    maxless::translated_y,
    save,
};
use horizon_core::nbt::{Compound, NamedTag, Tag};
use horizon_core::paletted::PalettedContainer;
use horizon_world::{DATA_VERSION, chunk_status::ChunkStatus, registry::BlockRegistry};
use num_bigint::BigInt;
use std::sync::Arc;

const LISTS: [&str; 3] = ["block_entities", "block_ticks", "fluid_ticks"];

fn slot(y: i32) -> Result<usize> {
    if !(BOTTOM..BOTTOM + HEIGHT * COUNT as i32).contains(&y) {
        return Err(format!("block Y {y} outside Maxless window").into());
    }
    Ok(((y - BOTTOM) / HEIGHT) as usize)
}

fn section_slot(sy: i32) -> Result<usize> {
    slot(sy.checked_mul(16).ok_or("section Y overflow")?)
}

fn validate(folder: &str, (x, z): Coord, root: &NamedTag) -> Result<()> {
    if root.tag.get("DataVersion") != Some(&Tag::Int(DATA_VERSION)) {
        return Err("incompatible Maxless record version".into());
    }
    match folder {
        "region" => {
            if save::validate_saved_chunk_header(root)? != ChunkStatus::Full
                || root.tag.get("xPos") != Some(&Tag::Int(x))
                || root.tag.get("zPos") != Some(&Tag::Int(z))
                || root.tag.get("yPos") != Some(&Tag::Int(BOTTOM >> 4))
            {
                return Err("invalid Maxless terrain header".into());
            }
        }
        "entities" => {
            if !matches!(root.tag.get("Position"), Some(Tag::IntArray(p)) if p == &[x,z]) {
                return Err("invalid Maxless entity column".into());
            }
        }
        "poi" => save::validate_saved_poi_sections(root)?,
        _ => return Err("unknown Maxless record type".into()),
    }
    Ok(())
}

fn list(map: &mut Compound, key: &str) -> Result<Vec<Tag>> {
    match map.remove(&key.into()) {
        Some(Tag::List(items)) => Ok(items),
        None => Ok(Vec::new()),
        _ => Err(format!("invalid Maxless {key} list").into()),
    }
}

fn section_y(section: &Tag) -> Result<i32> {
    let Some(Tag::Byte(y)) = section.get("Y") else {
        return Err("missing section Y".into());
    };
    for name in ["block_states", "biomes"] {
        let palette = section.get(name).and_then(|p| p.get("palette"));
        if !matches!(palette, Some(Tag::List(v)) if !v.is_empty()) {
            return Err(format!("missing {name} palette").into());
        }
    }
    Ok(i32::from(*y))
}

fn block_y(tag: &Tag) -> Result<i32> {
    match tag.get("y") {
        Some(Tag::Int(y)) => Ok(*y),
        _ => Err("missing block Y".into()),
    }
}

fn entity_y(tag: &Tag) -> Result<f64> {
    if let Some(Tag::List(pos)) = tag.get("Pos")
        && let [Tag::Double(_), Tag::Double(y), Tag::Double(_)] = pos[..]
        && f64::from_bits(y).is_finite()
    {
        return Ok(f64::from_bits(y));
    }
    Err("invalid entity position".into())
}

fn record_slot(name: &str, record: &Tag) -> Result<usize> {
    if name == "Entities" {
        // A projectile can briefly leave the active window. Keep it with
        // the nearest edge slab and preserve its exact position.
        let y = entity_y(record)?.floor() as i32;
        slot(y.clamp(BOTTOM, BOTTOM + COUNT as i32 * HEIGHT - 1))
    } else {
        slot(block_y(record)?)
    }
}

// The order matters for scheduled ticks with the same delay and priority.
// Keep the original ordinal beside each value rather than grouping by height
// permanently. An entity and its passenger tree always stay together.
fn partition(fields: &mut Compound, bins: &mut [Compound; COUNT], name: &str) -> Result<()> {
    let mut values: [Vec<Tag>; COUNT] = std::array::from_fn(|_| Default::default());
    let mut order: [Vec<i32>; COUNT] = std::array::from_fn(|_| Default::default());
    for (n, item) in list(fields, name)?.into_iter().enumerate() {
        let i = record_slot(name, &item)?;
        values[i].push(item);
        order[i].push(n.try_into()?);
    }
    for ((bin, items), indices) in bins.iter_mut().zip(values).zip(order) {
        if !items.is_empty() {
            bin.insert(
                name.into(),
                Tag::compound([
                    ("order", Tag::IntArray(indices)),
                    ("values", Tag::List(items)),
                ]),
            );
        }
    }
    Ok(())
}

fn split_region(fields: &mut Compound, bins: &mut [Compound; COUNT]) -> Result<()> {
    // Maxless starts at the current format. Inline legacy entities would
    // otherwise be duplicated in every slab and loaded again with a new Y.
    if !list(fields, "entities")?.is_empty() {
        return Err("inline entities require a world upgrade".into());
    }
    let mut seen = [false; COUNT];
    for mut section in list(fields, "sections")? {
        let sy = section_y(&section)?;
        let index = section_slot(sy)?;
        if std::mem::replace(&mut seen[index], true) {
            return Err("duplicate Maxless section".into());
        }
        if let Tag::Compound(map) = &mut section {
            map.remove(&"BlockLight".into());
            map.remove(&"SkyLight".into());
        }
        bins[index].insert("section".into(), section);
    }
    if seen.contains(&false) {
        return Err("incomplete Maxless terrain column".into());
    }
    let mut post = list(fields, "PostProcessing")?;
    if post.is_empty() {
        post.resize(COUNT, Tag::List(Vec::new()));
    }
    if post.len() != COUNT {
        return Err("invalid section postprocessing count".into());
    }
    for (bin, mark) in bins.iter_mut().zip(post) {
        bin.insert("PostProcessing".into(), mark);
    }
    for name in LISTS {
        partition(fields, bins, name)?;
    }
    // A slab has no permanent top or bottom. The changing light boundary
    // and column heights belong to the active view alone.
    fields.remove(&"Heightmaps".into());
    fields.remove(&"isLightOn".into());
    Ok(())
}

fn poi_sections(fields: &mut Compound) -> Result<Compound> {
    match fields.remove(&"Sections".into()) {
        Some(Tag::Compound(sections)) => Ok(sections),
        _ => Err("missing POI sections".into()),
    }
}

pub(super) fn split(folder: &str, key: Coord, root: NamedTag) -> Result<Parts<NamedTag>> {
    validate(folder, key, &root)?;
    let Tag::Compound(mut fields) = root.tag else {
        return Err("invalid Maxless record".into());
    };
    let mut bins: [Compound; COUNT] = std::array::from_fn(|_| Default::default());
    match folder {
        "region" => split_region(&mut fields, &mut bins)?,
        "entities" => partition(&mut fields, &mut bins, "Entities")?,
        "poi" => {
            let mut sections: [Compound; COUNT] = std::array::from_fn(|_| Default::default());
            for (name, mut section) in poi_sections(&mut fields)? {
                let sy = name.to_string()?.parse()?;
                let index = section_slot(sy)?;
                shift_poi_records(&mut section, sy, 0)?;
                sections[index].insert(name, section);
            }
            for (bin, values) in bins.iter_mut().zip(sections) {
                if !values.is_empty() {
                    bin.insert("Sections".into(), Tag::Compound(values));
                }
            }
        }
        _ => return Err("unknown Maxless record type".into()),
    }
    Ok(bins.map(|mut bin| {
        // Empty entities and POI records erase any previous occupants.
        // Terrain always owns its section, even in air.
        if bin.is_empty() {
            return None;
        }
        bin.extend(fields.clone());
        Some(NamedTag {
            name: root.name.clone(),
            tag: Tag::Compound(bin),
        })
    }))
}

/// Writing the same entity from different frames should not change its
/// bytes. For an ordinary section, its own base is a convenient origin:
/// each root Y is then in [0, 16). The page header already records which
/// local slot the NBT uses. Its physical key and ownership never change.
pub(super) fn normalized_entities(source: usize, original: &NamedTag) -> Option<(usize, NamedTag)> {
    let zero = slot(0).ok()?;
    if source == zero {
        return None;
    }
    let shift = Shift {
        blocks: (zero as i32 - source as i32) * HEIGHT,
        exact: true,
    };
    let mut root = original.clone();
    // split() has already paired each list with its original ordinals.
    let Tag::List(entities) = root.tag.get_mut("Entities")?.get_mut("values")? else {
        return None;
    };
    for entity in entities {
        shift_tree(entity, shift).ok()?;
        // A projectile beyond the window is clamped to its edge slot.
        // Leave it in the writer's coordinates until it returns.
        if record_slot("Entities", entity).ok()? != zero {
            return None;
        }
    }
    Some((zero, root))
}

#[derive(Clone, Copy)]
struct Shift {
    blocks: i32,
    exact: bool,
}

impl Shift {
    fn view(blocks: i32) -> Self {
        Self {
            blocks,
            exact: false,
        }
    }

    fn y(self, local: f64) -> Result<f64> {
        if !self.exact {
            return Ok(translated_y(local, self.blocks));
        }
        // FastTwoSum: subtract the larger-magnitude addend from the
        // rounded sum. Recovering the other addend exactly rules out
        // lost low bits, including at a block face. Keep negative zero
        // in the original slot too, since the NBT stores its sign bit.
        let offset = f64::from(self.blocks);
        let moved = local + offset;
        let (large, small) = if local.abs() >= offset.abs() {
            (local, offset)
        } else {
            (offset, local)
        };
        if !local.is_finite() || local.to_bits() == (-0.0f64).to_bits() || moved - large != small {
            return Err("inexact Maxless storage translation".into());
        }
        Ok(moved)
    }
}

fn shift_array(pos: &mut [i32], delta: i32) -> Result<()> {
    if let [_, y, _] = pos {
        *y = y.checked_add(delta).ok_or("block position overflow")?;
    }
    Ok(())
}

fn shift_global_pos(value: &mut Tag, delta: i32) -> Result<()> {
    if let Some(Tag::String(dim)) = value.get("dimension")
        && dim.to_string_lossy() == "minecraft:overworld"
        && let Some(Tag::IntArray(pos)) = value.get_mut("pos")
    {
        shift_array(pos, delta)?;
    }
    Ok(())
}

// A spawner's optional explicit spawn spot is a world-space Vec3. A
// missing spot uses the spawner block itself and must stay absent.
fn shift_spawn_spot(data: Option<&mut Tag>, shift: Shift) -> Result<()> {
    if let Some(pos) = data
        .and_then(|data| data.get_mut("entity"))
        .and_then(|entity| entity.get_mut("Pos"))
        && let Some([x, y, z]) = crate::mobs::spawner::read_pos(Some(pos))
    {
        if shift.exact
            && !matches!(pos, Tag::List(v) if v.iter().all(|p| matches!(p, Tag::Double(_))))
        {
            return Err("spawn position needs its original numeric type".into());
        }
        *pos = save::doubles(&[x, shift.y(y)?, z]);
    }
    Ok(())
}

fn shift_spawn_options(options: Option<&mut Tag>, shift: Shift) -> Result<()> {
    if let Some(Tag::List(options)) = options {
        for option in options {
            shift_spawn_spot(option.get_mut("data"), shift)?;
        }
    }
    Ok(())
}

// A vibration in flight stores the emission point, including its
// sub-block position. The event currently under selection uses the same
// layout. Distance, delay, source and projectile owner stay unchanged.
fn shift_vibration(event: Option<&mut Tag>, shift: Shift) -> Result<()> {
    if let Some(Tag::List(pos)) = event.and_then(|event| event.get_mut("pos"))
        && let [_, Tag::Double(y), _] = &mut pos[..]
    {
        *y = shift.y(f64::from_bits(*y))?.to_bits();
    }
    Ok(())
}

fn shift_anchors(fields: &mut Compound, shift: Shift) -> Result<()> {
    let delta = shift.blocks;
    for key in [
        "block_pos",
        "anchor_pos",
        "home_pos",
        "leash",
        "hive_pos",
        "flower_pos",
        "patrol_target",
        "wander_target",
        "sleeping_pos",
        "bound_pos",
        "exit_portal",
    ] {
        if let Some(Tag::IntArray(pos)) = fields.get_mut(&key.into()) {
            shift_array(pos, delta)?;
        }
    }
    if let Some(Tag::Int(y)) = fields
        .get_mut(&"leash".into())
        .and_then(|lead| lead.get_mut(crate::mobs::leash::HOLDER_Y))
    {
        *y = y.checked_add(delta).ok_or("leash holder height overflow")?;
    }
    for key in ["TileY", "SleepingY"] {
        if let Some(Tag::Int(y)) = fields.get_mut(&key.into()) {
            *y = y.checked_add(delta).ok_or("entity anchor overflow")?;
        }
    }
    match save::text(fields.get(&"id".into())).as_deref() {
        Some("minecraft:sculk_catalyst") => {
            if let Some(Tag::List(cursors)) = fields.get_mut(&"cursors".into()) {
                for cursor in cursors {
                    if let Some(Tag::IntArray(pos)) = cursor.get_mut("pos") {
                        shift_array(pos, delta)?;
                    }
                }
            }
        }
        Some(
            "minecraft:sculk_sensor"
            | "minecraft:calibrated_sculk_sensor"
            | "minecraft:sculk_shrieker"
            | "minecraft:warden"
            | "minecraft:allay",
        ) => {
            if let Some(listener) = fields.get_mut(&"listener".into()) {
                shift_vibration(listener.get_mut("event"), shift)?;
                if let Some(selector) = listener.get_mut("selector") {
                    shift_vibration(selector.get_mut("event"), shift)?;
                }
            }
        }
        Some("minecraft:beehive") => {
            // The occupant stores its own target in addition to the hive's.
            // Item data inside a container is not a live bee.
            if let Some(Tag::List(occupants)) = fields.get_mut(&"bees".into()) {
                for bee in occupants {
                    if let Some(data) = bee.get_mut("entity_data")
                        && matches!(data.get("id"), Some(Tag::String(id)) if id.to_string_lossy() == "minecraft:bee")
                        && let Some(Tag::IntArray(pos)) = data.get_mut("flower_pos")
                    {
                        shift_array(pos, delta)?;
                    }
                }
            }
        }
        Some("minecraft:mob_spawner" | "minecraft:spawner" | "minecraft:spawner_minecart") => {
            shift_spawn_spot(fields.get_mut(&"SpawnData".into()), shift)?;
            shift_spawn_options(fields.get_mut(&"SpawnPotentials".into()), shift)?;
        }
        Some("minecraft:trial_spawner") => {
            shift_spawn_spot(fields.get_mut(&"spawn_data".into()), shift)?;
            for key in ["normal_config", "ominous_config"] {
                if let Some(config) = fields.get_mut(&key.into()) {
                    shift_spawn_options(config.get_mut("spawn_potentials"), shift)?;
                }
            }
        }
        _ => {}
    }
    // Vanilla global-position memories can refer to another dimension.
    if let Some(Tag::Compound(brain)) = fields.get_mut(&"Brain".into())
        && let Some(Tag::Compound(memories)) = brain.get_mut(&"memories".into())
    {
        for (name, entry) in memories {
            match entry.get_mut("value") {
                Some(Tag::List(places))
                    if name.to_string_lossy() == "minecraft:sniffer_explored_positions" =>
                {
                    for place in places {
                        shift_global_pos(place, delta)?;
                    }
                }
                Some(value) => shift_global_pos(value, delta)?,
                None => {}
            }
        }
    }
    Ok(())
}

/// Translate a captured entity tree into the receiving simulation frame.
/// This updates position and block anchors, never velocity or identity.
pub fn shift_entity(entity: &mut Tag, delta: i32) -> Result<()> {
    shift_tree(entity, Shift::view(delta))
}

fn shift_tree(entity: &mut Tag, shift: Shift) -> Result<()> {
    let mut pending = vec![entity];
    while let Some(node) = pending.pop() {
        // Some early readers of this page format left listener and
        // leash coordinates in the writer's frame. Do not force those
        // readers to project a previously same-frame save.
        if shift.exact
            && (node.get("listener").is_some()
                || node
                    .get("leash")
                    .and_then(|lead| lead.get(crate::mobs::leash::HOLDER_Y))
                    .is_some())
        {
            return Err("anchor needs the writer's frame".into());
        }
        // A nested passenger can omit Pos. Its root determines its
        // destination, and the entity loader mounts it there.
        let y = node.get("Pos").map(|_| entity_y(node)).transpose()?;
        let Tag::Compound(fields) = node else {
            return Err("invalid entity".into());
        };
        if let Some(y) = y
            && let Some(Tag::List(pos)) = fields.get_mut(&"Pos".into())
        {
            pos[1] = Tag::Double(shift.y(y)?.to_bits());
        }
        if let Some(Tag::List(impact)) = fields.get_mut(&"current_explosion_impact_pos".into())
            && let [_, Tag::Double(y), _] = &mut impact[..]
        {
            *y = shift.y(f64::from_bits(*y))?.to_bits();
        }
        shift_anchors(fields, shift)?;
        if let Some(Tag::List(children)) = fields.get_mut(&"Passengers".into()) {
            pending.extend(children);
        }
    }
    Ok(())
}

/// A mounted guest may return in a different window before their saved
/// vehicle has spawned. This tree lives in player data outside chunk saves.
/// Keep the original wrapper intact if any passenger fails validation.
pub fn rebase_vehicle(raw: &mut Tag, old: &BigInt, new: &BigInt) -> Result<()> {
    if old == new {
        return Ok(());
    }
    let Some(entity) = raw
        .get_mut("RootVehicle")
        .and_then(|wrapper| wrapper.get_mut("Entity"))
    else {
        return Ok(());
    };
    let delta = i32::try_from(old - new)?;
    let mut moved = entity.clone();
    shift_entity(&mut moved, delta)?;
    *entity = moved;
    Ok(())
}

fn gather(
    fields: &mut Compound,
    name: &str,
    source: usize,
    delta: i32,
    out: &mut Vec<(i32, Tag)>,
) -> Result<()> {
    let Some(field) = fields.remove(&name.into()) else {
        return Ok(());
    };
    let Tag::Compound(mut bundle) = field else {
        return Err("invalid Maxless record list".into());
    };
    let items = list(&mut bundle, "values")?;
    let Some(Tag::IntArray(order)) = bundle.remove(&"order".into()) else {
        return Err("missing Maxless record order".into());
    };
    if items.len() != order.len() {
        return Err("invalid Maxless record order".into());
    }
    for (n, mut item) in order.into_iter().zip(items) {
        if record_slot(name, &item)? != source {
            return Err("record in the wrong Maxless slab".into());
        }
        if delta != 0 {
            if name == "Entities" {
                shift_entity(&mut item, delta)?;
            } else {
                let y = block_y(&item)?;
                if let Tag::Compound(fields) = &mut item {
                    fields.insert("y".into(), Tag::Int(y + delta));
                    if name == "block_entities" {
                        shift_anchors(fields, Shift::view(delta))?;
                    }
                }
            }
        }
        out.push((n, item));
    }
    Ok(())
}

fn shift_poi_records(section: &mut Tag, sy: i32, delta: i32) -> Result<()> {
    if let Tag::Compound(map) = section
        && let Some(Tag::List(records)) = map.get_mut(&"Records".into())
    {
        for record in records {
            if let Tag::Compound(record) = record
                && let Some(Tag::IntArray(p)) = record.get_mut(&"pos".into())
                && p.len() == 3
                && p[1] >> 4 == sy
            {
                shift_array(p, delta)?;
            } else {
                return Err("invalid Maxless POI position".into());
            }
        }
    }
    Ok(())
}

fn join_poi(fields: &mut Compound, source: usize, delta: i32, out: &mut Compound) -> Result<()> {
    for (name, mut section) in poi_sections(fields)? {
        let sy: i32 = name.to_string()?.parse()?;
        if section_slot(sy)? != source {
            return Err("POI section in the wrong slab".into());
        }
        shift_poi_records(&mut section, sy, delta)?;
        out.insert((sy + (delta >> 4)).to_string().as_str().into(), section);
    }
    Ok(())
}

/// The stored section Y is the local address in its writer's window.
fn read_section(fields: &mut Compound, source: usize) -> Result<Tag> {
    let section = fields
        .remove(&"section".into())
        .ok_or("missing Maxless section")?;
    if section_slot(section_y(&section)?)? != source {
        return Err("section in the wrong Maxless slab".into());
    }
    Ok(section)
}

fn projected_section(fields: &mut Compound, source: usize, slot: usize) -> Result<Tag> {
    let mut section = read_section(fields, source)?;
    if source != slot
        && let Tag::Compound(map) = &mut section
    {
        let sy = (BOTTOM >> 4) + slot as i32;
        map.insert("Y".into(), Tag::Byte(sy as i8));
    }
    Ok(section)
}

/// The far view only needs the section palettes, never the saved simulation.
pub(super) fn far_section(key: Coord, part: Fragment, slot: usize) -> Result<Tag> {
    validate("region", key, &part.root)?;
    let Tag::Compound(mut fields) = part.root.tag else {
        return Err("invalid Maxless terrain".into());
    };
    projected_section(&mut fields, part.source, slot)
}

/// Daylight only needs block states. Do not instantiate block entities,
/// schedule ticks or import biomes from outside the view.
/// An explicit all-air section is significant: a player removed a roof.
pub(super) fn sky_sections(
    key: Coord,
    part: Fragment,
    bottom: i32,
    end: i32,
    registry: &BlockRegistry,
    out: &mut Overrides,
) -> Result<()> {
    validate("region", key, &part.root)?;
    let Tag::Compound(mut fields) = part.root.tag else {
        return Err("invalid Maxless roof".into());
    };
    let section = read_section(&mut fields, part.source)?;
    let y = bottom;
    if y <= end {
        let states = section.get("block_states").ok_or("missing roof blocks")?;
        let Some(Tag::List(entries)) = states.get("palette") else {
            return Err("missing roof palette".into());
        };
        let palette = entries
            .iter()
            .map(|tag| {
                registry
                    .saved_state_id(tag)
                    .map(|id| id.0)
                    .ok_or("unknown Maxless roof block")
            })
            .collect::<std::result::Result<_, _>>()?;
        let packed = match states.get("data") {
            Some(Tag::LongArray(words)) => {
                Some(words.iter().map(|&v| v as u64).collect::<Vec<_>>())
            }
            None => None,
            _ => return Err("invalid Maxless roof blocks".into()),
        };
        let blocks = PalettedContainer::from_packed(block_strategy(), palette, packed.as_deref())?;
        out.push((
            y >> 4,
            Arc::new(Section {
                blocks,
                ..Default::default()
            }),
        ));
    }
    Ok(())
}

pub(super) fn join(folder: &str, key: Coord, parts: Parts<Fragment>) -> Result<Option<NamedTag>> {
    if parts.iter().all(Option::is_none) {
        return Ok(None);
    }
    let mut sections = Vec::with_capacity(COUNT);
    let mut post = vec![Tag::List(Vec::new()); COUNT];
    let mut poi = Compound::new();
    let mut lists: [Vec<(i32, Tag)>; 3] = Default::default();
    let names: &[&str] = match folder {
        "region" => &LISTS,
        "entities" => &["Entities"],
        "poi" => &[],
        _ => return Err("unknown Maxless record type".into()),
    };
    let mut selected = None;
    let mut rank = None;
    for (slot, part) in parts.into_iter().enumerate() {
        let Some(Fragment { source, root }) = part else {
            continue;
        };
        validate(folder, key, &root)?;
        let Tag::Compound(mut fields) = root.tag else {
            return Err("invalid Maxless record".into());
        };
        let delta = (slot as i32 - source as i32) * HEIGHT;
        if folder == "region" {
            sections.push(projected_section(&mut fields, source, slot)?);
            let Some(marks @ Tag::List(_)) = fields.remove(&"PostProcessing".into()) else {
                return Err("incomplete Maxless slab".into());
            };
            post[slot] = marks;
        } else if folder == "poi" {
            join_poi(&mut fields, source, delta, &mut poi)?;
        }
        for (name, out) in names.iter().zip(lists.iter_mut()) {
            gather(&mut fields, name, source, delta, out)?;
        }
        // Column-wide data follows the newest part. Prefer the center for ties.
        let update = save::number(fields.get(&"LastUpdate".into())).unwrap_or_default();
        let priority = (update, slot == COUNT / 2);
        if rank.is_none_or(|old| priority > old) {
            selected = Some((root.name, fields));
            rank = Some(priority);
        }
    }
    let Some((name, mut fields)) = selected else {
        return Ok(None);
    };
    if folder == "region" {
        // Streaming relights the stitched view. Chunk computes the new
        // surface heights on demand, including newly generated sections.
        fields.insert("isLightOn".into(), Tag::Byte(0));
        fields.remove(&"Heightmaps".into());
        fields.insert("sections".into(), Tag::List(sections));
        fields.insert("PostProcessing".into(), Tag::List(post));
    } else if folder == "poi" {
        fields.insert("Sections".into(), Tag::Compound(poi));
    }
    for (&key, mut items) in names.iter().zip(lists) {
        items.sort_by_key(|(ordinal, _)| *ordinal);
        fields.insert(
            key.into(),
            Tag::List(items.into_iter().map(|(_, item)| item).collect()),
        );
    }
    Ok(Some(NamedTag {
        name,
        tag: Tag::Compound(fields),
    }))
}
