//! An unchanged entity should not force a WAL sync just because a different
//! local slot now covers its physical section.
use super::*;

const KEY: Coord = (0, 0);

fn column(entities: Vec<Tag>) -> NamedTag {
    root([
        ("Position", Tag::IntArray(vec![0, 0])),
        ("Entities", Tag::List(entities)),
    ])
}

fn fragment(slot: usize, root: NamedTag) -> NamedTag {
    let mut parts = slabs::split("entities", KEY, root).unwrap();
    let part = parts[slot].take().unwrap();
    assert!(parts.iter().all(Option::is_none));
    part
}

fn boat(y: f64, item: i32) -> NamedTag {
    let rider = Tag::compound([
        ("Pos", vector(y + 1.5)),
        ("Motion", vector(-0.25)),
        ("home_pos", Tag::IntArray(vec![1, y.floor() as i32 + 3, 2])),
        ("Items", Tag::List(vec![Tag::Int(item)])),
    ]);
    column(vec![Tag::compound([
        ("Pos", vector(y)),
        ("UUID", Tag::IntArray(vec![11, 22, 33, 44])),
        ("Passengers", Tag::List(vec![rider])),
    ])])
}

fn changes(store: &Store, root: &NamedTag) -> u64 {
    let count = || store.writer.lock().unwrap().total_changes();
    let before = count();
    store
        .write("entities", &[(KEY, BackendRecord::Tag(root))])
        .unwrap();
    count() - before
}

#[test]
fn resting_entities_do_not_rewrite_their_page_when_the_frame_moves() {
    let dir = create();
    let origin = BigInt::from(1) << 2000usize;
    let world = open(&dir, origin.clone());
    let original = boat(79.875, 1);
    assert_eq!(changes(&world, &original), 1);
    // At +64 the writer is already using the canonical source slot.
    for offset in [128, 64, 0, 256, 16, -128, 0] {
        let view = open(&dir, &origin + offset);
        let saved = read(&view, "entities");
        assert_eq!(saved, boat(79.875 - f64::from(offset), 1));
        assert_eq!(changes(&view, &saved), 0, "offset {offset}");
    }
    // The rider changed its inventory without moving.
    let high = open(&dir, &origin + 128);
    assert_eq!(changes(&high, &boat(-48.125, 2)), 1);
    assert_eq!(read(&open(&dir, origin), "entities"), boat(79.875, 2));
}

#[test]
fn an_offset_writers_entity_update_and_delete_preserve_its_neighbor() {
    let dir = create();
    // Two owners meet at Y 80 inside the page [64, 192).
    let below = open(&dir, -368);
    let above = open(&dir, 272);
    let edge = column(vec![Tag::compound([("Pos", vector(447.5))])]);
    assert_eq!(changes(&below, &edge), 1);
    assert_eq!(changes(&above, &boat(-176.125, 1)), 1);
    let pages: u32 = above
        .writer
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM slabs WHERE kind='entities'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pages, 1);
    assert_eq!(changes(&below, &edge), 0);
    assert_eq!(changes(&above, &boat(-176.125, 1)), 0);
    assert_eq!(changes(&above, &boat(-176.125, 2)), 1);
    assert_eq!(read(&below, "entities"), edge);
    above
        .write("entities", &[(KEY, BackendRecord::Delete)])
        .unwrap();
    assert!(
        open(&dir, 272)
            .read_tag("entities", 0, 0)
            .unwrap()
            .is_none()
    );
    assert_eq!(read(&open(&dir, -368), "entities"), edge);
}

#[test]
fn exact_storage_keeps_clamped_and_inexact_coordinates_in_the_original_frame() {
    let dir = create();
    let original = open(&dir, 0);
    let child = |y| Tag::compound([("Pos", vector(y))]);
    let spawner = Tag::compound([
        ("id", Tag::String("minecraft:spawner_minecart".into())),
        ("Pos", vector(64.25)),
        (
            "SpawnData",
            Tag::compound([(
                "entity",
                Tag::compound([(
                    "Pos",
                    Tag::List(vec![Tag::Int(3), Tag::Int(5), Tag::Int(7)]),
                )]),
            )]),
        ),
    ]);
    let entries = column(vec![
        child(-192.5),
        child(-f64::MIN_POSITIVE),
        child(448.5),
        Tag::compound([
            ("Pos", vector(112.5)),
            ("Passengers", Tag::List(vec![child(1.0f64.next_down())])),
        ]),
        Tag::compound([
            ("Pos", vector(144.5)),
            ("current_explosion_impact_pos", vector(0.25f64.next_down())),
        ]),
        Tag::compound([
            ("Pos", vector(-48.0)),
            ("home_pos", Tag::IntArray(vec![0, i32::MAX, 0])),
        ]),
        spawner,
    ]);
    assert!(changes(&original, &entries) > 0);
    assert_eq!(read(&open(&dir, 0), "entities"), entries);
    assert_eq!(changes(&original, &entries), 0);
}

#[test]
fn a_signed_zero_in_a_passenger_does_not_get_reencoded() {
    let tag = column(vec![Tag::compound([
        ("Pos", vector(112.5)),
        (
            "Passengers",
            Tag::List(vec![Tag::compound([("Pos", vector(-0.0))])]),
        ),
    ])]);
    // Compare before serialization. Horizon's NBT reader folds -0.0 to 0.0.
    let slot = ((112 - BOTTOM) / HEIGHT) as usize;
    assert!(slabs::normalized_entities(slot, &fragment(slot, tag)).is_none());
}

#[test]
fn normalized_positions_match_a_single_translation_to_each_possible_view() {
    for source in 0..COUNT {
        let low = f64::from(BOTTOM + HEIGHT * source as i32);
        for y in [
            low,
            low.next_up(),
            low + 1.375,
            (low + f64::from(HEIGHT)).next_down(),
        ] {
            let raw = fragment(source, column(vec![Tag::compound([("Pos", vector(y))])]));
            let Some((stored, rebased)) = slabs::normalized_entities(source, &raw) else {
                // The zero slot already has its final representation. The
                // smallest negative fractions need their original exponent.
                assert!(low == 0.0 || y == 0.0_f64.next_down(), "missed {y}");
                continue;
            };
            for dest in 0..COUNT {
                let mut actual = items(rebased.tag.get("Entities").unwrap(), "values")[0].clone();
                if stored != dest {
                    slabs::shift_entity(&mut actual, (dest as i32 - stored as i32) * HEIGHT)
                        .unwrap();
                }
                let expected =
                    crate::maxless::translated_y(y, (dest as i32 - source as i32) * HEIGHT);
                assert_eq!(
                    actual.get("Pos"),
                    Some(&vector(expected)),
                    "{source} => {dest}, y={y}"
                );
            }
        }
    }
}

#[test]
fn older_reader_specific_anchors_keep_the_writer_slot() {
    let y = 64;
    let source = ((y - BOTTOM) / HEIGHT) as usize;
    let lead = crate::mobs::leash::Pending::Framed([7, 8, 9, 10], 65).to_nbt();
    let event = Tag::compound([("pos", vector(69.25))]);
    for anchor in [
        ("leash", lead),
        ("listener", Tag::compound([("event", event)])),
    ] {
        let rider = Tag::compound([
            ("id", Tag::String("minecraft:allay".into())),
            ("Pos", vector(64.5)),
            anchor,
        ]);
        let body = Tag::compound([
            ("Pos", vector(64.0)),
            ("Passengers", Tag::List(vec![rider])),
        ]);
        let part = fragment(source, column(vec![body]));
        assert!(slabs::normalized_entities(source, &part).is_none());
    }
}

#[test]
fn entity_order_across_sections_survives_a_rewrite() {
    let dir = create();
    let entity = |y: f64| Tag::compound([("Pos", vector(y))]);
    let first = open(&dir, 0);
    let second = open(&dir, 128);
    let authored = column(vec![entity(99.5), entity(67.75), entity(98.25)]);
    assert_eq!(changes(&first, &authored), 1);
    let moved = read(&second, "entities");
    assert_eq!(
        moved,
        column(vec![entity(-28.5), entity(-60.25), entity(-29.75)])
    );
    assert_eq!(changes(&second, &moved), 0);
    let reordered = column(vec![entity(-60.25), entity(-28.5), entity(-29.75)]);
    assert_eq!(changes(&second, &reordered), 1);
    assert_eq!(
        read(&first, "entities"),
        column(vec![entity(67.75), entity(99.5), entity(98.25)])
    );
}
