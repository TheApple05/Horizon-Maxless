use super::*;
use horizon_core::nbt::{Compound, Tag};
use horizon_world::DATA_VERSION;
use tempfile::TempDir;

mod normalized_entities;

fn create() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    dir
}

fn open(dir: &TempDir, origin: impl Into<BigInt>) -> Store {
    Store::with_generator(dir.path(), origin.into(), empty_column).unwrap()
}

#[test]
fn maxless_block_events_wait_for_their_exact_sections_and_preserve_order_across_pages() {
    use horizon_core::position::BlockPos;
    use horizon_world::level::{BlockEventData, BlockId, Ticks};
    let dir = create();
    let anchor = (BigInt::from(1) << 65_536usize) - 128i32;
    let event = |y| BlockEventData {
        pos: BlockPos::new(8, y, -4),
        block: BlockId(19),
        param_a: 1,
        param_b: 5,
        note_override: Some((1, 7)),
    };
    let mut pending = BlockEvents::default();
    let mut ticks = Ticks::new(0);
    for y in [447, -177, 272, -178, 0, -176, -192] {
        assert!(ticks.queue_block_event(event(y)));
    }
    pending.park(&open(&dir, anchor.clone()), &mut ticks);
    assert!(ticks.block_events.is_empty());
    // A matching low word or the opposite sign is insufficient.
    for origin in [-&anchor, &anchor + 65_536] {
        pending.resume(&open(&dir, origin), &mut ticks, |_| true);
        assert!(ticks.block_events.is_empty());
    }
    let upper = open(&dir, &anchor + 16);
    ticks.queue_block_event(event(256));
    ticks.queue_block_event(event(40));
    // Another frozen retirement, including one duplicate and one new event.
    pending.park(&upper, &mut ticks);
    ticks.queue_block_event(event(-16));
    ticks.queue_block_event(event(43));
    pending.resume(&upper, &mut ticks, |_| true);
    assert_eq!(
        ticks.block_events.iter().copied().collect::<Vec<_>>(),
        [431, 256, -16, -192, 40, 43].map(event)
    );
    // The lower writer takes the rest of the shared physical page.
    let mut lower = Ticks::new(0);
    pending.resume(&open(&dir, &anchor - 624), &mut lower, |_| true);
    assert_eq!(
        lower.block_events.iter().copied().collect::<Vec<_>>(),
        [447, 446, 432].map(event)
    );
    pending.resume(&upper, &mut lower, |_| true);
    assert_eq!(lower.block_events.len(), 3);
    for y in [447, 446, 432] {
        assert_eq!(lower.pop_block_event(), Some(event(y)));
    }
    assert!(lower.queue_block_event(event(447)));
    assert!(pending.is_empty());

    // Two adjacent events initially owned by one writer. The first is
    // visible alone for a tick but its horizontal ticket is still missing.
    let home = open(&dir, anchor.clone());
    let edge = open(&dir, &anchor + 128);
    let mut same = Ticks::new(0);
    same.queue_block_event(event(-64));
    same.queue_block_event(event(-65));
    pending.park(&home, &mut same);
    pending.resume(&edge, &mut same, |e| {
        assert_eq!(e.pos.y, -192);
        false
    });
    assert!(same.block_events.is_empty());
    pending.park(&edge, &mut same);
    pending.resume(&home, &mut same, |_| true);
    assert_eq!(
        same.block_events.iter().copied().collect::<Vec<_>>(),
        [event(-64), event(-65)]
    );
    assert!(pending.is_empty());
}

fn root(entries: impl IntoIterator<Item = (&'static str, Tag)>) -> NamedTag {
    NamedTag {
        name: "".into(),
        tag: Tag::compound(std::iter::once(("DataVersion", Tag::Int(DATA_VERSION))).chain(entries)),
    }
}

fn named(id: &str) -> Tag {
    Tag::String(id.into())
}

fn put(record: &mut NamedTag, key: &str, tag: Tag) {
    let Tag::Compound(fields) = &mut record.tag else {
        panic!()
    };
    fields.insert(key.into(), tag);
}

fn column(x: i32, z: i32) -> NamedTag {
    let uniform = |id| Tag::compound([("palette", Tag::List(vec![named(id)]))]);
    let sections = (-12..28)
        .map(|sy| {
            Tag::compound([
                ("Y", Tag::Byte(sy)),
                ("block_states", uniform("minecraft:stone")),
                ("biomes", uniform("minecraft:plains")),
                ("SkyLight", Tag::ByteArray(vec![255; 2048])),
            ])
        })
        .collect();
    root([
        ("xPos", Tag::Int(x)),
        ("zPos", Tag::Int(z)),
        ("yPos", Tag::Int(-12)),
        ("Status", named("minecraft:full")),
        (
            "structures",
            Tag::compound([("starts", Tag::Compound(Compound::new()))]),
        ),
        ("sections", Tag::List(sections)),
        ("isLightOn", Tag::Byte(1)),
        (
            "Heightmaps",
            Tag::compound([("WORLD_SURFACE", Tag::LongArray(vec![123]))]),
        ),
    ])
}

fn read(store: &Store, folder: &str) -> NamedTag {
    store.read_tag(folder, 0, 0).unwrap().unwrap()
}

fn items<'a>(tag: &'a Tag, field: &str) -> &'a [Tag] {
    let Some(Tag::List(values)) = tag.get(field) else {
        panic!("missing list {field}")
    };
    values
}

fn edit(y: i32) -> Tag {
    Tag::compound([
        ("x", Tag::Int(3)),
        ("y", Tag::Int(y)),
        ("z", Tag::Int(5)),
        ("i", named("minecraft:stone")),
        ("t", Tag::Int(41)),
        ("p", Tag::Int(-1)),
    ])
}

#[test]
fn a_v6_writer_upgrades_once_and_keeps_its_original_page_checksums() {
    let dir = create();
    open(&dir, 0)
        .write("region", &[((0, 0), BackendRecord::Tag(&column(0, 0)))])
        .unwrap();
    let db = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    db.execute_batch("DROP INDEX returns_by_digest; ALTER TABLE prefixes DROP COLUMN digest; PRAGMA user_version=6;").unwrap();
    let pages = || {
        db.prepare("SELECT payload FROM slabs ORDER BY bottom")
            .unwrap()
            .query_map([], |r| r.get::<_, Vec<u8>>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let data = pages();
    assert!(!data.is_empty());
    let version = || {
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap()
    };
    Store::verify_world(dir.path(), 0, &test_window(BigInt::ZERO)).unwrap();
    assert!(Store::verify_world(dir.path(), 1, &test_window(BigInt::ZERO)).is_err());
    assert_eq!(version(), 6);
    for _ in 0..2 {
        assert!(open(&dir, 0).read_tag("region", 0, 0).unwrap().is_some());
        assert_eq!(version(), FORMAT);
        assert_eq!(pages(), data);
    }
}

fn downgrade_with_old_padding(dir: &TempDir) -> (Connection, [BigInt; 2]) {
    let h = BigInt::from(1u8) << (4090 * 8 - 1usize);
    let exterior = [h.clone(), -&h - 64i32];
    let db = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    // One address is the last physical page before the lower limit.
    // The other belongs to a probe above the last legal v6 block.
    for origin in [&h + 192i32, -&h + 192i32] {
        drop(open(dir, origin));
    }
    db.execute_batch("DROP INDEX returns_by_digest; ALTER TABLE prefixes DROP COLUMN digest; PRAGMA user_version=6;").unwrap();
    let n: i64 = db
        .query_row(
            "SELECT count(*) FROM prefixes WHERE length(prefix)=4089",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(n, 2);
    (db, exterior)
}

#[test]
fn maxless_v6_padding_gets_valid_returns_before_crossing_both_limits() {
    use crate::maxless::compact::Prefix;
    for old_v7 in [false, true] {
        let dir = create();
        let (db, exterior) = downgrade_with_old_padding(&dir);
        if old_v7 {
            db.execute_batch(ADD_LOOKUP).unwrap();
            db.pragma_update(None, "user_version", FORMAT).unwrap();
        }
        let first = BigInt::ZERO;
        Store::verify_world(dir.path(), 0, &test_window(first.clone())).unwrap();
        let store = open(&dir, first);
        for y in &exterior {
            let token = Prefix::for_block(y).unwrap();
            assert_eq!(&store.return_block(&token).unwrap(), y);
            drop(open(&dir, y.clone()));
        }
        let n: i64 = db
            .query_row(
                "SELECT count(*) FROM prefixes WHERE digest IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(n, 2);
    }
}

#[test]
fn maxless_corrupt_v6_prefixes_cannot_advance_the_schema() {
    let dir = create();
    let (db, exterior) = downgrade_with_old_padding(&dir);
    let padding = (&exterior[1] >> 16usize).to_signed_bytes_be();
    let inside = ((&exterior[1] + 64i32) >> 16usize).to_signed_bytes_be();
    for key in [padding, inside] {
        assert_eq!(
            db.execute(
                "UPDATE prefixes SET crc=(crc+1)%4294967296 WHERE prefix=?1",
                [&key]
            )
            .unwrap(),
            1
        );
        assert!(Store::with_generator(dir.path(), BigInt::ZERO, empty_column).is_err());
        let version: i32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 6);
        assert!(db.prepare("SELECT digest FROM prefixes").is_err());
        let indexes: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name='returns_by_digest'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(indexes, 0);
        db.execute(
            "UPDATE prefixes SET crc=(crc+4294967295)%4294967296 WHERE prefix=?1",
            [&key],
        )
        .unwrap();
    }
}

#[test]
fn maxless_short_prefix_promotion_preserves_raw_ids_and_rolls_back_failed_writes() {
    use crate::maxless::compact::Prefix;
    let dir = create();
    let db = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    let version = || {
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap()
    };
    let first: BigInt = (BigInt::from(1u8) << 40_000usize) + 512i32;
    let original = Prefix::for_block(&first).unwrap();
    let raw = (&first >> 16usize).to_signed_bytes_be();
    let mut crc = crc32fast::Hasher::new();
    crc.update(&1i64.to_be_bytes());
    crc.update(&raw);
    db.execute(
        "INSERT INTO prefixes(id,prefix,crc,digest) VALUES(1,?1,?2,?3)",
        params![raw, crc.finalize(), original.digest],
    )
    .unwrap();
    // Existing raw addresses must be found before attempting any insertion.
    db.execute_batch(
        "CREATE TRIGGER no_new BEFORE INSERT ON prefixes BEGIN
        SELECT RAISE(ABORT, 'hold registration'); END;",
    )
    .unwrap();
    let store = open(&dir, first.clone());
    store
        .write("region", &[((0, 0), BackendRecord::Tag(&column(0, 0)))])
        .unwrap();
    let second = -&first;
    assert!(Store::with_generator(dir.path(), second.clone(), empty_column).is_err());
    assert_eq!(version(), FORMAT);
    assert_eq!(store.return_block(&original).unwrap(), first);
    db.execute_batch("DROP TRIGGER no_new").unwrap();
    let other = open(&dir, second.clone());
    assert_eq!(version(), SPARSE_FORMAT);
    let address = Prefix::for_block(&second).unwrap();
    assert_eq!(store.return_block(&address).unwrap(), second);
    assert_eq!(other.return_block(&original).unwrap(), first);
    let lengths = db
        .prepare("SELECT id, length(prefix) FROM prefixes ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(lengths, vec![(1, raw.len() as i64), (2, 4)]);
    assert!(
        open(&dir, first.clone())
            .read_tag("region", 0, 0)
            .unwrap()
            .is_some()
    );

    // The exact physical key was altered but the original digest remains.
    // A read-only lookup cannot treat the missing key as unexplored land.
    db.execute("UPDATE prefixes SET prefix=X'008000' WHERE id=2", [])
        .unwrap();
    assert!(address::reader(&db, &second)(0).is_err());
    assert!(store.return_block(&address).is_err());
    assert!(Store::with_generator(dir.path(), second, empty_column).is_err());
    assert_eq!(version(), SPARSE_FORMAT);
}

#[test]
fn compact_returns_cover_both_sides_of_a_page_and_fail_closed_on_corruption() {
    use crate::maxless::compact::Prefix;
    let h = BigInt::from(1u8) << 110000usize;
    let dir = create();
    for origin in [&h - 416_i32, -&h - 416_i32, h.clone(), -h] {
        let store = open(&dir, origin.clone());
        for dy in [BOTTOM, -1, 0, 400, TOP - 1] {
            let y = &origin + dy;
            let token = Prefix::for_block(&y).unwrap();
            let (address, part) = Prefix::parse(&format!("{token}.125")).unwrap();
            assert_eq!(part, 0.125);
            assert_eq!(store.return_block(&address).unwrap(), y);
            let mut wrong = address;
            wrong.digest[7] ^= 1;
            assert!(store.return_block(&wrong).is_err());
        }
    }
    let y = BigInt::from(1u8) << 110000usize;
    let token = Prefix::for_block(&y).unwrap();
    let store = open(&dir, 0);
    assert_eq!(store.return_block(&token).unwrap(), y);
    let other = create();
    assert!(open(&other, 0).return_block(&token).is_err());
    let db = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    db.execute(
        "UPDATE prefixes SET crc=(crc+1)%4294967296 WHERE digest=?1",
        [token.digest],
    )
    .unwrap();
    assert!(store.return_block(&token).is_err());
}

#[test]
fn loading_requires_the_original_database_and_supported_format() {
    let dir = tempfile::tempdir().unwrap();
    let attempt = || Store::with_generator(dir.path(), BigInt::ZERO, empty_column);
    assert!(attempt().is_err());
    assert!(!dir.path().join("maxless/terrain.sqlite3").exists());
    create_test_store(dir.path()).unwrap();
    assert!(create_test_store(dir.path()).is_err());
    assert!(Store::with_generator(dir.path(), 1.into(), empty_column).is_err());
    let db = connect(&dir.path().join("maxless/terrain.sqlite3")).unwrap();
    let version = || {
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap()
    };
    assert_eq!(version(), FORMAT);
    db.execute_batch("PRAGMA user_version = 2").unwrap();
    db.execute_batch("INSERT INTO slabs VALUES ('entities',x'40',0,0,x'012345')")
        .unwrap();
    assert!(attempt().is_err());
    assert!(Store::verify_world(dir.path(), 0, &test_window(BigInt::ZERO)).is_err());
    assert!(create_test_store(dir.path()).is_err());
    assert_eq!(version(), 2);
    let original: Vec<u8> = db
        .query_row("SELECT payload FROM slabs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(original, [0x01, 0x23, 0x45]);
    db.execute_batch("PRAGMA user_version = 1").unwrap();
    assert!(attempt().is_err());
}

#[test]
fn world_identity_rejects_recipe_and_seed_changes_but_allows_travel_and_new_spawns() {
    let dir = tempfile::tempdir().unwrap();
    let mut frame = test_window(BigInt::ZERO);
    frame.settings.floor = Some(-(BigInt::from(1) << 299usize));
    frame.settings.ceiling = Some(BigInt::from(1) << 331usize);
    Store::create(dir.path(), i64::MIN, &frame).unwrap();
    frame.origin = BigInt::from(1) << 201usize;
    frame.spawn_origin = (-128).into();
    let saved = Window::from_tag(&frame.to_tag()).unwrap();
    Store::verify_world(dir.path(), i64::MIN, &saved).unwrap();
    assert!(Store::verify_world(dir.path(), 0, &saved).is_err());
    let mut changed = saved.clone();
    changed.settings.spacing = 512;
    assert!(Store::verify_world(dir.path(), i64::MIN, &changed).is_err());
    changed = saved.clone();
    changed.settings.structures = false;
    assert!(Store::verify_world(dir.path(), i64::MIN, &changed).is_err());
    changed = saved.clone();
    changed.settings.floor = None;
    assert!(Store::verify_world(dir.path(), i64::MIN, &changed).is_err());
    changed = saved.clone();
    changed.settings.ceiling = None;
    assert!(Store::verify_world(dir.path(), i64::MIN, &changed).is_err());
    Store::verify_world(dir.path(), i64::MIN, &saved).unwrap();
}

#[test]
fn substituting_another_database_with_the_same_seed_is_rejected_before_writing() {
    let first = create();
    let second = tempfile::tempdir().unwrap();
    let mut other = test_window(BigInt::ZERO);
    other.world_id[11] ^= 0x80;
    Store::create(second.path(), 0, &other).unwrap();
    let database = |dir: &TempDir| dir.path().join(DIRECTORY).join(FILE);
    fs::copy(database(&second), database(&first)).unwrap();
    assert!(Store::with_generator(first.path(), 0.into(), empty_column).is_err());
    Store::verify_world(first.path(), 0, &other).unwrap();
}

#[test]
fn missing_or_corrupt_identity_is_never_reinitialized() {
    let dir = create();
    let frame = test_window(0.into());
    let db = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    db.execute("UPDATE world SET identity=zeroblob(16)", [])
        .unwrap();
    assert!(Store::verify_world(dir.path(), 0, &frame).is_err());
    db.execute("DELETE FROM world", []).unwrap();
    assert!(Store::with_generator(dir.path(), 0.into(), empty_column).is_err());
    assert!(Store::create(dir.path(), 0, &frame).is_err());
    let count: i64 = db
        .query_row("SELECT count(*) FROM world", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn reopened_window_keeps_tick_order_and_postprocessing_but_invalidates_light_and_height() {
    let dir = create();
    let mut terrain = column(0, 0);
    put(
        &mut terrain,
        "block_ticks",
        Tag::List(vec![edit(447), edit(-64), edit(-65), edit(191)]),
    );
    put(&mut terrain, "fluid_ticks", Tag::List(vec![edit(320)]));
    let mut marks = vec![Tag::List(Vec::new()); 40];
    marks[8] = Tag::List(vec![Tag::Short(0x152)]);
    put(&mut terrain, "PostProcessing", Tag::List(marks));
    put(
        &mut terrain,
        "block_entities",
        Tag::List(vec![Tag::compound([
            ("id", named("minecraft:chest")),
            ("x", Tag::Int(3)),
            ("y", Tag::Int(66)),
            ("z", Tag::Int(5)),
            (
                "Items",
                Tag::List(vec![Tag::compound([
                    ("id", named("minecraft:apple")),
                    ("count", Tag::Int(7)),
                ])]),
            ),
        ])]),
    );
    open(&dir, 0)
        .write("region", &[((0, 0), BackendRecord::Tag(&terrain))])
        .unwrap();
    let same = read(&open(&dir, 0), "region");
    assert_eq!(
        items(&same.tag, "block_ticks"),
        items(&terrain.tag, "block_ticks")
    );
    assert_eq!(
        items(&same.tag, "block_entities"),
        items(&terrain.tag, "block_entities")
    );
    assert_eq!(same.tag.get("isLightOn"), Some(&Tag::Byte(0)));
    assert_eq!(same.tag.get("Heightmaps"), None);
    assert!(
        items(&same.tag, "sections")
            .iter()
            .all(|s| s.get("SkyLight").is_none())
    );
    let shifted = read(&open(&dir, 128), "region");
    assert_eq!(
        items(&shifted.tag, "block_ticks"),
        &[edit(319), edit(-192), edit(63)]
    );
    assert_eq!(items(&shifted.tag, "fluid_ticks"), &[edit(192)]);
    let chest = &items(&shifted.tag, "block_entities")[0];
    assert_eq!(chest.get("y"), Some(&Tag::Int(-62)));
    assert_eq!(items(chest, "Items")[0].get("count"), Some(&Tag::Int(7)));
    assert_eq!(
        items(&shifted.tag, "PostProcessing")[0],
        Tag::List(vec![Tag::Short(0x152)])
    );
    assert_eq!(shifted.tag.get("isLightOn"), Some(&Tag::Byte(0)));
    assert_eq!(shifted.tag.get("Heightmaps"), None);
    assert!(
        items(&shifted.tag, "sections")
            .iter()
            .all(|s| s.get("SkyLight").is_none())
    );
}

#[test]
fn signed_keys_do_not_alias_and_only_this_windows_rows_are_listed() {
    let dir = create();
    let far: BigInt = (BigInt::from(1u8) << 420usize) + 128;
    let coords = [(-33, -32), (-32, -1), (-1, -1), (0, 0)];
    let top = open(&dir, far.clone());
    for &key in &coords {
        top.write(
            "region",
            &[(key, BackendRecord::Tag(&column(key.0, key.1)))],
        )
        .unwrap();
    }
    assert!(
        open(&dir, -&far)
            .saved_chunk_positions()
            .unwrap()
            .is_empty()
    );
    assert!(open(&dir, 128).saved_chunk_positions().unwrap().is_empty());
    let below = open(&dir, &far - 128);
    assert_eq!(below.saved_chunk_positions().unwrap(), coords);
    assert_eq!(below.region_chunks(-1, -1).unwrap(), [(-32, -1), (-1, -1)]);
    let lowest = read(&open(&dir, &far - 512), "region");
    assert_eq!(items(&lowest.tag, "sections").len(), 8);
    assert_eq!(
        items(&lowest.tag, "sections")[0].get("Y"),
        Some(&Tag::Byte(20))
    );
    assert!(
        open(&dir, &far - 640)
            .read_tag("region", 0, 0)
            .unwrap()
            .is_none()
    );
    below
        .write("region", &[((0, 0), BackendRecord::Delete)])
        .unwrap();
    assert!(below.read_tag("region", 0, 0).unwrap().is_none());
    let retained = read(&open(&dir, far), "region");
    assert_eq!(
        items(&retained.tag, "sections")[0].get("Y"),
        Some(&Tag::Byte(20))
    );
}

fn vector(y: f64) -> Tag {
    Tag::List(
        [0.5_f64, y, 0.75]
            .into_iter()
            .map(|v| Tag::Double(v.to_bits()))
            .collect(),
    )
}

#[test]
fn pending_vehicle_and_nested_riders_rejoin_at_their_absolute_heights() {
    let file = |vehicle, rider| {
        let chest_boat = Tag::compound([
            ("id", named("minecraft:oak_chest_boat")),
            ("Pos", vector(vehicle)),
            ("Motion", vector(-0.25)),
            (
                "Items",
                Tag::List(vec![Tag::compound([("count", Tag::Int(17))])]),
            ),
            (
                "Passengers",
                Tag::List(vec![Tag::compound([("Pos", vector(rider))])]),
            ),
        ]);
        Tag::compound([
            ("Pos", vector(77.25)),
            (
                "RootVehicle",
                Tag::compound([
                    ("Attach", Tag::IntArray(vec![2, 4, 6, 8])),
                    ("Entity", chest_boat),
                ]),
            ),
        ])
    };
    let old = -(BigInt::from(1) << 317usize);
    let new = &old + 128;
    let mut raw = file(76.625, 77.125);
    rebase_vehicle(&mut raw, &old, &new).unwrap();
    assert_eq!(raw, file(-51.375, -50.875));
    rebase_vehicle(&mut raw, &new, &old).unwrap();
    assert_eq!(raw, file(76.625, 77.125));
    let mut invalid = file(76.625, f64::NAN);
    let original = invalid.clone();
    assert!(rebase_vehicle(&mut invalid, &old, &new).is_err());
    assert_eq!(invalid, original);
}

#[test]
fn maxless_saved_riders_on_adjacent_sides_of_a_face_keep_separate_blocks() {
    let mut vehicle = Tag::compound([
        ("Pos", vector(32.0_f64.next_down())),
        ("Motion", vector(-0.125)),
        (
            "Passengers",
            Tag::List(vec![Tag::compound([("Pos", vector(32.0))])]),
        ),
    ]);
    slabs::shift_entity(&mut vehicle, 128).unwrap();
    assert_eq!(vehicle.get("Pos"), Some(&vector(160.0_f64.next_down())));
    assert_eq!(vehicle.get("Motion"), Some(&vector(-0.125)));
    let Some(Tag::List(riders)) = vehicle.get("Passengers") else {
        panic!()
    };
    assert_eq!(riders[0].get("Pos"), Some(&vector(160.0)));
}

#[test]
fn spawners_shift_explicit_world_positions_without_adding_one_to_default_templates() {
    let dir = create();
    let spawn = |pos: Option<f64>| {
        let mut fields = vec![("id", named("minecraft:zombie"))];
        if let Some(y) = pos {
            fields.push(("Pos", vector(y)));
        }
        Tag::compound([("entity", Tag::compound(fields))])
    };
    let templates = |y| {
        Tag::List(
            [Some(y), None]
                .map(|pos| Tag::compound([("data", spawn(pos)), ("weight", Tag::Int(1))]))
                .into(),
        )
    };
    let holders = |y| {
        let at = f64::from(y) + 0.25;
        let config = Tag::compound([("spawn_potentials", templates(at))]);
        vec![
            Tag::compound([
                ("id", named("minecraft:mob_spawner")),
                ("y", Tag::Int(y)),
                ("SpawnData", spawn(Some(at))),
                ("SpawnPotentials", templates(at)),
            ]),
            Tag::compound([
                ("id", named("minecraft:trial_spawner")),
                ("y", Tag::Int(y + 1)),
                ("spawn_data", spawn(Some(at))),
                ("normal_config", config.clone()),
                ("ominous_config", config),
            ]),
            Tag::compound([
                ("id", named("mod:custom")),
                ("y", Tag::Int(y + 2)),
                ("SpawnData", spawn(Some(72.25))),
            ]),
        ]
    };
    let mut terrain = column(0, 0);
    put(&mut terrain, "block_entities", Tag::List(holders(72)));
    open(&dir, 0)
        .write("region", &[((0, 0), BackendRecord::Tag(&terrain))])
        .unwrap();
    let shifted = read(&open(&dir, 128), "region");
    assert_eq!(items(&shifted.tag, "block_entities"), holders(-56));
}

#[test]
fn nested_sculk_and_bee_targets_follow_the_host_without_shifting_other_data() {
    let dir = create();
    let high = -(BigInt::from(1) << 439usize);
    let pos = |y| Tag::IntArray(vec![5, y, -3]);
    let listener = |y: i32| {
        let event = |y| {
            Tag::compound([
                ("pos", vector(y)),
                ("source", Tag::IntArray(vec![1, 2, 3, 4])),
                ("distance", Tag::Float(3.75f32.to_bits())),
            ])
        };
        Tag::compound([
            ("event", event(f64::from(y) + 1.25)),
            (
                "selector",
                Tag::compound([
                    ("event", event(f64::from(y) - 2.75)),
                    ("tick", Tag::Long(109)),
                ]),
            ),
        ])
    };
    let holders = |y| {
        let occupant = |id, flower| {
            Tag::compound([(
                "entity_data",
                Tag::compound([("id", named(id)), ("flower_pos", pos(flower))]),
            )])
        };
        vec![
            Tag::compound([
                ("id", named("minecraft:sculk_catalyst")),
                ("y", Tag::Int(y)),
                (
                    "cursors",
                    Tag::List(vec![
                        Tag::compound([("pos", pos(y - 2)), ("charge", Tag::Int(55))]),
                        Tag::compound([("pos", pos(y + 1)), ("charge", Tag::Int(8))]),
                    ]),
                ),
            ]),
            Tag::compound([
                ("id", named("minecraft:calibrated_sculk_sensor")),
                ("y", Tag::Int(y + 1)),
                ("listener", listener(y - 1)),
            ]),
            Tag::compound([
                ("id", named("minecraft:beehive")),
                ("y", Tag::Int(y + 2)),
                ("flower_pos", pos(y + 3)),
                (
                    "bees",
                    Tag::List(vec![
                        occupant("minecraft:bee", y - 1),
                        occupant("mod:other", 46),
                    ]),
                ),
            ]),
            Tag::compound([
                ("id", named("mod:custom")),
                ("y", Tag::Int(y + 3)),
                ("listener", listener(60)),
                (
                    "cursors",
                    Tag::List(vec![Tag::compound([("pos", pos(23))])]),
                ),
            ]),
        ]
    };
    let mut terrain = column(0, 0);
    put(&mut terrain, "block_entities", Tag::List(holders(77)));
    open(&dir, &high + 16)
        .write("region", &[((0, 0), BackendRecord::Tag(&terrain))])
        .unwrap();
    for (delta, expected) in [(144, -51), (-80, 173)] {
        let shifted = read(&open(&dir, &high + delta), "region");
        assert_eq!(items(&shifted.tag, "block_entities"), holders(expected));
    }
    for id in ["minecraft:allay", "minecraft:warden"] {
        let mut mob = Tag::compound([("id", named(id)), ("listener", listener(201))]);
        shift_entity(&mut mob, -128).unwrap();
        assert_eq!(mob.get("listener"), Some(&listener(73)));
    }
}

#[test]
fn trader_targets_and_brain_memories_only_move_with_their_own_dimension() {
    let dir = create();
    let place = |dim, y| {
        Tag::compound([
            ("dimension", named(dim)),
            ("pos", Tag::IntArray(vec![1, y, 3])),
        ])
    };
    let entities = |y| {
        let home = place("minecraft:overworld", y);
        let other = place("minecraft:the_nether", 72);
        let memories = Tag::compound([
            ("minecraft:home", Tag::compound([("value", home.clone())])),
            (
                "minecraft:sniffer_explored_positions",
                Tag::compound([("value", Tag::List(vec![home, other]))]),
            ),
        ]);
        let trader = Tag::compound([
            ("Pos", vector(f64::from(y))),
            ("wander_target", Tag::IntArray(vec![0, y + 1, 4])),
        ]);
        let sniffer = Tag::compound([
            ("Pos", vector(f64::from(y))),
            ("Brain", Tag::compound([("memories", memories)])),
        ]);
        root([
            ("Position", Tag::IntArray(vec![0, 0])),
            ("Entities", Tag::List(vec![trader, sniffer])),
        ])
    };
    let original = entities(72);
    open(&dir, 0)
        .write("entities", &[((0, 0), BackendRecord::Tag(&original))])
        .unwrap();
    let next = open(&dir, 128);
    let shifted = read(&next, "entities");
    assert_eq!(shifted, entities(-56));
    next.write("entities", &[((0, 0), BackendRecord::Tag(&shifted))])
        .unwrap();
    assert_eq!(read(&open(&dir, 0), "entities"), original);
}

#[test]
fn passenger_trees_follow_the_root_and_absolute_anchors_move_without_changing_velocity() {
    let dir = create();
    let rider = Tag::compound([
        ("Pos", vector(64.25)),
        ("Motion", vector(0.5)),
        ("home_pos", Tag::IntArray(vec![2, 83, -4])),
        ("leash", Tag::IntArray(vec![2, 77, 1])),
        ("UUID", Tag::IntArray(vec![1, 2, 3, 4])),
    ]);
    let boat = Tag::compound([
        ("Pos", vector(63.875)),
        (
            "leash",
            crate::mobs::leash::Pending::Framed([7, 8, 9, 10], 61).to_nbt(),
        ),
        ("Passengers", Tag::List(vec![rider])),
    ]);
    let entities = root([
        ("Position", Tag::IntArray(vec![0, 0])),
        ("Entities", Tag::List(vec![boat])),
    ]);
    open(&dir, -128)
        .write("entities", &[((0, 0), BackendRecord::Tag(&entities))])
        .unwrap();
    // The rider's head reaches the next window, but the boat's feet
    // remain just below its lower edge. The tree stays with the boat.
    assert!(
        open(&dir, 128)
            .read_tag("entities", 0, 0)
            .unwrap()
            .is_none()
    );
    let next = open(&dir, -256);
    let stored = read(&next, "entities");
    let boat = &items(&stored.tag, "Entities")[0];
    assert_eq!(boat.get("Pos"), Some(&vector(191.875)));
    assert_eq!(
        crate::mobs::leash::pending_from_nbt(boat.get("leash")),
        Some(crate::mobs::leash::Pending::Framed([7, 8, 9, 10], 189))
    );
    let rider = &items(boat, "Passengers")[0];
    assert_eq!(rider.get("Pos"), Some(&vector(192.25)));
    assert_eq!(rider.get("Motion"), Some(&vector(0.5)));
    assert_eq!(
        rider.get("home_pos"),
        Some(&Tag::IntArray(vec![2, 211, -4]))
    );
    assert_eq!(rider.get("leash"), Some(&Tag::IntArray(vec![2, 205, 1])));
    assert_eq!(rider.get("UUID"), Some(&Tag::IntArray(vec![1, 2, 3, 4])));
    next.write("entities", &[((0, 0), BackendRecord::Tag(&stored))])
        .unwrap();
    assert_eq!(read(&open(&dir, -128), "entities"), entities);
    next.write("entities", &[((0, 0), BackendRecord::Delete)])
        .unwrap();
    assert!(
        open(&dir, -128)
            .read_tag("entities", 0, 0)
            .unwrap()
            .is_none()
    );
}

#[test]
fn point_of_interest_section_and_ticket_position_stay_together() {
    let dir = create();
    let point = Tag::compound([
        ("pos", Tag::IntArray(vec![3, 191, 4])),
        ("type", named("minecraft:meeting")),
        ("free_tickets", Tag::Int(13)),
    ]);
    let section = Tag::compound([("Records", Tag::List(vec![point]))]);
    let poi = root([("Sections", Tag::compound([("11", section)]))]);
    open(&dir, 0)
        .write("poi", &[((0, 0), BackendRecord::Tag(&poi))])
        .unwrap();
    let shifted = read(&open(&dir, 128), "poi");
    let section = shifted.tag.get("Sections").unwrap().get("3").unwrap();
    let record = &items(section, "Records")[0];
    assert_eq!(record.get("pos"), Some(&Tag::IntArray(vec![3, 63, 4])));
    assert_eq!(record.get("free_tickets"), Some(&Tag::Int(13)));
    open(&dir, 128)
        .write("poi", &[((0, 0), BackendRecord::Delete)])
        .unwrap();
    assert!(open(&dir, 0).read_tag("poi", 0, 0).unwrap().is_none());
}

#[test]
fn every_section_keeps_entity_ids_and_poi_claims_across_every_overlap() {
    let dir = create();
    let base = -BigInt::from(10u8).pow(4096);
    let store = open(&dir, base.clone());
    // Both faces of every slab. The same world-space endpoints must survive
    // even when the active window shares only its first or its last slab.
    let heights = || (-192..448).step_by(16).flat_map(|y| [y, y + 15]);
    let records = |offset: i32| {
        let mut entities = Vec::new();
        let mut sections = Compound::new();
        for (index, y) in heights().enumerate() {
            let local = y - offset;
            if !(-192..448).contains(&local) {
                continue;
            }
            let id = index as i32 + 1;
            entities.push(Tag::compound([
                ("Pos", vector(f64::from(local) + 0.375)),
                ("UUID", Tag::IntArray(vec![0, 3, 2, id])),
            ]));
            let poi = Tag::compound([
                ("pos", Tag::IntArray(vec![3, local, 4])),
                ("type", named("minecraft:meeting")),
                ("free_tickets", Tag::Int(id)),
            ]);
            let key = local.div_euclid(16).to_string();
            let section = sections
                .entry(key.as_str().into())
                .or_insert_with(|| Tag::compound([("Records", Tag::List(Vec::new()))]));
            let Tag::Compound(fields) = section else {
                unreachable!()
            };
            let Some(Tag::List(records)) = fields.get_mut(&"Records".into()) else {
                unreachable!()
            };
            records.push(poi);
        }
        [
            root([
                ("Position", Tag::IntArray(vec![0, 0])),
                ("Entities", Tag::List(entities)),
            ]),
            root([("Sections", Tag::Compound(sections))]),
        ]
    };
    for (folder, data) in ["entities", "poi"].into_iter().zip(records(0)) {
        store
            .write(folder, &[((0, 0), BackendRecord::Tag(&data))])
            .unwrap();
    }
    for offset in (-640i32..=640).step_by(16) {
        let view = open(&dir, &base + offset);
        for (folder, expected) in ["entities", "poi"].into_iter().zip(records(offset)) {
            let actual = view.read_tag(folder, 0, 0).unwrap();
            assert_eq!(
                actual,
                (offset.abs() < 640).then_some(expected),
                "{folder} at {offset}"
            );
        }
    }
}

#[test]
fn encoding_rejects_one_bad_column_without_overwriting_its_previous_slabs() {
    let dir = create();
    let store = open(&dir, 0);
    let earlier = column(0, 0);
    store
        .write("region", &[((0, 0), BackendRecord::Tag(&earlier))])
        .unwrap();
    let mut invalid = earlier.clone();
    put(&mut invalid, "fluid_ticks", Tag::List(vec![edit(448)]));
    let mut rejected = Vec::new();
    store
        .write_batch(
            "region",
            &[
                ((0, 0), BackendRecord::Tag(&invalid)),
                ((1, 0), BackendRecord::Tag(&column(1, 0))),
            ],
            &mut |key, _| rejected.push(key),
        )
        .unwrap();
    assert_eq!(rejected, [(0, 0)]);
    assert_eq!(store.saved_chunk_positions().unwrap(), [(0, 0), (1, 0)]);
    assert_eq!(items(&read(&store, "region").tag, "fluid_ticks"), &[]);
}

#[test]
fn a_failed_sql_commit_rolls_back_the_entire_batch() {
    let dir = create();
    let store = open(&dir, 0);
    store
        .writer
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE INSERT ON slabs WHEN NEW.x=2
         BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;",
        )
        .unwrap();
    let records = [
        ((1, 0), BackendRecord::Tag(&column(1, 0))),
        ((2, 0), BackendRecord::Tag(&column(2, 0))),
    ];
    assert!(store.write("region", &records).is_err());
    assert!(store.storage_failure().is_some());
    assert!(open(&dir, 0).saved_chunk_positions().unwrap().is_empty());
}

#[test]
fn corrupted_slab_cannot_be_mistaken_for_missing_terrain_or_overwritten() {
    let dir = create();
    let store = open(&dir, 0);
    let original = column(0, 0);
    store
        .write("region", &[((0, 0), BackendRecord::Tag(&original))])
        .unwrap();
    store
        .writer
        .lock()
        .unwrap()
        .execute(
            "UPDATE slabs SET payload=x'00FFFFFFFF00000000' WHERE bottom=?1",
            [store.keys[0].stored()],
        )
        .unwrap();
    assert!(store.read_tag("region", 0, 0).is_err());
    assert!(store.storage_failure().is_some());
    assert!(
        store
            .write("region", &[((0, 0), BackendRecord::Tag(&original))])
            .is_err()
    );
    assert!(open(&dir, 0).read_tag("region", 0, 0).is_err());
}

#[test]
fn moving_a_valid_blob_to_another_altitude_fails_the_checksum() {
    let dir = create();
    let store = open(&dir, 0);
    store
        .write("region", &[((0, 0), BackendRecord::Tag(&column(0, 0)))])
        .unwrap();
    store
        .writer
        .lock()
        .unwrap()
        .execute(
            "UPDATE slabs SET payload=(SELECT payload FROM slabs WHERE bottom=?1) WHERE bottom=?2",
            params![store.keys[0].stored(), store.keys[4].stored()],
        )
        .unwrap();
    let error = store.read_tag("region", 0, 0).unwrap_err();
    assert!(error.to_string().contains("corrupt"));
}

#[test]
fn retiring_a_window_does_not_duplicate_records_in_an_unloaded_neighbor() {
    let dir = create();
    let original = open(&dir, 0);
    let mut terrain = column(0, 0);
    let holder = |y| {
        Tag::compound([
            ("id", named("minecraft:bell")),
            ("x", Tag::Int(3)),
            ("y", Tag::Int(y)),
            ("z", Tag::Int(5)),
        ])
    };
    put(
        &mut terrain,
        "block_entities",
        Tag::List(vec![holder(-65), holder(64), holder(192)]),
    );
    put(
        &mut terrain,
        "block_ticks",
        Tag::List(vec![edit(-65), edit(64), edit(192)]),
    );
    original
        .write("region", &[((0, 0), BackendRecord::Tag(&terrain))])
        .unwrap();
    let next = open(&dir, 128);
    let overlap = read(&next, "region");
    assert_eq!(
        items(&overlap.tag, "block_entities"),
        &[holder(-64), holder(64)]
    );
    assert_eq!(items(&overlap.tag, "block_ticks"), &[edit(-64), edit(64)]);

    // Remove the first bell, let both ticks run, and add a new bell
    // and a new tick above the previous top.
    let mut edited = column(0, 0);
    put(
        &mut edited,
        "block_entities",
        Tag::List(vec![holder(64), holder(320)]),
    );
    put(&mut edited, "block_ticks", Tag::List(vec![edit(320)]));
    next.write("region", &[((0, 0), BackendRecord::Tag(&edited))])
        .unwrap();
    let back = read(&original, "region");
    assert_eq!(
        items(&back.tag, "block_entities"),
        &[holder(-65), holder(192)]
    );
    assert_eq!(items(&back.tag, "block_ticks"), &[edit(-65)]);
    let above = read(&open(&dir, 256), "region");
    assert_eq!(
        items(&above.tag, "block_entities"),
        &[holder(-64), holder(192)]
    );
    assert_eq!(items(&above.tag, "block_ticks"), &[edit(192)]);
}

#[test]
fn malformed_replacements_leave_the_previous_dynamic_records_readable() {
    let dir = create();
    let store = open(&dir, 0);
    let tick = Tag::List(vec![edit(90)]);
    let mut original = column(0, 0);
    put(&mut original, "block_ticks", tick.clone());
    store
        .write("region", &[((0, 0), BackendRecord::Tag(&original))])
        .unwrap();
    let mut unsupported = column(0, 0);
    put(
        &mut unsupported,
        "entities",
        Tag::List(vec![Tag::compound([("Pos", vector(90.0))])]),
    );
    assert!(
        store
            .write("region", &[((0, 0), BackendRecord::Tag(&unsupported))])
            .is_err()
    );
    let misplaced = Tag::compound([("pos", Tag::IntArray(vec![0, 191, 0]))]);
    let broken = root([(
        "Sections",
        Tag::compound([(
            "4",
            Tag::compound([("Records", Tag::List(vec![misplaced]))]),
        )]),
    )]);
    assert!(
        store
            .write("poi", &[((0, 0), BackendRecord::Tag(&broken))])
            .is_err()
    );
    assert_eq!(read(&store, "region").tag.get("block_ticks"), Some(&tick));
}

#[test]
fn only_writers_for_the_same_world_wait_during_a_batch() {
    let dir = create();
    let other = create();
    let low = open(&dir, 16);
    let high = open(&dir, 656);
    let independent = open(&other, 16);
    let mut invalid = column(0, 0);
    put(&mut invalid, "fluid_ticks", Tag::List(vec![edit(448)]));
    let mut rejected = Vec::new();
    low.write_batch(
        "region",
        &[((0, 0), BackendRecord::Tag(&invalid))],
        &mut |key, _| {
            // Rejection runs inside the immediate transaction. Check the
            // other window's turn here, without racing a wall clock.
            rejected.push(key);
            assert!(matches!(
                high.writer.queue.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            assert!(independent.writer.queue.try_lock().is_ok());
            assert!(high.read_tag("region", 0, 0).unwrap().is_none());
        },
    )
    .unwrap();
    assert_eq!(rejected, [(0, 0)]);
    assert!(high.writer.queue.try_lock().is_ok());
}

#[test]
fn adjacent_writers_share_physical_pages_without_sharing_a_single_record() {
    // Two live views of the same database and X/Z. A page can have
    // 1..7 sections in one writer and the rest in the next.
    for offset in (16_i32..128).step_by(16) {
        let dir = create();
        let base: BigInt = -(BigInt::from(1u8) << 4096usize) + offset;
        let low = open(&dir, base.clone());
        let high = open(&dir, &base + 640_i32);
        assert_eq!(low.page_count(), 6);
        assert_eq!(high.page_count(), 6);
        assert_eq!(low.keys[5], high.keys[0]);
        let save = |store: &Store, y| {
            let mut data = column(0, 0);
            put(&mut data, "block_ticks", Tag::List(vec![edit(y)]));
            store
                .write("region", &[((0, 0), BackendRecord::Tag(&data))])
                .unwrap();
        };
        let check = |store: &Store, y| {
            assert_eq!(store.saved_chunk_positions().unwrap(), [(0, 0)]);
            let got = read(store, "region");
            assert_eq!(items(&got.tag, "sections").len(), 40);
            assert_eq!(items(&got.tag, "block_ticks"), &[edit(y)]);
        };
        let untouched = |store: &Store| {
            assert!(store.saved_chunk_positions().unwrap().is_empty());
            assert!(store.read_tag("region", 0, 0).unwrap().is_none());
        };
        save(&low, 447);
        untouched(&high);
        // Two changes to one physical page. Neither window can rely on
        // SQLite waiting long enough for the other's disk flush.
        for store in [&low, &high] {
            store
                .writer
                .lock()
                .unwrap()
                .busy_timeout(Duration::ZERO)
                .unwrap();
        }
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                save(&low, 446);
            });
            start.wait();
            save(&high, -192);
        });
        check(&low, 446);
        check(&high, -192);
        low.write("region", &[((0, 0), BackendRecord::Delete)])
            .unwrap();
        untouched(&low);
        check(&high, -192);
        save(&low, 447);
        high.write("region", &[((0, 0), BackendRecord::Delete)])
            .unwrap();
        untouched(&high);
        check(&open(&dir, base), 447);
    }
}

#[test]
fn maxless_write_survives_a_busy_start_without_replaying_a_batch() {
    let dir = create();
    let store = open(&dir, 0);
    let other = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    // End the competing transaction but decline SQLite's own retry. The
    // original attempt still reports BUSY, independent of scheduler timing.
    let (released, observed) = std::sync::mpsc::channel();
    store
        .writer
        .lock()
        .unwrap()
        .busy_handler(Some(move |_: i32| {
            let _ = released.send(other.execute_batch("ROLLBACK"));
            false
        }))
        .unwrap();
    let mut data = column(0, 0);
    put(&mut data, "block_ticks", Tag::List(vec![edit(19)]));
    let result = store.write("region", &[((0, 0), BackendRecord::Tag(&data))]);
    observed.try_recv().unwrap().unwrap();
    result.unwrap();
    store.write_status().unwrap();
    drop(store);
    let got = read(&open(&dir, 0), "region");
    assert_eq!(items(&got.tag, "block_ticks"), &[edit(19)]);
}

#[test]
fn maxless_busy_manual_save_can_be_retried_before_handing_off_records() {
    let dir = create();
    let store = open(&dir, 0);
    store
        .writer
        .lock()
        .unwrap()
        .busy_timeout(Duration::ZERO)
        .unwrap();
    let other = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(store.admit_manual_save().is_err());
    other.execute_batch("ROLLBACK").unwrap();
    store.admit_manual_save().unwrap();
    store
        .write("region", &[((0, 0), BackendRecord::Tag(&column(0, 0)))])
        .unwrap();
    drop(store);
    assert!(open(&dir, 0).read_tag("region", 0, 0).unwrap().is_some());
}

#[test]
fn maxless_busy_after_handoff_still_retires_the_backend() {
    let dir = create();
    let store = open(&dir, 0);
    store
        .writer
        .lock()
        .unwrap()
        .busy_timeout(Duration::ZERO)
        .unwrap();
    store.admit_manual_save().unwrap();
    let other = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let write = || store.write("region", &[((0, 0), BackendRecord::Tag(&column(0, 0)))]);
    assert!(write().is_err());
    other.execute_batch("ROLLBACK").unwrap();
    assert!(store.write_status().is_err());
    assert!(write().is_err());
    drop(store);
    assert!(open(&dir, 0).read_tag("region", 0, 0).unwrap().is_none());
}

#[test]
fn partial_deletion_rejects_corrupt_neighbor_without_rolling_forward() {
    let dir = create();
    let low = open(&dir, 16);
    let high = open(&dir, 656);
    let key = (0, 0);
    low.write("region", &[(key, BackendRecord::Tag(&column(0, 0)))])
        .unwrap();
    high.write("region", &[(key, BackendRecord::Tag(&column(0, 0)))])
        .unwrap();
    let count = |s: &Store| {
        s.reader
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM slabs", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(count(&low), 11);
    high.writer
        .lock()
        .unwrap()
        .execute(
            "UPDATE slabs SET payload=x'07' WHERE bottom=?1",
            [high.keys[0].stored()],
        )
        .unwrap();
    assert!(
        low.write("region", &[(key, BackendRecord::Delete)])
            .is_err()
    );
    assert!(low.storage_failure().is_some());
    // The five whole pages that precede the shared last page survive.
    assert_eq!(count(&high), 11);
    assert!(high.read_tag("region", 0, 0).is_err());
}

#[test]
fn signed_prefixes_are_injective_at_the_inline_and_former_storage_boundaries() {
    use std::collections::BTreeMap;
    let dir = create();
    let mut by_key = BTreeMap::new();
    let mut by_height = BTreeMap::new();
    let edge = BigInt::from(1u8) << (4090 * 8 - 1_usize);
    let inline = BigInt::from(1u8) << 255usize;
    for base in [
        BigInt::ZERO,
        inline.clone(),
        -inline,
        -&edge + 192_i32,
        edge - 448_i32,
    ] {
        for offset in [-65536_i32, -640, -128, -16, 0, 16, 128, 640, 65536] {
            let at = &base + offset;
            if crate::maxless::check_frame(&at).is_err() {
                continue;
            }
            let first: BigInt = ((&at >> 7usize) << 7usize) + BOTTOM;
            let store = open(&dir, at);
            for (index, key) in store.keys.iter().enumerate() {
                let absolute = (&first + (index * page::SPAN) as i32).to_signed_bytes_be();
                // Compare against the pre-v7 page checksum input, including
                // data on both sides of the canonical signed bytes.
                let mut expected = crc32fast::Hasher::new();
                expected.update(b"before-key");
                let mut actual = expected.clone();
                expected.update(&absolute);
                key.update_crc(&mut actual);
                expected.update(b"after-key");
                actual.update(b"after-key");
                assert_eq!(actual.finalize(), expected.finalize());
                if absolute.len() > 32 {
                    assert_eq!(key.stored().len(), 12);
                    assert!(key.stored().starts_with(&[0, 0]));
                } else {
                    assert_eq!(key.stored(), absolute.as_slice());
                    assert!(!key.stored().starts_with(&[0, 0]));
                }
                if let Some(previous) = by_key.insert(key.stored().to_owned(), absolute.clone()) {
                    assert_eq!(previous, absolute, "different addresses share a key");
                }
                if let Some(previous) = by_height.insert(absolute.clone(), key.stored().to_owned())
                {
                    assert_eq!(
                        previous,
                        key.stored(),
                        "inconsistent keys for the same page"
                    );
                }
            }
        }
    }
}

#[test]
fn maxless_wide_page_crc_matches_canonical_bytes_across_suffix_carries() {
    use crc32fast::Hasher;
    let dir = create();
    let mut db = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    let huge = BigInt::from(1u8) << (crate::maxless::ADDRESS_BYTES * 8 - 2);
    for origin in [huge.clone(), -huge] {
        let offsets = [-65537_i32, -65536, -1, 0, 1, 64, 65535, 65536, 65537];
        let issued = offsets
            .into_iter()
            .map(address::writer(&mut db, &origin))
            .collect::<Result<Vec<_>>>()
            .unwrap();
        let mut read = address::reader(&db, &origin);
        for (key, dy) in issued.iter().zip(offsets) {
            assert_eq!(&read(dy).unwrap().unwrap(), key);
            let mut naive = Hasher::new();
            naive.update(&dy.to_le_bytes());
            let mut got = naive.clone();
            naive.update(&(&origin + dy).to_signed_bytes_be());
            key.update_crc(&mut got);
            naive.update(&[3, 1, 4]);
            got.update(&[3, 1, 4]);
            assert_eq!(got.finalize(), naive.finalize());
        }
    }
}

#[test]
fn concurrent_windows_intern_one_prefix_and_detect_a_corrupt_id() {
    for bits in [4096usize, 40_000] {
        concurrent_registration(bits);
    }
}

fn concurrent_registration(bits: usize) {
    let dir = create();
    let base = (BigInt::from(1u8) << bits) + 2048_i32;
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for offset in [0_i32, 640] {
            let open_and_write = |offset| {
                barrier.wait();
                let store = open(&dir, &base + offset);
                store
                    .write("region", &[((0, 0), BackendRecord::Tag(&column(0, 0)))])
                    .unwrap();
            };
            scope.spawn(move || open_and_write(offset));
        }
    });
    let db = connect(&dir.path().join(DIRECTORY).join(FILE)).unwrap();
    let (pages, prefixes, widest): (i64, i64, i64) = db
        .query_row(
            "SELECT count(*),(SELECT count(*) FROM prefixes),max(length(bottom)) FROM slabs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((pages, prefixes, widest), (10, 1, 12));
    db.execute_batch("VACUUM").unwrap();
    for offset in [0_i32, 640] {
        let store = open(&dir, &base + offset);
        assert_eq!(items(&read(&store, "region").tag, "sections").len(), 40);
    }
    db.execute("UPDATE prefixes SET id=id+1", []).unwrap();
    assert!(Store::with_generator(dir.path(), base, empty_column).is_err());
}

#[test]
fn a_compact_key_never_replaces_the_real_address_in_the_page_checksum() {
    let dir = create();
    let base = -(BigInt::from(1u8) << 2048usize) + 1024_i32;
    let first = open(&dir, base.clone());
    let second = open(&dir, &base + 65536_i32);
    for store in [&first, &second] {
        store
            .write("region", &[((0, 0), BackendRecord::Tag(&column(0, 0)))])
            .unwrap();
    }
    // Equal X, Z, data and low bytes. Moving one blob by a whole
    // dictionary interval must still violate its address-bound CRC.
    first
        .writer
        .lock()
        .unwrap()
        .execute(
            "UPDATE slabs SET payload=(SELECT payload FROM slabs WHERE bottom=?1) WHERE bottom=?2",
            params![first.keys[0].stored(), second.keys[0].stored()],
        )
        .unwrap();
    assert!(second.read_tag("region", 0, 0).is_err());
    assert!(first.read_tag("region", 0, 0).unwrap().is_some());
}
