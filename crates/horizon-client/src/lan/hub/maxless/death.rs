//! The vanilla spawn block is absent if the death is outside the receiving
//! window. Bind the supplement to the immediately preceding Join so it only
//! needs its own anchor. Never include another player's death in a broadcast.
use super::{BigInt, Guest, check};
use crate::maxless::{SHAPE, check_frame, projected_death, wire};

const HEADER: usize = 1 + 4 + 4 + 3 * 4;

pub(super) fn packet(g: &Guest) -> Option<Vec<u8>> {
    let frame = g.maxless_origin.as_ref()?;
    let origin = g.maxless_death_origin.as_ref()?;
    let (dimension, pos) = g.last_death.as_ref()?;
    if dimension != "minecraft:overworld"
        || !SHAPE.contains_y(pos[1])
        || g.projected_last_death().is_some()
    {
        return None;
    }
    encode(g.teleport_counter, frame, origin, *pos)
}

fn encode(join: i32, frame: &BigInt, origin: &BigInt, pos: [i32; 3]) -> Option<Vec<u8>> {
    check_frame(frame).ok()?;
    check_frame(origin).ok()?;
    let source = wire::encode(origin);
    let mut data = Vec::with_capacity(HEADER + source.len());
    data.push(0);
    data.extend(join.to_be_bytes());
    data.extend(check(frame));
    for value in pos {
        data.extend(value.to_be_bytes());
    }
    data.extend(source);
    Some(data)
}

pub fn decode_death(data: &[u8], join: i32, frame: &BigInt) -> Option<(BigInt, [i32; 3])> {
    let (header, source) = data.split_first_chunk::<HEADER>()?;
    if header[0] != 0 || header[1..5] != join.to_be_bytes() || header[5..9] != check(frame) {
        return None;
    }
    let origin = wire::decode(source)?;
    check_frame(&origin).ok()?;
    let mut pos = [0; 3];
    let (words, _) = header[9..].as_chunks::<4>();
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
    use crate::{lan::hub::maxless::parts, maxless::ADDRESS_BYTES};
    use horizon_protocol::packets::custom_payload::MAXLESS_PART_LIMIT;

    #[test]
    fn two_wide_origins_do_not_share_one_slot_or_drop_the_low_bits() {
        let limit = BigInt::from(1u8) << (8 * MAXLESS_PART_LIMIT * 2 - 1);
        let frame = &limit - 512;
        // An imported address outside the short signed-power family.
        let death = -&limit + (BigInt::from(1) << 230usize) + 256;
        let pos = [-29_999_999, 447, 6];
        let data = encode(413, &frame, &death, pos).unwrap();
        assert_eq!(
            data.len(),
            HEADER + (&death >> 4usize).to_signed_bytes_be().len()
        );
        let mut receiver = parts::Assembly::default();
        let parts = parts::split(data);
        assert_eq!(parts.len(), 3);
        let mut complete = None;
        for part in parts {
            assert!(complete.is_none());
            complete = receiver.push(true, &part, ADDRESS_BYTES + HEADER).unwrap();
        }
        let data = complete.unwrap();
        let (origin, block) = decode_death(&data, 413, &frame).unwrap();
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
        assert!(decode_death(&data, 412, &frame).is_none());
        assert!(decode_death(&data, 413, &(&frame + 16)).is_none());
    }

    #[test]
    fn death_markers_reject_ambiguous_stale_and_locally_reachable_points() {
        let zero = BigInt::default();
        let mut valid = encode(3, &zero, &(-1024).into(), [1, 100, -3]).unwrap();
        assert_eq!(
            decode_death(&valid, 3, &zero),
            Some(((-1024).into(), [1, 100, -3]))
        );
        assert!(decode_death(&valid, 3, &128.into()).is_none());
        for len in 0..valid.len() {
            assert!(decode_death(&valid[..len], 3, &zero).is_none());
        }
        for bytes in [
            &[255, 252, 0][..], // redundant sign
            &[0, 4, 0],         // redundant zero
            &[0, 0, 1, 0],      // truncated power
            &[128],             // -128 projects to -28 in the receiving frame
            &[0],
        ] {
            assert!(decode_death(&[&valid[..HEADER], bytes].concat(), 3, &zero).is_none());
        }
        valid[0] = 1;
        assert!(decode_death(&valid, 3, &zero).is_none());
        valid[0] = 0;
        valid[13..17].copy_from_slice(&448_i32.to_be_bytes());
        assert!(decode_death(&valid, 3, &zero).is_none());
    }
}
