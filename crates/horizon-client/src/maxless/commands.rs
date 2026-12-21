//! Translate absolute command coordinates in the active Maxless frame. The
//! Brigadier layer handles syntax, relative/local positions and dimensions.
use super::{BigInt, Settings, compact::Prefix, global_y, integer, split_y};
use crate::chunk::LevelShape;
use horizon_client_core::registries::{VerticalCoordinateError, VerticalCoordinates};
use std::sync::Arc;

#[derive(Debug)]
struct MaxlessY {
    origin: BigInt,
    shape: LevelShape,
    overworld: bool,
    settings: Option<Settings>,
}

/// Snapshot for command parsing and completion. The server also enforces the
/// configured floor and ceiling, which are not part of the client origin marker.
pub fn projection(
    origin: &BigInt,
    shape: LevelShape,
    overworld: bool,
    settings: Option<&Settings>,
) -> Arc<dyn VerticalCoordinates> {
    Arc::new(MaxlessY {
        origin: origin.clone(),
        shape,
        overworld,
        settings: settings.cloned(),
    })
}

impl MaxlessY {
    fn checked_block(&self, y: &BigInt, local: i32) -> Result<i32, VerticalCoordinateError> {
        if !self.shape.contains_y(local) || self.settings.as_ref().is_some_and(|s| !s.contains(y)) {
            return Err(VerticalCoordinateError::Outside);
        }
        Ok(local)
    }
}

impl VerticalCoordinates for MaxlessY {
    fn applies(&self, dimension: Option<&str>) -> bool {
        dimension.map_or(self.overworld, |id| id == "minecraft:overworld")
    }

    fn local_y(&self, text: &str, block: bool) -> Result<f64, VerticalCoordinateError> {
        use VerticalCoordinateError::{Invalid, Outside};
        // Brigadier also accepts .5, -.5 and 2. for doubles. Keep these
        // spellings without changing integer syntax or the input digit budget.
        let (y, fraction) = if block {
            (integer(text).map_err(|_| Invalid)?, 0.0)
        } else {
            split_y(text).map_err(|_| Invalid)?
        };
        let local = i32::try_from(&y - &self.origin).map_err(|_| Outside)?;
        Ok(super::within_block(
            self.checked_block(&y, local)?,
            fraction,
        ))
    }

    fn local_block_reference(&self, token: &str) -> Result<i32, VerticalCoordinateError> {
        use VerticalCoordinateError::{Invalid, Outside};
        // Even ".0" belongs to the position grammar.
        if token.contains('.') {
            return Err(Invalid);
        }
        let (prefix, _) = Prefix::parse(token).ok_or(Invalid)?;
        let (local, y) = prefix.project_resident(&self.origin).ok_or(Outside)?;
        self.checked_block(&y, local)
    }

    fn suggest_block_y(&self, local: i32) -> String {
        let y = &self.origin + local;
        Prefix::for_resident_block(&y).map_or_else(|| y.to_string(), |key| key.to_string())
    }

    fn is_return_address(&self, token: &str) -> bool {
        Prefix::parse(token).is_some() || super::returns::Power::parse(token).is_some()
    }

    fn global_y(&self, local: f64, decimals: usize) -> String {
        global_y(&self.origin, local, decimals)
    }
}

/// Translate a look target into the observer's frame. Subtract exactly
/// first, so one-block differences above 2^53 do not disappear. For a gap
/// beyond i64 even a full world diameter subtends less than 4e-10 degrees.
/// Saturate the *angle input* to keep the squared distance finite.
pub fn view_y(eye: &BigInt, target: &BigInt, local: f64) -> f64 {
    let delta = target - eye;
    let integer =
        i64::try_from(&delta).unwrap_or_else(|_| if target < eye { i64::MIN } else { i64::MAX });
    integer as f64 + local
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{Arg, Registries, args::Coordinates, vanilla::dispatcher};

    const HIGH: &str = "18446744073709551616";

    fn registry(origin: &str) -> Registries {
        registry_at(&integer(origin).unwrap(), None)
    }

    fn registry_at(origin: &BigInt, settings: Option<&Settings>) -> Registries {
        let mut reg = Registries {
            permission: 4,
            summonable: vec!["minecraft:pig".into()],
            entity_types: vec!["minecraft:pig".into()],
            vertical_coordinates: Some(projection(origin, crate::maxless::SHAPE, true, settings)),
            ..Registries::default()
        };
        reg.blocks.insert("minecraft:stone".into(), vec![]);
        reg
    }

    fn position(reg: &Registries, command: &str, name: &str) -> [f64; 3] {
        let parsed = dispatcher().parse(command, reg);
        assert!(parsed.is_valid(), "{command}: {:?}", parsed.error());
        let Some(Arg::Coords(coords)) = parsed.context.last_child().get(name) else {
            panic!("missing {name} in {command}");
        };
        coords.position([4.0, 12.0, 8.0], [0.0; 2])
    }

    #[test]
    fn a_compact_destination_is_only_syntax_until_the_local_store_resolves_it() {
        let raw = format!("#{}:65535.125", "27".repeat(32));
        let mut reg = registry(HIGH);
        for prefix in ["tp @s", "execute in minecraft:overworld run tp @s"] {
            let cmd = format!("{prefix} 0.5 {raw} 2.5 90 -30");
            assert_eq!(position(&reg, &cmd, "location"), [0.5, f64::INFINITY, 2.5]);
        }
        for bad in [
            format!("tp @s {raw} 0 0"),
            format!("tp @s 0 ~{raw} 0"),
            format!("setblock 0 {raw} 0 stone"),
            format!("setblock 0 {} 0 stone", raw.trim_end_matches(".125")),
            format!("summon pig 0 {raw} 0"),
            format!("execute in minecraft:the_nether run tp @s 0 {raw} 0"),
        ] {
            assert!(!dispatcher().parse(&bad, &reg).is_valid(), "{bad}");
        }
        let cmd = format!("tp @s 0 {raw} 0");
        reg.vertical_coordinates = None;
        assert!(!dispatcher().parse(&cmd, &reg).is_valid());
    }

    #[test]
    fn maxless_power_syntax_applies_only_to_teleport_destinations() {
        let reg = registry("0");
        let d = dispatcher();
        for raw in ["#2^207+270.125", "#-2^207-12", "#2^8388606"] {
            let line = format!("tp @s 0.5 {raw} -5.5");
            assert_eq!(
                position(&reg, &line, "location"),
                [0.5, f64::INFINITY, -5.5]
            );
            for bad in [
                format!("execute in the_nether run {line}"),
                format!("summon pig 0 {raw} 0"),
                format!("setblock 0 {raw} 0 stone"),
                format!("tp @s 0 ~{raw} 0"),
                format!("tp @s {raw} 1 2"),
            ] {
                assert!(!d.parse(&bad, &reg).is_valid(), "{bad}");
            }
        }
    }

    #[test]
    fn compact_block_completion_fits_two_absolute_positions_in_chat() {
        let d = dispatcher();
        // Cover ordinary chat, the decimal command budget, the old signed
        // byte limit and the long self-return grammar. Check both signs at a carry.
        for bits in [1024usize, 16384, 32719, 131072] {
            let h = BigInt::from(1u8) << bits;
            for origin in [h.clone(), -h] {
                let mut reg = registry_at(&origin, None);
                let suggestions = |input: &str, reg: &Registries| {
                    d.client_suggestions(&d.parse(input, reg), input.len(), reg)
                        .1
                        .into_iter()
                        .map(|s| s.text)
                        .collect::<Vec<_>>()
                };
                reg.target_block = Some([-29_999_990, -1, 29_999_990]);
                let first = suggestions("fill ", &reg)
                    .into_iter()
                    .find(|s| s.ends_with(" 29999990"))
                    .expect("first absolute corner");
                let token = first.split(' ').nth(1).unwrap();
                assert!(token.starts_with('#') && token.ends_with(":65535"));
                assert!(suggestions("setblock -29999990 #", &reg).contains(&first));
                let set = format!("setblock {first} stone");
                assert_eq!(
                    position(&reg, &set, "pos"),
                    [-29_999_990.0, -1.0, 29_999_990.0]
                );
                let left = format!("fill {first} ");
                reg.target_block = Some([-29_999_989, 1, 29_999_991]);
                let second = suggestions(&left, &reg)
                    .into_iter()
                    .find(|s| s.ends_with(" 29999991"))
                    .expect("second absolute corner");
                assert!(second.contains(":1 "));
                let fill = format!("{left}{second} minecraft:stone");
                assert!(format!("/{fill}").encode_utf16().count() <= 256);
                assert_eq!(position(&reg, &fill, "from")[1], -1.0);
                assert_eq!(position(&reg, &fill, "to")[1], 1.0);
                reg.permission = 0;
                assert!(!d.parse(&set, &reg).is_valid());
                assert!(!d.parse(&fill, &reg).is_valid());
                assert!(suggestions("setblock ", &reg).is_empty());
            }
        }
    }

    #[test]
    fn compact_block_arguments_are_rechecked_in_the_execution_window() {
        let d = dispatcher();
        let origin = BigInt::from(1u8) << 32768usize;
        let mut reg = registry_at(&origin, None);
        let key = Prefix::for_block(&(&origin + 85)).unwrap().to_string();
        let input = format!("execute at B run setblock 1 {key} 0 stone");
        let parsed = d.parse(&input, &reg);
        assert!(parsed.is_valid());
        let leaf = parsed.context.last_child();
        let adjacent = registry_at(&(&origin + 128), None);
        let rebound = d.bind_vertical(leaf, &input, &adjacent).unwrap();
        let Some(Arg::Coords(coords)) = rebound.get("pos") else {
            panic!("missing position");
        };
        assert_eq!(coords.position([0.0; 3], [0.0; 2])[1], -43.0);
        // Same low bits in a different interval must not alias the target.
        let distant = registry_at(&(&origin + 65536), None);
        assert_eq!(
            d.bind_vertical(leaf, &input, &distant).unwrap_err().key,
            "argument.pos.outofworld"
        );
        for bad in [
            format!("setblock 1 {key}.0 0 stone"),
            format!("fill 1 ~ 0 1 {key}.125 0 stone"),
            format!("setblock 1 ~{key} 0 stone"),
            format!("setblock {key} 1 0 stone"),
            format!("summon pig 1 {key} 0"),
            format!("execute in the_nether run setblock 1 {key} 0 stone"),
        ] {
            assert!(!d.parse(&bad, &reg).is_valid(), "{bad}");
        }
        assert_eq!(
            position(&reg, &format!("tp @s 1 {key} 0"), "location")[1],
            f64::INFINITY
        );
        reg.vertical_coordinates = None;
        assert!(
            !d.parse(&format!("setblock 1 {key} 0 stone"), &reg)
                .is_valid()
        );
    }

    #[test]
    fn compact_block_arguments_respect_shape_and_configured_layers() {
        let d = dispatcher();
        let h = BigInt::from(1u8) << 32768usize;
        let bounds = Settings {
            floor: Some(-&h - 5),
            ceiling: Some(&h + 5),
            ..Settings::default()
        };
        let low = -&h;
        for (origin, border, inside) in [(&h, 5, 4), (&low, -5, -4)] {
            let reg = registry_at(origin, Some(&bounds));
            let command = |local: i32| {
                let token = Prefix::for_block(&(origin + local)).unwrap();
                format!("setblock 0 {token} 0 stone")
            };
            assert_eq!(
                position(&reg, &command(inside), "pos")[1],
                f64::from(inside)
            );
            for outside in [border, -193, 448] {
                assert!(!d.parse(&command(outside), &reg).is_valid());
            }
        }
    }

    #[test]
    fn adjacent_blocks_keep_distinct_addresses_beyond_u64() {
        let reg = registry(HIGH);
        let fill = "fill 3 18446744073709551617 -5 3 18446744073709551618 -5 stone";
        assert_eq!(position(&reg, fill, "from"), [3.0, 1.0, -5.0]);
        assert_eq!(position(&reg, fill, "to"), [3.0, 2.0, -5.0]);
        assert_eq!(
            position(&reg, "setblock 1 18446744073709551424 2 stone", "pos")[1],
            -192.0
        );
        assert_eq!(
            position(&reg, "data get block 1 18446744073709552063 2", "targetPos")[1],
            447.0
        );
        for command in [
            "setblock 1 18446744073709551423 2 stone", // -193
            "setblock 1 18446744073709552064 2 stone", // 448
            "setblock 1 18446744073709551617.0 2 stone",
            "setblock 1 32 2 stone",
            "setblock 18446744073709551617 ~ ~ stone",
            "summon pig 0 18446744073709552064.01 0",
        ] {
            assert!(!dispatcher().parse(command, &reg).is_valid(), "{command}");
        }
    }

    #[test]
    fn negative_fraction_and_relative_positions_use_local_physics() {
        let reg = registry("-18446744073709551616");
        assert_eq!(
            position(&reg, "summon pig 3 -18446744073709551616.25 2", "pos"),
            [3.5, -0.25, 2.5]
        );
        assert_eq!(
            position(&reg, "setblock ~ ~-1 ~ stone", "pos"),
            [4.0, 11.0, 8.0]
        );
        let parsed = dispatcher().parse("summon pig ^1 ^2 ^3", &reg);
        assert!(parsed.is_valid());
        assert_eq!(
            parsed.context.get("pos"),
            Some(&Arg::Coords(Coordinates::Local([1.0, 2.0, 3.0])))
        );
        let zero = registry("0");
        for (token, y) in [(".25", 0.25), ("-.25", -0.25), ("2.", 2.0)] {
            assert_eq!(
                position(&zero, &format!("summon pig ~ {token} ~"), "pos")[1],
                y
            );
        }
    }

    #[test]
    fn explicit_dimensions_scope_nested_commands_and_clone_boxes() {
        let reg = registry(HIGH);
        let nether = "execute in minecraft:the_nether run setblock 1 17 2 stone";
        assert_eq!(position(&reg, nether, "pos")[1], 17.0);
        let nested = "execute in the_nether run execute in overworld run setblock 1 18446744073709551617 2 stone";
        assert_eq!(position(&reg, nested, "pos")[1], 1.0);
        let clone = "clone from the_nether 1 18 3 2 19 4 to overworld 5 18446744073709551618 6";
        assert_eq!(position(&reg, clone, "begin")[1], 18.0);
        assert_eq!(position(&reg, clone, "end")[1], 19.0);
        assert_eq!(position(&reg, clone, "destination")[1], 2.0);
    }

    #[test]
    fn selectors_translate_y_but_keep_dy_as_a_distance() {
        let reg = registry(HIGH);
        for command in [
            "kill @e[y=18446744073709551617.5,dy=-2]",
            "execute in the_nether run kill @e[y=1.5,dy=-2]",
        ] {
            let parsed = dispatcher().parse(command, &reg);
            assert!(parsed.is_valid(), "{command}");
            let Some(Arg::Entity(selector)) = parsed.context.last_child().get("targets") else {
                panic!("missing selector in {command}");
            };
            assert_eq!(selector.pos[1], Some(1.5));
            assert_eq!(selector.delta[1], Some(-2.0));
        }
        assert!(!dispatcher().parse("kill @e[y=1.5]", &reg).is_valid());
    }

    #[test]
    fn execute_forks_cannot_reuse_another_players_local_y() {
        let d = dispatcher();
        let (low, high) = (registry("0"), registry(HIGH));
        for (caller, other, input) in [
            (&low, &high, "execute at B run setblock 1 85 0 stone"),
            (
                &high,
                &low,
                "execute at A run setblock 1 18446744073709551701 0 stone",
            ),
            (
                &low,
                &high,
                "execute at B run execute as @s run fill 1 ~ 0 2 85 0 stone",
            ),
            (
                &low,
                &high,
                "execute at B run clone from the_nether 1 85 0 2 85 0 to overworld 3 85 0",
            ),
            (&low, &high, "execute at B run kill @e[y=85.5,dy=2]"),
            (&low, &high, "execute at B run summon pig 1 85.125 0"),
        ] {
            let parsed = d.parse(input, caller);
            assert!(parsed.is_valid(), "{input}: {:?}", parsed.error());
            let leaf = parsed.context.last_child();
            assert!(d.bind_vertical(leaf, input, caller).is_ok(), "{input}");
            let error = d.bind_vertical(leaf, input, other).unwrap_err();
            assert_eq!(error.key, "argument.pos.outofworld", "{input}");
        }
    }

    #[test]
    fn execute_modifiers_validate_their_own_absolute_positions() {
        let d = dispatcher();
        let (low, high) = (registry("0"), registry(HIGH));
        for modifier in [
            "positioned 1 85 0",
            "if block 1 85 0 stone",
            "store result block 1 85 0 value int 1",
            "as @a[y=85,dy=1]",
        ] {
            let line = format!("execute at B {modifier} run setblock 1 ~ 0 stone");
            let parsed = d.parse(&line, &low);
            assert!(parsed.is_valid(), "{line}: {:?}", parsed.error());
            let stage = std::iter::successors(Some(&parsed.context), |c| c.child.as_deref())
                .find(|c| c.has(modifier.split_ascii_whitespace().next().unwrap()))
                .unwrap();
            assert_eq!(
                d.bind_vertical(stage, &line, &high).unwrap_err().key,
                "argument.pos.outofworld",
                "{line}"
            );
        }
    }

    #[test]
    fn rebinding_uses_the_lexical_y_and_leaves_offsets_and_teleports_alone() {
        let d = dispatcher();
        let (low, high) = (registry("0"), registry(HIGH));
        let input = "execute at B run summon pig ~ 85.125 ~";
        let parsed = d.parse(input, &low);
        let leaf = parsed.context.last_child();
        let bound = d.bind_vertical(leaf, input, &registry("128")).unwrap();
        let Some(Arg::Coords(position)) = bound.get("pos") else {
            panic!("missing summoned position");
        };
        assert_eq!(
            position.position([4.0, 0.0, 8.0], [0.0; 2]),
            [4.0, -42.875, 8.0]
        );
        assert!(d.bind_vertical(leaf, "", &high).is_err());
        for line in [
            "execute at B run setblock 1 ~-1 0 stone",
            "execute at B run setblock ^1 ^2 ^3 stone",
            "execute at B run tp @s 1 85 0",
            "execute at B run teleport 1 85 0",
        ] {
            let parsed = d.parse(line, &low);
            assert!(parsed.is_valid(), "{line}: {:?}", parsed.error());
            let leaf = parsed.context.last_child();
            let rebound = d.bind_vertical(leaf, line, &high).unwrap();
            assert_eq!(rebound.get("pos"), leaf.get("pos"));
            assert_eq!(rebound.get("location"), leaf.get("location"));
        }
    }

    #[test]
    fn teleport_keeps_its_original_destination_token() {
        let reg = registry(HIGH);
        for prefix in ["tp", "teleport @s", "execute as @s run tp @s"] {
            let command = format!("{prefix} 1 -18446744073709551617.125 3");
            let parsed = dispatcher().parse(&command, &reg);
            assert!(parsed.is_valid(), "{command}");
            let location = parsed
                .context
                .last_child()
                .args
                .iter()
                .find(|arg| arg.name == "location")
                .unwrap();
            assert_eq!(
                &parsed.input[location.range.0..location.range.1],
                "1 -18446744073709551617.125 3"
            );
        }
    }

    #[test]
    fn completion_and_validation_share_the_same_frame() {
        let mut reg = registry(HIGH);
        reg.target_block = Some([3, 1, 2]);
        reg.target_point = Some(["3.20".into(), "1.25".into(), "2.50".into()]);
        let suggest = |input: &str| {
            let d = dispatcher();
            d.suggestions(&d.parse(input, &reg), input.len(), &reg)
                .1
                .into_iter()
                .map(|s| s.text)
                .collect::<Vec<_>>()
        };
        assert!(suggest("setblock ").contains(&"3 18446744073709551617 2".into()));
        assert!(suggest("summon pig ").contains(&"3.20 18446744073709551617.25 2.50".into()));
        assert!(suggest("execute in the_nether run setblock ").contains(&"3 1 2".into()));
        reg.vertical_coordinates = None;
        assert_eq!(position(&reg, "setblock 1 64 2 stone", "pos")[1], 64.0);
        assert!(
            !dispatcher()
                .parse("setblock 1 18446744073709551617 2 stone", &reg)
                .is_valid()
        );
    }

    #[test]
    fn configured_limits_and_input_budget_are_enforced_before_narrowing() {
        let bounds = Settings {
            floor: Some((-1i32).into()),
            ceiling: Some(130i32.into()),
            ..Settings::default()
        };
        let axis = projection(
            &BigInt::default(),
            crate::maxless::SHAPE,
            true,
            Some(&bounds),
        );
        for y in ["-1", "130"] {
            assert_eq!(axis.local_y(y, true), Err(VerticalCoordinateError::Outside));
        }
        assert_eq!(axis.local_y("129.99", false), Ok(129.99));
        let huge = format!("1{}", "0".repeat(4095));
        let reg = registry(&huge);
        assert_eq!(
            position(&reg, &format!("setblock ~ {huge} ~ stone"), "pos")[1],
            0.0
        );
        assert!(
            !dispatcher()
                .parse(&format!("setblock ~ 0{huge} ~ stone"), &reg)
                .is_valid()
        );
    }
}
