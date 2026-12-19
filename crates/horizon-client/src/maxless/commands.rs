//! Translate absolute command coordinates in the active Maxless frame. The
//! Brigadier layer handles syntax, relative/local positions and dimensions.
use super::{BigInt, Settings, global_y, integer, split_y};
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
        } else if let Some(whole) = text.strip_suffix('.') {
            (integer(whole).map_err(|_| Invalid)?, 0.0)
        } else if let Some(fraction) = text.strip_prefix('.').filter(|s| s.len() <= 12) {
            split_y(&format!("0.{fraction}")).map_err(|_| Invalid)?
        } else if let Some(fraction) = text.strip_prefix("-.").filter(|s| s.len() <= 12) {
            split_y(&format!("-0.{fraction}")).map_err(|_| Invalid)?
        } else {
            split_y(text).map_err(|_| Invalid)?
        };
        if self.settings.as_ref().is_some_and(|s| !s.contains(&y)) {
            return Err(Outside);
        }
        let local = i32::try_from(y - &self.origin).map_err(|_| Outside)?;
        if !self.shape.contains_y(local) {
            return Err(Outside);
        }
        Ok(f64::from(local) + fraction)
    }

    fn global_y(&self, local: f64, decimals: usize) -> String {
        global_y(&self.origin, local, decimals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{Arg, Registries, args::Coordinates, vanilla::dispatcher};

    const HIGH: &str = "18446744073709551616";

    fn registry(origin: &str) -> Registries {
        let mut reg = Registries {
            permission: 4,
            summonable: vec!["minecraft:pig".into()],
            entity_types: vec!["minecraft:pig".into()],
            vertical_coordinates: Some(projection(
                &integer(origin).unwrap(),
                LevelShape::OVERWORLD,
                true,
                None,
            )),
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
    fn adjacent_blocks_keep_distinct_addresses_beyond_u64() {
        let reg = registry(HIGH);
        let fill = "fill 3 18446744073709551617 -5 3 18446744073709551618 -5 stone";
        assert_eq!(position(&reg, fill, "from"), [3.0, 1.0, -5.0]);
        assert_eq!(position(&reg, fill, "to"), [3.0, 2.0, -5.0]);
        assert_eq!(
            position(&reg, "setblock 1 18446744073709551552 2 stone", "pos")[1],
            -64.0
        );
        assert_eq!(
            position(&reg, "data get block 1 18446744073709551935 2", "targetPos")[1],
            319.0
        );
        for command in [
            "setblock 1 18446744073709551551 2 stone", // -65
            "setblock 1 18446744073709551936 2 stone", // 320
            "setblock 1 18446744073709551617.0 2 stone",
            "setblock 1 32 2 stone",
            "setblock 18446744073709551617 ~ ~ stone",
            "summon pig 0 18446744073709551936.01 0",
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
            LevelShape::OVERWORLD,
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
