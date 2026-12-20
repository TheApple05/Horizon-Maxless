use super::{MapBanner, MapData, MapFrame, Projection};
use horizon_core::nbt::Tag;

const OPTIONAL: [&str; 6] = [
    "scale",
    "locked",
    "trackingPosition",
    "unlimitedTracking",
    "banners",
    "frames",
];

#[test]
fn default_map_fields_are_omitted_without_losing_nondefaults() {
    let mut map = MapData::fresh(0.0, 0.0, 0, "minecraft:overworld");
    map.colors[0] = 5;
    map.colors[16383] = 255;
    let initial = map.to_nbt();
    let data = initial.get("data").unwrap();
    for key in OPTIONAL {
        assert!(data.get(key).is_none(), "default {key}");
    }
    assert_eq!(data.get("xCenter"), Some(&Tag::Int(0)));
    assert_eq!(data.get("zCenter"), Some(&Tag::Int(0)));
    assert_eq!(
        data.get("dimension"),
        Some(&Tag::String("minecraft:overworld".into()))
    );
    assert_eq!(
        data.get("colors"),
        Some(&Tag::ByteArray(map.colors.clone()))
    );

    map.scale = 4;
    map.locked = true;
    map.tracking = false;
    map.unlimited = true;
    map.banners.push(MapBanner {
        height: None,
        pos: [7, 70, -11],
        color: "red".into(),
        name: None,
    });
    map.frames.push(MapFrame {
        height: None,
        pos: [-3, 80, 9],
        rotation: 270,
        entity_id: 42,
    });
    let saved = map.to_nbt();
    let data = saved.get("data").unwrap();
    for (key, expected) in [
        ("scale", 4),
        ("locked", 1),
        ("trackingPosition", 0),
        ("unlimitedTracking", 1),
    ] {
        assert_eq!(data.get(key), Some(&Tag::Byte(expected)), "{key}");
    }
    for key in ["banners", "frames"] {
        assert!(matches!(data.get(key), Some(Tag::List(list)) if list.len() == 1));
    }
    for key in ["dimension", "xCenter", "zCenter", "colors"] {
        assert_eq!(
            data.get(key),
            initial.get("data").unwrap().get(key),
            "{key}"
        );
    }

    map.scale = 0;
    map.locked = false;
    map.tracking = true;
    map.unlimited = false;
    map.banners.clear();
    map.frames.clear();
    let saved = map.to_nbt();
    for key in OPTIONAL {
        assert!(saved.get("data").unwrap().get(key).is_none(), "{key}");
    }
}

/// A case's JSON as NBT, as the oracle reads it: string, object (compound),
/// boolean (byte), integer (int).
fn json_tag(json: &serde_json::Value) -> Tag {
    match json {
        serde_json::Value::String(s) => Tag::String(s.as_str().into()),
        serde_json::Value::Bool(b) => Tag::Byte(i8::from(*b)),
        serde_json::Value::Number(n) => Tag::Int(n.as_i64().unwrap() as i32),
        serde_json::Value::Object(o) => {
            Tag::compound(o.iter().map(|(k, v)| (k.as_str(), json_tag(v))))
        }
        other => panic!("unexpected case value: {other}"),
    }
}

/// `MapBanner.CODEC` reads `name` with `ComponentSerialization.CODEC`: a
/// styled name from a vanilla map file is kept, put on the marker and written
/// back as the same compound; a tag that is no component is no name.
#[test]
fn a_banner_marker_keeps_a_component_name() {
    let name = Tag::compound([
        ("text", Tag::String("Base".into())),
        ("color", Tag::String("red".into())),
    ]);
    let banner = |name: Tag| {
        Tag::compound([
            ("pos", Tag::IntArray(vec![7, 70, -11])),
            ("color", Tag::String("red".into())),
            ("name", name),
        ])
    };
    let mut map = MapData::fresh(0.0, 0.0, 0, "minecraft:overworld");
    map.banners
        .push(MapBanner::from_nbt(&banner(Tag::Int(5))).unwrap());
    map.banners
        .push(MapBanner::from_nbt(&banner(name.clone())).unwrap());
    map.banners[0].pos = [8, 70, -11];
    let loaded = MapData::from_nbt(&map.to_nbt()).unwrap();
    assert_eq!(loaded.banners[0].name, None, "an int is no component");
    assert_eq!(loaded.banners[1].name.as_ref(), Some(&name));
    assert_eq!(
        loaded.decorations[1].name.as_ref(),
        Some(&name),
        "the marker carries the component"
    );
    let saved = loaded.to_nbt();
    let Some(Tag::List(banners)) = saved.get("data").unwrap().get("banners") else {
        panic!("no banners");
    };
    assert_eq!(banners[0].get("name"), None);
    assert_eq!(banners[1].get("name"), Some(&name), "the style is saved");
}

/// A map file's unstyled `{text: "Base"}` is the same name as the banner's own
/// `"Base"` (both decode to `Component.literal("Base")`), so `checkBanners`
/// keeps the marker.
#[test]
fn an_unstyled_banner_name_matches_the_banners_string() {
    let tag = Tag::compound([
        ("pos", Tag::IntArray(vec![7, 70, -11])),
        ("color", Tag::String("red".into())),
        (
            "name",
            Tag::compound([("text", Tag::String("Base".into()))]),
        ),
    ]);
    let banner = MapBanner::from_nbt(&tag).unwrap();
    assert_eq!(banner.name, Some(Tag::String("Base".into())));
}

/// Sorted, typed NBT transport shared with the Java oracle for these cases.
fn canonical(tag: &Tag) -> String {
    match tag {
        Tag::Compound(c) => format!(
            "{{{}}}",
            c.iter()
                .map(|(key, value)| format!("{}:{}", key.to_string_lossy(), canonical(value)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Tag::List(list) => format!(
            "[{}]",
            list.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        Tag::Byte(value) => format!("{value}b"),
        Tag::Int(value) => value.to_string(),
        Tag::String(value) => serde_json::to_string(&value.to_string_lossy()).unwrap(),
        Tag::ByteArray(values) => format!(
            "[B;{}]",
            values
                .iter()
                .map(|v| (*v as i8).to_string())
                .collect::<Vec<_>>()
                .join(",")
        ),
        Tag::IntArray(values) => format!(
            "[I;{}]",
            values
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => panic!("unexpected tag in saved-map fixture: {tag:?}"),
    }
}

#[test]
#[ignore = "run through tools/test_map_saved_data_parity.py"]
fn saved_map_codec_fixture() {
    let cases = std::fs::read_to_string(std::env::var("HORIZON_MAP_SAVE_CASES").unwrap()).unwrap();
    let cases: Vec<serde_json::Value> = serde_json::from_str(&cases).unwrap();
    let mut lines = Vec::new();
    for case in cases {
        let mut map = MapData::fresh(0.0, 0.0, 0, case["dimension"].as_str().unwrap());
        map.center = [
            case["x"].as_i64().unwrap() as i32,
            case["z"].as_i64().unwrap() as i32,
        ];
        map.scale = case["scale"].as_u64().unwrap() as u8;
        map.locked = case["locked"].as_bool().unwrap();
        map.tracking = case["tracking"].as_bool().unwrap();
        map.unlimited = case["unlimited"].as_bool().unwrap();
        map.colors = (0..128 * 128).map(|i| (i * 17) as u8).collect();
        if case["banner"].as_bool().unwrap() {
            let mut entry = vec![
                ("pos", Tag::IntArray(vec![7, 70, -11])),
                ("color", Tag::String("red".into())),
            ];
            if let Some(name) = case.get("banner_name") {
                entry.push(("name", json_tag(name)));
            }
            map.banners
                .extend(MapBanner::from_nbt(&Tag::compound(entry)));
        }
        if case["frame"].as_bool().unwrap() {
            map.frames.push(MapFrame {
                height: None,
                pos: [-3, 80, 9],
                rotation: 270,
                entity_id: 42,
            });
        }
        let saved = map.to_nbt();
        lines.push(format!(
            "{} {}",
            case["name"].as_str().unwrap(),
            canonical(saved.get("data").unwrap())
        ));
    }
    let output = std::env::var("HORIZON_MAP_SAVE_OUTPUT").unwrap();
    std::fs::write(output, lines.join("\n") + "\n").unwrap();
}

#[test]
fn maxless_banner_validation_waits_for_its_own_height_and_toggle_survives_reload() {
    use super::MarkerHeight;
    use horizon_client::maxless::BigInt;

    let wide = BigInt::from(1) << 82_000usize;
    for origin in [BigInt::ZERO, wide.clone(), -wide] {
        let local = [7, 215, -11];
        let banner = |pos| MapBanner {
            pos,
            height: None,
            color: "red".into(),
            name: None,
        };
        let bound = |origin: &BigInt, pos| {
            let mut b = banner(pos);
            b.height = MarkerHeight::bind(&mut b.pos, Some(Projection::uncached(origin)));
            b
        };
        let shifted = &origin + 128;
        let distant = &origin + 65_536;
        let mut map = MapData::fresh(0., 0., 0, "minecraft:overworld");
        for owner in [&origin, &distant] {
            assert!(map.toggle_banner(local, Some(bound(owner, local)), 0));
        }
        let saved = map.to_nbt();
        let mut loaded = MapData::from_nbt(&saved).unwrap();
        assert_eq!(
            loaded.decorations.len(),
            2,
            "coincident X/Z in separate intervals"
        );
        loaded.check_banners(7, -11, Some(Projection::uncached(&shifted)), |p| {
            assert_eq!(p, [7, 87, -11], "unloaded markers must not be probed");
            Some(banner(p))
        });
        assert_eq!(loaded.banners.len(), 2);
        assert!(loaded.toggle_banner([7, 87, -11], Some(bound(&shifted, [7, 87, -11])), 1));
        assert_eq!(loaded.banners, vec![bound(&distant, local)]);
        assert_eq!(loaded.decorations.len(), 1);
        loaded.check_banners(7, -11, Some(Projection::uncached(&distant)), |p| {
            assert_eq!(p, local);
            None
        });
        assert!(loaded.banners.is_empty());
        assert!(loaded.decorations.is_empty());
    }
}

#[test]
fn maxless_framed_maps_survive_id_reuse_and_remove_the_correct_frame() {
    use horizon_client::maxless::BigInt;
    let near = -(BigInt::from(1) << 82_000usize);
    let distant = &near - 65_536;
    let mut map = MapData::fresh(0., 0., 0, "minecraft:overworld");
    for origin in [&near, &distant] {
        map.tick_framed(
            1,
            10,
            false,
            false,
            MapFrame::at([8, 215, 5], 2, 81, Some(Projection::uncached(origin))),
        );
    }
    let mut loaded = MapData::from_nbt(&map.to_nbt()).unwrap();
    assert_eq!(loaded.frames.len(), 2);
    assert_eq!(
        loaded.decorations.len(),
        2,
        "entity IDs alone cannot identify saved frames"
    );
    let regrouped = &near + 128;
    let frame = MapFrame::at([8, 87, 5], 2, 99, Some(Projection::uncached(&regrouped)));
    loaded.tick_framed(2, 20, false, false, frame.clone());
    assert_eq!(loaded.frames.len(), 2);
    loaded.removed_from_frame(frame);
    let remaining = MapFrame::at([8, 215, 5], 2, 81, Some(Projection::uncached(&distant)));
    assert_eq!(loaded.decorations.len(), 1);
    assert_eq!(loaded.decorations[0].key, remaining.key());
    assert_eq!(loaded.frames, vec![remaining]);
}

#[test]
fn a_legacy_banner_is_removed_only_by_an_explicit_matching_click_in_maxless() {
    use super::MarkerHeight;
    use horizon_client::maxless::BigInt;
    let local = [1, 80, 2];
    let legacy = MapBanner {
        pos: local,
        height: None,
        color: "white".into(),
        name: None,
    };
    let origin = BigInt::from(128);
    let mut map = MapData::fresh(0., 0., 0, "minecraft:overworld");
    map.toggle_banner(local, Some(legacy.clone()), 0);
    map.check_banners(1, 2, Some(Projection::uncached(&origin)), |_| {
        panic!("unknown legacy origin")
    });
    let mut bound = legacy;
    bound.height = MarkerHeight::bind(&mut bound.pos, Some(Projection::uncached(&origin)));
    assert!(map.toggle_banner(local, Some(bound), 1));
    assert!(map.banners.is_empty());
    assert!(map.decorations.is_empty());
}
