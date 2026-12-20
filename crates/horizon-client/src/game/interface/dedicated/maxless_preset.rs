//! Only a deliberate level-type selection consumes Maxless settings. Use the
//! server's lossless JSON reader for heights, including unquoted large integers.
use horizon_client::{
    Result,
    maxless::{Settings, integer},
    server::json::Json,
};

pub(super) fn settings(json: &Json, structures: bool) -> Result<Settings> {
    let Json::Object(fields) = json else {
        return Err("Maxless generator-settings must be a JSON object".into());
    };
    let mut recipe = Settings {
        structures,
        ..Default::default()
    };
    for (field, value) in fields {
        let number = || match value {
            Json::String(s) | Json::Number(s) => Ok(s.as_str()),
            _ => Err(format!("Maxless {field} must be a signed decimal integer")),
        };
        let boundary = || -> Result<_> {
            if matches!(value, Json::Null) {
                return Ok(None);
            }
            Ok(Some(integer(number()?)?))
        };
        match field.as_str() {
            "floor" => recipe.floor = boundary()?,
            "ceiling" => recipe.ceiling = boundary()?,
            "spacing" => recipe.spacing = number()?.parse()?,
            _ => return Err(format!("Unknown Maxless generator setting {field}").into()),
        }
    }
    recipe.validate()?;
    Ok(recipe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::server::json;

    #[test]
    fn dedicated_bounds_keep_every_digit_and_respect_structure_settings() {
        let fields = json::parse(
            r#"{"floor":-9223372036854775809,"ceiling":"18446744073709551617","spacing":512}"#,
            true,
        )
        .unwrap();
        let got = settings(&fields, false).unwrap();
        assert_eq!(got.floor, Some(integer("-9223372036854775809").unwrap()));
        assert_eq!(got.ceiling, Some(integer("18446744073709551617").unwrap()));
        assert_eq!(got.spacing, 512);
        assert!(!got.structures);
        let fields = json::parse(r#"{"floor":null,"ceiling":null}"#, true).unwrap();
        assert_eq!(settings(&fields, true).unwrap(), Settings::default());
    }

    #[test]
    fn malformed_server_settings_do_not_silently_select_default_terrain() {
        for input in [
            r#"{"floor":1}"#,
            r#"{"floor":-1.2}"#,
            r#"{"spacing":true}"#,
            r#"{"spacing":127}"#,
            r#"{"ceiling":90}"#,
            r#"{"ceiling":1e6}"#,
            r#"{"spacign":512}"#,
        ] {
            assert!(
                settings(&json::parse(input, true).unwrap(), true).is_err(),
                "{input}"
            );
        }
    }
}
