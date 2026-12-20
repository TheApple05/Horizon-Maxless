//! F3+C can copy a position outside the ordinary command input budget.
//! Recognize just a literal, absolute, self-only return. This is also
//! the client's allow-list for staging a long paste before pressing Enter.
//! The server still checks the command, permissions, target and world.
use super::{BigInt, abbreviated_y, split_digits};

const OVERWORLD: &str = "execute in minecraft:overworld run tp @s ";
const CURRENT: &str = "tp @s ";
// ChatCommand uses Str (32,767 UTF-16 units). Reserve 256 for the slash,
// dimension, signs, fraction and pose. This is an ASCII-only grammar.
pub(super) const DIGITS: usize = 32_767 - 256;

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

/// Absolute self-teleport only. Check the complete source text again at
/// execution, including any selectors, wrappers, extra words or suffixes.
fn literal(input: &str) -> Option<(&str, &str, &str)> {
    let input = input.strip_prefix('/').unwrap_or(input);
    if input.len() > DIGITS + 256 || !input.is_ascii() {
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
    if let Some(yaw) = parts.next()
        && (!(number(yaw)? as f32).is_finite()
            || !(-90.0..=90.0).contains(&number(parts.next()?)?)
            || parts.next().is_some())
    {
        return None;
    }
    let start = input.len() - args.len() + x.len() + 1;
    Some((&input[..start], raw, &input[start + raw.len()..]))
}

fn parse(input: &str) -> Option<Return<'_>> {
    let (before, raw, after) = literal(input)?;
    // Include the slash when checking the ordinary EditBox capacity.
    if before.len() + raw.len() + after.len() < 256 {
        return None;
    }
    let (block, fraction) = split_digits(raw, DIGITS).ok()?;
    Some(Return {
        before,
        raw,
        after,
        block,
        fraction,
    })
}

/// A small, explicit address, e.g. #2^207+270.125 or #-2^207-12.
/// Checking the syntax during completion never constructs a big integer.
pub(super) struct Power<'a> {
    negative: bool,
    exponent: usize,
    offset: &'a str,
}

impl<'a> Power<'a> {
    pub(super) fn parse(token: &'a str) -> Option<Self> {
        if token.len() > 32 {
            return None;
        }
        let signed = token.strip_prefix('#')?;
        let body = signed
            .strip_prefix('-')
            .unwrap_or(signed)
            .strip_prefix("2^")?;
        let cut = body.find(['+', '-']).unwrap_or(body.len());
        let (power, tail) = body.split_at(cut);
        let digits = |n: &str| {
            !n.is_empty()
                && (!n.starts_with('0') || n.len() == 1)
                && n.bytes().all(|b| b.is_ascii_digit())
        };
        if !digits(power) {
            return None;
        }
        let exponent = power.parse().ok()?;
        // Largest power admitted for both signs with room for either offset.
        if exponent > super::ADDRESS_BYTES * 8 - 2 {
            return None;
        }
        let offset = if tail.is_empty() {
            "0"
        } else {
            let unsigned = &tail[1..];
            let whole = if let Some((whole, fraction)) = unsigned.split_once('.') {
                if !(1..=12).contains(&fraction.len())
                    || !fraction.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                whole
            } else {
                unsigned
            };
            if !digits(whole) || whole.parse::<u16>().is_err() {
                return None;
            }
            tail.strip_prefix('+').unwrap_or(tail)
        };
        Some(Self {
            negative: signed.starts_with('-'),
            exponent,
            offset,
        })
    }
}

/// Allocation happens only for the exact, permission-checked command.
/// The parser's placeholder is never a coordinate or a rounded fallback.
pub(super) fn power_y(command: Option<&str>, raw: &str) -> Option<(BigInt, f64)> {
    if literal(command?)?.1 != raw {
        return None;
    }
    let p = Power::parse(raw)?;
    let (offset, fraction) = split_digits(p.offset, 5).ok()?;
    let base = BigInt::from(1u8) << p.exponent;
    let block = if p.negative {
        offset - base
    } else {
        offset + base
    };
    Some((block, fraction))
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
    fn maxless_power_addresses_bind_the_complete_literal_before_the_shift() {
        let world = Window::new(Default::default()).unwrap();
        for (token, base, offset, fraction) in [
            ("#2^0", 1i64, 0, 0.0),
            ("#-2^0+0.5", -1, 0, 0.5),
            ("#-2^207-12.875", -1, -13, 0.125),
            ("#2^207+270.125", 1, 270, 0.125),
            ("#2^207-0.125", 1, -1, 0.875),
        ] {
            let input = format!("tp @s 0.5 {token} -12.5 90 -30");
            let (origin, local) = world
                .destination(Some(token), f64::INFINITY, false, Some(&input))
                .unwrap();
            let bits: usize = if token.contains("^207") { 207 } else { 0 };
            let expected = (BigInt::from(base) << bits) + offset;
            assert_eq!(origin + local.floor() as i32, expected);
            assert_eq!(local.fract(), fraction);
            assert!(return_preview(&input).is_none());
            for bad in [
                input.replace("@s", "@a"),
                input.replace(token, "#2^4"),
                input.replace("0.5 ", "~ "),
                format!("execute as @a run {input}"),
                format!("{input} extra"),
            ] {
                assert!(
                    world
                        .destination(Some(token), f64::INFINITY, false, Some(&bad))
                        .is_err(),
                    "{bad}"
                );
            }
        }
        for token in [
            "2^207",
            "#2^",
            "#2^+1",
            "#2^01",
            "#2^-2",
            "#2^207.5",
            "#2^207+",
            "#2^207--4",
            "#2^207-00",
            "#2^207+.5",
            "#2^207+2.",
            "#2^207+65536",
            "#2^207-65536",
            "#2^207+0.1234567890123",
            "#-2^207+1-2",
            "#-2^8388607",
            "#2^8388608",
            "#2^18446744073709551616",
            "#2^2+２",
            "#2^1e6",
        ] {
            assert!(Power::parse(token).is_none(), "{token}");
        }
        let mut capped = world;
        capped.settings.floor = Some((-500i32).into());
        capped.settings.ceiling = Some(500i32.into());
        for token in ["#2^9", "#-2^9"] {
            let line = format!("tp @s 0 {token} 0");
            assert!(
                capped
                    .destination(Some(token), f64::INFINITY, false, Some(&line))
                    .is_err()
            );
        }
    }

    #[test]
    fn maxless_largest_shorthand_retains_room_for_both_offset_signs() {
        let exponent = crate::maxless::ADDRESS_BYTES * 8 - 2;
        for (sign, scale) in [("", 1i32), ("-", -1)] {
            let base = BigInt::from(scale) << exponent;
            for (suffix, low, fraction) in [("-65535.875", -65536, 0.125), ("+65535.5", 65535, 0.5)]
            {
                let token = format!("#{sign}2^{exponent}{suffix}");
                let command = format!("{OVERWORLD}0 {token} 0");
                let (target, part) = power_y(Some(&command), &token).unwrap();
                assert_eq!(&target - &base, BigInt::from(low));
                assert_eq!(part, fraction);
                assert_eq!(
                    target.to_signed_bytes_be().len(),
                    crate::maxless::ADDRESS_BYTES
                );
            }
        }
    }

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
        let h = BigInt::from(10u8).pow((DIGITS - 1) as u32);
        let carry = BigInt::from(10u8).pow(INPUT_DIGITS as u32);
        assert_eq!(h.to_string().len(), DIGITS);
        for block in [&h + 1, -&h, carry.clone(), -carry - 1] {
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
            format!("{h}0"),
            format!("-{h}0.000001"),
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
