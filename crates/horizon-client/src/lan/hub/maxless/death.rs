//! The vanilla spawn block is absent if the death is outside the receiving
//! window. Carry the original local block and its exact anchor in that case.
//! Prefix with the receiving frame so a delayed marker can't cross a shift.
use super::{BigInt, C, CustomPayload, Guest, MAXLESS_DEATH_CHANNEL, MAXLESS_WIRE_DIGITS};
use crate::maxless::{SHAPE, STRIDE, projected_death};
use horizon_protocol::packets::custom_payload::{MAXLESS_DEATH_LIMIT, MAXLESS_SIGNED_BYTES};
use std::sync::LazyLock;

const HEADER: usize = 2 + 3 * 4;

fn valid_origin(origin: &BigInt) -> bool {
    static LIMIT: LazyLock<BigInt> =
        LazyLock::new(|| BigInt::from(10u8).pow(MAXLESS_WIRE_DIGITS as u32));
    origin.magnitude() < LIMIT.magnitude() && (origin % STRIDE) == BigInt::default()
}

pub(super) fn packet(g: &Guest) -> Option<C> {
    let frame = g.maxless_origin.as_ref()?;
    let origin = g.maxless_death_origin.as_ref()?;
    let (dimension, pos) = g.last_death.as_ref()?;
    if dimension != "minecraft:overworld"
        || !SHAPE.contains_y(pos[1])
        || g.projected_last_death().is_some()
    {
        return None;
    }
    Some(C::CustomPayload(CustomPayload {
        channel: MAXLESS_DEATH_CHANNEL.into(),
        data: encode(frame, origin, *pos)?,
    }))
}

// Big-endian u16 frame length, three big-endian i32 coordinates, then two
// minimal signed two's-complement integers. No decimal expansion on the wire.
fn encode(frame: &BigInt, origin: &BigInt, pos: [i32; 3]) -> Option<Vec<u8>> {
    if !valid_origin(frame) || !valid_origin(origin) {
        return None;
    }
    let frame = frame.to_signed_bytes_be();
    let origin = origin.to_signed_bytes_be();
    let size = HEADER + frame.len() + origin.len();
    if size > MAXLESS_DEATH_LIMIT {
        return None;
    }
    let mut data = Vec::with_capacity(size);
    data.extend_from_slice(&u16::try_from(frame.len()).ok()?.to_be_bytes());
    for value in pos {
        data.extend_from_slice(&value.to_be_bytes());
    }
    data.extend_from_slice(&frame);
    data.extend_from_slice(&origin);
    Some(data)
}

/// Accept only the exact frame just announced by Join, and only a block
/// that could not already have been supplied through vanilla SpawnInfo.
pub fn decode_death(data: &[u8], frame: &BigInt) -> Option<(BigInt, [i32; 3])> {
    if data.len() > MAXLESS_DEATH_LIMIT || !valid_origin(frame) {
        return None;
    }
    let (header, integers) = data.split_first_chunk::<HEADER>()?;
    let len = usize::from(u16::from_be_bytes([header[0], header[1]]));
    let (target, source) = integers.split_at_checked(len)?;
    if !(1..=MAXLESS_SIGNED_BYTES).contains(&source.len()) || target != frame.to_signed_bytes_be() {
        return None;
    }
    let origin = BigInt::from_signed_bytes_be(source);
    if !valid_origin(&origin) || source != origin.to_signed_bytes_be() {
        return None;
    }
    let mut pos = [0; 3];
    let (words, _) = header[2..].as_chunks::<4>();
    for (coord, &bytes) in pos.iter_mut().zip(words) {
        *coord = i32::from_be_bytes(bytes);
    }
    let point = ("minecraft:overworld".to_owned(), pos);
    if !SHAPE.contains_y(pos[1])
        || projected_death(Some(&point), Some(&origin), Some(frame)).is_some()
    {
        return None;
    }
    Some((origin, pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_full_width_origins_fit_without_losing_either_sign_or_the_low_bits() {
        let limit = BigInt::from(10u8).pow(MAXLESS_WIRE_DIGITS as u32);
        let frame = &limit - 128;
        let death = -&limit + 256;
        let pos = [-29_999_999, 447, 6];
        let data = encode(&frame, &death, pos).unwrap();
        assert!(data.len() <= MAXLESS_WIRE_DIGITS + 2);
        let (origin, block) = decode_death(&data, &frame).unwrap();
        assert_eq!((&origin, block), (&death, pos));
        assert_eq!(
            projected_death(
                Some(&("minecraft:overworld".to_owned(), block)),
                Some(&origin),
                Some(&(&death + 128)),
            )
            .unwrap()
            .1,
            [-29_999_999, 319, 6]
        );
        assert!(encode(&limit, &death, pos).is_none());
        assert!(encode(&frame, &-&limit, pos).is_none());
        // The extra digit still fits the byte budget. The receiver must
        // independently reject it, including on replay.
        let mut oversized = data;
        oversized.truncate(HEADER + frame.to_signed_bytes_be().len());
        oversized.extend_from_slice(&limit.to_signed_bytes_be());
        assert!(oversized.len() <= MAXLESS_DEATH_LIMIT);
        assert!(decode_death(&oversized, &frame).is_none());
    }

    #[test]
    fn death_markers_reject_ambiguous_stale_and_locally_reachable_points() {
        // Receiving frame 0, block (1,100,-3), recorded frame -1024.
        let valid = [
            0, 1, 0, 0, 0, 1, 0, 0, 0, 100, 255, 255, 255, 253, 0, 252, 0,
        ];
        let zero = BigInt::default();
        assert_eq!(
            decode_death(&valid, &zero),
            Some(((-1024).into(), [1, 100, -3]))
        );
        assert!(decode_death(&valid, &128.into()).is_none());
        for len in 0..valid.len() {
            assert!(decode_death(&valid[..len], &zero).is_none());
        }
        for bytes in [
            &[255, 252, 0][..], // redundant sign
            &[0, 4, 0],         // redundant zero
            &[252, 1],          // misaligned
            &[128],             // -128 projects to -28 in the receiving frame
            &[0],
        ] {
            assert!(decode_death(&[&valid[..15], bytes].concat(), &zero).is_none());
        }
        let mut invalid = valid;
        invalid[..2].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(decode_death(&invalid, &zero).is_none());
        invalid = valid;
        invalid[6..10].copy_from_slice(&448_i32.to_be_bytes());
        assert!(decode_death(&invalid, &zero).is_none());
        let mut noncanonical = valid.to_vec();
        noncanonical[1] = 2;
        noncanonical.insert(14, 0);
        assert!(decode_death(&noncanonical, &zero).is_none());
        assert!(decode_death(&vec![0; MAXLESS_DEATH_LIMIT + 1], &zero).is_none());
    }
}
