//! A vanilla lodestone target carries a packed block position. Keep its exact
//! Overworld Y on the item so a later owner can check it from any window.
use crate::game::{Dim, levels::Levels};
use horizon_assets::item_model::GlobalPos;
use horizon_client::{
    items::ItemStack,
    maxless::{
        ADDRESS_BYTES, BigInt,
        compact::{INLINE_BYTES as MAX_BYTES, Prefix, Projection},
    },
    save::{Level, SaveDir},
};
use horizon_core::nbt::Tag;
use serde_json::Value;

const OVERWORLD: &str = "minecraft:overworld";
const TRACKER: &str = "minecraft:lodestone_tracker";
const CUSTOM: &str = "minecraft:custom_data";
const REMOVED_CUSTOM: &str = "!minecraft:custom_data";
const ADDRESS: &str = "horizon:maxless_lodestone";

/// Borrow just the level metadata while a player's or mob's stacks are mutable.
pub(in crate::game) fn origin<'a>(
    dim: Dim,
    primary: &'a Level,
    levels: &'a Levels,
) -> Option<&'a BigInt> {
    if dim == Dim::Overworld {
        primary.maxless.as_ref()
    } else {
        levels.maxless_windows.get(&dim)
    }
    .map(|window| &window.origin)
}

/// Prefer the current level's immutable store, which owns its prefix cache.
pub(in crate::game) fn frame<'a>(
    dim: Dim,
    primary: &'a Level,
    levels: &'a Levels,
    save: &'a SaveDir,
) -> Option<Projection<'a>> {
    let origin = origin(dim, primary, levels)?;
    Some(save.maxless_store().map_or_else(
        || Projection::uncached(origin),
        |store| store.item_projection(),
    ))
}

pub(in crate::game) struct Binding {
    tracker: Tag,
    address: Option<Tag>,
}

impl Binding {
    pub(in crate::game) fn new(
        dim: &str,
        origin: Option<&BigInt>,
        mut pos: [i32; 3],
    ) -> Option<Self> {
        let mut dimension = dim;
        let mut address = None;
        if let Some(origin) = origin {
            let y = origin + pos[1];
            if y.bits() > (ADDRESS_BYTES * 8) as u64 {
                return None;
            }
            let value = if let Some(prefix) = Prefix::for_block(&y) {
                // Carry the same compact reference as F3+C, independent
                // of the binder's slot and of the eventual receiver.
                ("ref", Tag::String(prefix.to_string().as_str().into()))
            } else {
                ("y", Tag::ByteArray(y.to_signed_bytes_be()))
            };
            // The ordinary GlobalPos crosses the wire with 12 signed Y bits.
            // Its representation depends only on the target, never the binder.
            pos[1] = i32::try_from(&y).ok().map_or_else(
                || if y < BigInt::ZERO { -2048 } else { 2047 },
                |local| local.clamp(-2048, 2047),
            );
            dimension = OVERWORLD;
            address = Some(Tag::compound([("pos", Tag::IntArray(pos.to_vec())), value]));
        }
        Some(Self {
            tracker: Tag::compound([
                (
                    "target",
                    Tag::compound([
                        ("dimension", Tag::String(dimension.into())),
                        ("pos", Tag::IntArray(pos.to_vec())),
                    ]),
                ),
                ("tracked", Tag::Byte(1)),
            ]),
            address,
        })
    }

    pub(in crate::game) fn apply(&self, stack: &mut ItemStack) -> bool {
        if !set_address(stack, self.address.clone()) {
            return false;
        }
        stack
            .data_mut()
            .set_other("!minecraft:lodestone_tracker", None);
        stack
            .data_mut()
            .set_other(TRACKER, Some(self.tracker.clone()));
        true
    }
}

fn address(stack: &ItemStack) -> Option<&Tag> {
    stack.data()?.other(CUSTOM)?.get(ADDRESS)
}

pub(super) fn has_address(stack: &ItemStack) -> bool {
    address(stack).is_some()
}

pub(super) fn remove_address(stack: &mut ItemStack) {
    set_address(stack, None);
}

fn set_address(stack: &mut ItemStack, value: Option<Tag>) -> bool {
    if value.is_none() && !has_address(stack) {
        return true;
    }
    let adding = value.is_some();
    let data = stack.data();
    let (mut fields, previous) = match data.and_then(|d| d.other(CUSTOM)) {
        Some(tag @ Tag::Compound(fields)) => {
            // Check modded data before copying it and the augmented component
            // before committing. A peer must be able to decode the whole tag.
            if adding
                && !fields.is_empty()
                && horizon_protocol::buf::check_network_nbt(tag).is_err()
            {
                return false;
            }
            (fields.clone(), 0)
        }
        None => (
            Default::default(),
            if data.is_some_and(|d| d.other(REMOVED_CUSTOM).is_some()) {
                2
            } else {
                1
            },
        ),
        _ => return false,
    };
    let old = fields.remove(&ADDRESS.into());
    // Removing our last field restores an absent component or its explicit
    // removal patch. An originally present empty compound stays present.
    let previous = match old.as_ref().and_then(|tag| tag.get("created_component")) {
        Some(Tag::Byte(n @ (1 | 2))) => *n,
        _ => previous,
    };
    if let Some(Tag::Compound(mut tag)) = value {
        if previous != 0 {
            tag.insert("created_component".into(), Tag::Byte(previous));
        }
        fields.insert(ADDRESS.into(), Tag::Compound(tag));
    }
    let custom = (!fields.is_empty() || previous == 0).then_some(Tag::Compound(fields));
    if adding
        && custom
            .as_ref()
            .is_some_and(|tag| horizon_protocol::buf::check_network_nbt(tag).is_err())
    {
        return false;
    }
    let removed = (custom.is_none() && previous == 2).then(|| Tag::Compound(Default::default()));
    let data = stack.data_mut();
    data.set_other(REMOVED_CUSTOM, removed);
    data.set_other(CUSTOM, custom);
    true
}

fn projected(bytes: &[u8], origin: &BigInt) -> Option<i64> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return None;
    }
    // The inline target is bounded by its byte count. Far beyond that size
    // its difference cannot fit i32, which is all either caller can use.
    if origin.bits() > (MAX_BYTES * 8 + 1) as u64 {
        return Some(if origin < &BigInt::ZERO {
            i64::MAX
        } else {
            i64::MIN
        });
    }
    let y = BigInt::from_signed_bytes_be(bytes) - origin;
    Some(i64::try_from(&y).unwrap_or_else(|_| if y < BigInt::ZERO { i64::MIN } else { i64::MAX }))
}

pub(super) fn local_y(stack: &ItemStack, pos: [i32; 3], frame: Projection<'_>) -> Option<i32> {
    let address = address(stack)?;
    // An item modifier may have replaced the public tracker separately.
    if !matches!(address.get("pos"), Some(Tag::IntArray(p)) if p.as_slice() == pos) {
        return None;
    }
    match (address.get("y"), address.get("ref")) {
        (Some(Tag::ByteArray(bytes)), None) => {
            i32::try_from(projected(bytes, frame.origin())?).ok()
        }
        (None, Some(Tag::String(token))) => frame.project(reference(&token.to_string_lossy())?),
        _ => None,
    }
}

fn reference(token: &str) -> Option<Prefix> {
    if token.contains('.') {
        return None;
    }
    Some(Prefix::parse(token)?.0)
}

pub(in crate::game) fn render_target(
    mut target: GlobalPos,
    custom: Option<&Value>,
    frame: Option<Projection<'_>>,
    dimension: &str,
) -> Option<GlobalPos> {
    let marker = custom.and_then(|v| v.get(ADDRESS));
    if target.dimension != OVERWORLD {
        // An old internal slot name can later belong to an unrelated window.
        return (frame.is_none() || target.dimension != dimension).then_some(target);
    }
    if marker.is_none() && frame.is_none() {
        return Some(target);
    }
    let marker = marker?;
    let frame = frame?;
    let pos = marker.get("pos")?.as_array()?;
    if pos.len() != 3
        || !pos
            .iter()
            .zip(target.pos)
            .all(|(v, p)| v.as_i64() == Some(i64::from(p)))
    {
        return None;
    }
    if let Some(token) = marker.get("ref") {
        if marker.get("y").is_some() {
            return None;
        }
        let prefix = reference(token.as_str()?)?;
        // A far compass still supplies the true bearing. Only a target
        // in the same interval can coincide with the user's block.
        target.pos[1] = frame.project(prefix).unwrap_or(i32::MAX);
        target.dimension = dimension.to_owned();
        return Some(target);
    }
    let bytes = marker.get("y")?.as_array()?;
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return None;
    }
    let bytes = bytes
        .iter()
        .map(|v| Some(i8::try_from(v.as_i64()?).ok()? as u8))
        .collect::<Option<Vec<_>>>()?;
    let y = projected(&bytes, frame.origin())?;
    // Compass bearing is horizontal. Only coincidence with the exact block
    // center uses Y, so a distant target still points in its known direction.
    target.pos[1] = y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    target.dimension = dimension.to_owned();
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_items::item_nbt::{item_from_nbt, item_to_nbt};
    use horizon_protocol::buf::{Codec, Reader, Writer};
    use horizon_protocol::item::{Slot, component};
    use horizon_protocol::registry::{Builtin, Dynamic, Ids};

    fn wire_copy(stack: ItemStack) -> ItemStack {
        let mut components = vec![String::new(); component::LODESTONE_TRACKER as usize + 1];
        components[component::CUSTOM_DATA as usize] = CUSTOM.to_owned();
        components[component::LODESTONE_TRACKER as usize] = TRACKER.to_owned();
        let builtin = Builtin {
            registries: [
                (
                    "minecraft:item".into(),
                    Ids::from_names(vec!["minecraft:air".into(), "minecraft:compass".into()]),
                ),
                (
                    "minecraft:data_component_type".into(),
                    Ids::from_names(components),
                ),
            ]
            .into(),
        };
        let send = horizon_client::lan::guest::stack_to_network(
            |name| builtin.get("minecraft:item").unwrap().id(name).unwrap(),
            |_, _| None,
            &Some(stack),
        );
        let mut bytes = Writer::new();
        Slot::write(&send, &mut bytes);
        let received = Slot::read(&mut Reader::new(&bytes.data)).unwrap().unwrap();
        horizon_client::item_sync::from_network(&received, &builtin, &Dynamic::default())
    }

    #[test]
    fn signed_lodestone_survives_slot_transfer_and_disk_reload() {
        let far = BigInt::from(1) << 207usize;
        let beyond = BigInt::from(1) << 87000usize;
        for (source, wire_y) in [
            (BigInt::ZERO, 80),
            (far.clone(), 2047),
            (-far, -2048),
            (beyond.clone(), 2047),
            (-beyond, -2048),
        ] {
            let receiver = &source + 128;
            let mut stack = ItemStack::new("minecraft:compass", 1);
            let other = horizon_core::nbt::parse_snbt("{kept:[B;1b,-2b]}")
                .unwrap()
                .0;
            stack.data_mut().set_other(CUSTOM, Some(other.clone()));
            Binding::new("horizon:private_slot", Some(&source), [5, 80, 7])
                .unwrap()
                .apply(&mut stack);
            let saved = item_to_nbt(&wire_copy(stack));
            let mut stack = item_from_nbt(&saved).unwrap();
            let pos = [5, wire_y, 7];
            let data = stack.data().unwrap();
            let target = data.other(TRACKER).unwrap().get("target").unwrap();
            assert_eq!(
                target.get("dimension"),
                Some(&Tag::String(OVERWORLD.into()))
            );
            assert_eq!(target.get("pos"), Some(&Tag::IntArray(pos.to_vec())));
            assert_eq!(
                local_y(&stack, pos, Projection::uncached(&receiver)),
                Some(-48)
            );
            let model = horizon_client::item_render::stack_view_shared(&stack);
            let custom = model.patch.get(CUSTOM).and_then(Option::as_ref);
            let public = GlobalPos {
                dimension: OVERWORLD.into(),
                pos,
            };
            assert_eq!(
                render_target(
                    public,
                    custom,
                    Some(Projection::uncached(&receiver)),
                    OVERWORLD
                )
                .unwrap()
                .pos,
                [5, -48, 7]
            );
            // Rebinding the transferred item in another dimension removes
            // only our metadata, including when another mod supplied data.
            Binding::new("minecraft:the_nether", None, [1, 30, 2])
                .unwrap()
                .apply(&mut stack);
            assert_eq!(stack.data().unwrap().other(CUSTOM), Some(&other));
            assert!(!has_address(&stack));
        }
    }

    #[test]
    fn maxless_cached_lodestone_keeps_horizontal_bearing_outside_its_window() {
        let wide = BigInt::from(1u8) << (8 * MAX_BYTES + 64);
        for (origin, wire_y, distant_y) in
            [(wide.clone(), 2047, i32::MIN), (-wide, -2048, i32::MAX)]
        {
            let shifted = &origin + 65536i32;
            let cache = std::sync::OnceLock::new();
            let shifted_cache = std::sync::OnceLock::new();
            let frame = Projection::cached(&origin, &cache);
            let shifted_frame = Projection::cached(&shifted, &shifted_cache);

            let mut compass = ItemStack::new("minecraft:compass", 1);
            Binding::new(OVERWORLD, Some(&origin), [5, -16, 7])
                .unwrap()
                .apply(&mut compass);
            let public = GlobalPos {
                dimension: OVERWORLD.into(),
                pos: [5, wire_y, 7],
            };
            let model = horizon_client::item_render::stack_view_shared(&compass);
            let custom = model.patch.get(CUSTOM).and_then(Option::as_ref);
            assert_eq!(local_y(&compass, public.pos, frame), Some(-16));
            assert_eq!(local_y(&compass, public.pos, shifted_frame), None);
            assert_eq!(
                render_target(public.clone(), custom, Some(frame), OVERWORLD)
                    .unwrap()
                    .pos,
                [5, -16, 7]
            );
            assert_eq!(
                render_target(public, custom, Some(shifted_frame), OVERWORLD)
                    .unwrap()
                    .pos,
                [5, i32::MAX, 7]
            );

            let mut ground = ItemStack::new("minecraft:compass", 1);
            Binding::new(OVERWORLD, Some(&BigInt::ZERO), [5, 80, 7])
                .unwrap()
                .apply(&mut ground);
            let public = GlobalPos {
                dimension: OVERWORLD.into(),
                pos: [5, 80, 7],
            };
            let model = horizon_client::item_render::stack_view_shared(&ground);
            let custom = model.patch.get(CUSTOM).and_then(Option::as_ref);
            assert_eq!(local_y(&ground, public.pos, frame), None);
            assert_eq!(
                render_target(public, custom, Some(frame), OVERWORLD)
                    .unwrap()
                    .pos,
                [5, distant_y, 7]
            );
        }
    }

    #[test]
    fn binding_in_another_window_makes_the_same_item() {
        let mut a = ItemStack::new("minecraft:compass", 1);
        let mut b = a.clone();
        let base = BigInt::from(10u8).pow(8192);
        Binding::new(OVERWORLD, Some(&(&base - 128)), [1, 224, 2])
            .unwrap()
            .apply(&mut a);
        Binding::new("horizon:private_slot", Some(&base), [1, 96, 2])
            .unwrap()
            .apply(&mut b);
        assert_eq!(
            a.data().unwrap().other(TRACKER),
            b.data().unwrap().other(TRACKER)
        );
        assert_eq!(
            a.data().unwrap().other(CUSTOM),
            b.data().unwrap().other(CUSTOM)
        );
        assert_eq!(
            local_y(&a, [1, 2047, 2], Projection::uncached(&base)),
            Some(96)
        );
        // The absence of a custom component is restored, as is an explicitly empty one.
        remove_address(&mut a);
        assert!(a.data().unwrap().other(CUSTOM).is_none());
        let empty = Tag::Compound(Default::default());
        a.data_mut().set_other(CUSTOM, Some(empty.clone()));
        Binding::new(OVERWORLD, Some(&base), [1, 96, 2])
            .unwrap()
            .apply(&mut a);
        remove_address(&mut a);
        assert_eq!(a.data().unwrap().other(CUSTOM), Some(&empty));
    }

    #[test]
    fn stale_or_oversized_lodestone_metadata_cannot_name_another_block() {
        let mut stack = ItemStack::new("minecraft:compass", 1);
        let origin = BigInt::from(256);
        Binding::new(OVERWORLD, Some(&origin), [5, 80, 7])
            .unwrap()
            .apply(&mut stack);
        assert_eq!(
            local_y(&stack, [5, 336, 8], Projection::uncached(&origin)),
            None
        );
        let tag = Tag::compound([
            ("pos", Tag::IntArray(vec![5, 336, 7])),
            ("y", Tag::ByteArray(vec![0; MAX_BYTES + 1])),
        ]);
        set_address(&mut stack, Some(tag));
        assert_eq!(
            local_y(&stack, [5, 336, 7], Projection::uncached(&origin)),
            None
        );
        let public = GlobalPos {
            dimension: OVERWORLD.into(),
            pos: [5, 336, 7],
        };
        let custom =
            horizon_client::item_render::tag_json(stack.data().unwrap().other(CUSTOM).unwrap());
        assert_eq!(
            render_target(
                public,
                Some(&custom),
                Some(Projection::uncached(&origin)),
                OVERWORLD
            ),
            None
        );
        assert!(
            Binding::new(
                OVERWORLD,
                Some(&(BigInt::from(1) << (8 * ADDRESS_BYTES))),
                [0; 3]
            )
            .is_none()
        );
        let here = BigInt::from(1u8) << (8 * MAX_BYTES);
        Binding::new(OVERWORLD, Some(&here), [5, 128, 7])
            .unwrap()
            .apply(&mut stack);
        assert_eq!(
            local_y(&stack, [5, 2047, 7], Projection::uncached(&here)),
            Some(128)
        );
        assert!(local_y(&stack, [5, 2047, 7], Projection::uncached(&(&here + 65536))).is_none());
        let tag = address(&stack).unwrap();
        assert!(tag.get("y").is_none());
        assert!(matches!(tag.get("ref"),Some(Tag::String(s)) if s.to_string_lossy().len() < 80));
    }

    #[test]
    fn binding_honors_the_wire_quota_and_explicit_component_removals() {
        let mut stack = ItemStack::new("minecraft:compass", 1);
        let empty = Tag::Compound(Default::default());
        stack
            .data_mut()
            .set_other(REMOVED_CUSTOM, Some(empty.clone()));
        stack
            .data_mut()
            .set_other("!minecraft:lodestone_tracker", Some(empty.clone()));
        let bind = Binding::new(OVERWORLD, Some(&BigInt::ZERO), [9, 80, 9]).unwrap();
        assert!(bind.apply(&mut stack));
        assert!(stack.data().unwrap().other(REMOVED_CUSTOM).is_none());
        assert!(
            stack
                .data()
                .unwrap()
                .other("!minecraft:lodestone_tracker")
                .is_none()
        );
        remove_address(&mut stack);
        assert_eq!(stack.data().unwrap().other(REMOVED_CUSTOM), Some(&empty));

        let mut large = ItemStack::new("minecraft:compass", 1);
        let custom = Tag::compound([(
            "existing",
            Tag::ByteArray(vec![0; horizon_protocol::buf::NBT_QUOTA - 1024]),
        )]);
        assert!(horizon_protocol::buf::check_network_nbt(&custom).is_ok());
        large.data_mut().set_other(CUSTOM, Some(custom.clone()));
        let wide = BigInt::from(1u8) << 16384usize;
        assert!(
            !Binding::new(OVERWORLD, Some(&wide), [9, 80, 9])
                .unwrap()
                .apply(&mut large)
        );
        assert_eq!(large.data().unwrap().other(CUSTOM), Some(&custom));
        assert!(large.data().unwrap().other(TRACKER).is_none());
    }

    #[test]
    fn legacy_unmarked_positions_wait_for_a_rebind_in_rolling_worlds() {
        let public = GlobalPos {
            dimension: OVERWORLD.into(),
            pos: [1, 80, 2],
        };
        let slot = GlobalPos {
            dimension: "horizon:private_slot".into(),
            pos: public.pos,
        };
        assert_eq!(
            render_target(public.clone(), None, None, OVERWORLD),
            Some(public.clone())
        );
        assert_eq!(
            render_target(
                public,
                None,
                Some(Projection::uncached(&128.into())),
                OVERWORLD
            ),
            None
        );
        let dimension = slot.dimension.clone();
        assert_eq!(
            render_target(
                slot,
                None,
                Some(Projection::uncached(&128.into())),
                &dimension
            ),
            None
        );
    }
}
