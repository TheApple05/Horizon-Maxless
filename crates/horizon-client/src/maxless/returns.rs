//! F3+C can copy a position outside the ordinary command input budget.
//! Recognize just a literal, absolute, self-only return. This is also
//! the client's allow-list for staging a long paste before pressing Enter.
//! The server still checks the command, permissions, target and world.
use super::{ADDRESS_BYTES, BigInt, abbreviated_y, split_digits};

const OVERWORLD: &str = "execute in minecraft:overworld run tp @s ";
const CURRENT: &str = "tp @s ";
// log10(2) < 30103/100000. The signed-byte check, not the decimal width,
// decides whether the possibly negative block is representable.
const DIGITS: usize = (ADDRESS_BYTES * 8 - 1) * 30103 / 100000 + 1;

struct Return<'a> {
    before: &'a str,
    raw: &'a str,
    after: &'a str,
    block: BigInt,
    fraction: f64,
}

fn number(text: &str) -> Option<f64> {
    if text.len() > 32 {
        return None;
    }
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, rest) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(rest.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok()
}

fn parse(input: &str) -> Option<Return<'_>> {
    let input = input.strip_prefix('/').unwrap_or(input);
    // Include the slash when checking the ordinary EditBox capacity.
    if input.len() < 256 || input.len() > DIGITS + 256 || !input.is_ascii() {
        return None;
    }
    let args = input
        .strip_prefix(OVERWORLD)
        .or_else(|| input.strip_prefix(CURRENT))?;
    let mut parts = args.split(' ');
    let x = parts.next()?;
    let raw = parts.next()?;
    let z = parts.next()?;
    for axis in [x, z] {
        if !(-30_000_000.0..30_000_000.0).contains(&number(axis)?) {
            return None;
        }
    }
    if let Some(yaw) = parts.next() {
        if !(number(yaw)? as f32).is_finite()
            || !(-90.0..=90.0).contains(&number(parts.next()?)?)
            || parts.next().is_some()
        {
            return None;
        }
    }
    let (block, fraction) = split_digits(raw, DIGITS).ok()?;
    if block.to_signed_bytes_be().len() > ADDRESS_BYTES {
        return None;
    }
    let start = input.len() - args.len() + x.len() + 1;
    Some(Return {
        before: &input[..start],
        raw,
        after: &input[start + raw.len()..],
        block,
        fraction,
    })
}

/// A short, non-executable display of the exact command. Never submit this
/// preview itself. Include X, Z and both angles so a dropped tail is visible.
pub fn return_preview(input: &str) -> Option<String> {
    let pose = parse(input)?;
    Some(format!(
        "/{}{}{}",
        pose.before,
        abbreviated_y(pose.raw)?,
        pose.after
    ))
}

/// Require the command parser's exact Y token to agree with the approved
/// literal. A wrapper, selector expansion or another target gets no extension.
pub(super) fn exact_y(input: Option<&str>, raw: &str) -> Option<(BigInt, f64)> {
    let pose = parse(input?)?;
    (pose.raw == raw).then_some((pose.block, pose.fraction))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxless::{INPUT_DIGITS, Window, position_y};

    #[test]
    fn maxless_return_preview_keeps_the_pose_beyond_the_chat_cutoff() {
        let y = format!("{}.12500", "9".repeat(200));
        let command = format!("/{OVERWORLD}0.50 {y} 12345.50 90.00 -30.00");
        assert!(command[..256].ends_with(" 12"));
        let preview = return_preview(&command).unwrap();
        assert!(preview.starts_with(&format!("/{OVERWORLD}0.50 ")));
        assert!(preview.ends_with(".12500 12345.50 90.00 -30.00"));
        assert!(preview.len() < 256);
        assert_eq!(
            return_preview(&command[1..]).as_deref(),
            Some(preview.as_str())
        );
        assert!(return_preview(&preview).is_none());
        for bad in [
            command.replace("@s", "@a"),
            command.replace("minecraft:overworld", "minecraft:the_end"),
            command.replace("0.50 ", "~ "),
            command.replace(" 90.00 ", " NaN "),
            command.replace("12345.50", "30000000"),
            command.replace("-30.00", "-91"),
            command.replace(".12500", ".1250012345678"),
            format!("{command} run say unsafe"),
            format!("{command}\nsay unsafe"),
            format!("/{command}"),
        ] {
            assert!(return_preview(&bad).is_none());
        }
    }

    #[test]
    fn maxless_exact_return_survives_carry_and_both_signed_extremes() {
        let world = Window::new(Default::default()).unwrap();
        let h = BigInt::from(1) << (8 * ADDRESS_BYTES - 1);
        let carry = BigInt::from(10u8).pow(INPUT_DIGITS as u32);
        assert_eq!(h.to_string().len(), DIGITS);
        for block in [&h - 1, -&h, carry.clone(), -carry - 1] {
            let raw = position_y(&block, 0.125);
            let command = format!("{OVERWORLD}0.50 {raw} 2.50 0.00 0.00");
            let (base, feet) = world
                .destination(Some(&raw), 0., false, Some(&command))
                .unwrap();
            assert_eq!(position_y(&base, feet), raw);
            assert!(world.destination(Some(&raw), 0., false, None).is_err());
            assert!(exact_y(Some(&command), "0").is_none());
            assert!(return_preview(&format!("/{CURRENT}1.5 {raw} 1.5")).is_some());
        }
        for raw in [
            h.to_string(),
            format!("-{h}.000001"),
            "1".repeat(DIGITS + 1),
        ] {
            let command = format!("{CURRENT}1 {raw} 1");
            assert!(return_preview(&command).is_none());
            assert!(
                world
                    .destination(Some(&raw), 0., false, Some(&command))
                    .is_err()
            );
        }
    }
}
