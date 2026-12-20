//! Full frame messages use Maxless origin v8 or recovery v5. Small messages
//! are sent as-is. A multipart message starts with 0x80, its big-endian length
//! and CRC32. Continuations carry 0x80 | index, on the same ordered channel.
//! Every nonfinal part fills its packet. No prefix is exposed as a message.

use std::time::{Duration, Instant};

use horizon_protocol::packets::custom_payload::MAXLESS_PART_LIMIT;

const PART: u8 = 0x80;
const HEADER: usize = 1 + 4 + 4;
const FIRST: usize = MAXLESS_PART_LIMIT - HEADER;
const BODY: usize = MAXLESS_PART_LIMIT - 1;
const MAX_MESSAGE: usize = crate::maxless::ADDRESS_BYTES + 21; // Largest death record.
const _: () = assert!(MAX_MESSAGE <= FIRST + 127 * BODY);
const TIMEOUT: Duration = Duration::from_secs(30);

pub fn split(bytes: Vec<u8>) -> Vec<Vec<u8>> {
    debug_assert!(matches!(bytes.first(), Some(0..=4)));
    if bytes.len() <= MAXLESS_PART_LIMIT {
        return vec![bytes];
    }
    assert!(bytes.len() <= MAX_MESSAGE);
    let mut first = Vec::with_capacity(MAXLESS_PART_LIMIT);
    first.push(PART);
    first.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    first.extend_from_slice(&crc32fast::hash(&bytes).to_be_bytes());
    first.extend_from_slice(&bytes[..FIRST]);
    let mut parts = Vec::with_capacity(1 + (bytes.len() - FIRST).div_ceil(BODY));
    parts.push(first);
    for body in bytes[FIRST..].chunks(BODY) {
        let mut part = Vec::with_capacity(1 + body.len());
        part.push(PART | parts.len() as u8);
        part.extend_from_slice(body);
        parts.push(part);
    }
    parts
}

struct Partial {
    death: bool,
    total: usize,
    checksum: u32,
    hasher: crc32fast::Hasher,
    bytes: Vec<u8>,
    expires: Instant,
}

impl Partial {
    fn expired(&self) -> bool {
        Instant::now() >= self.expires
    }
}

#[derive(Default)]
pub struct Assembly {
    partial: Option<Partial>,
}

impl Assembly {
    pub fn channel(&self) -> Option<bool> {
        self.partial.as_ref().map(|p| p.death)
    }

    /// The idle connection owner can also check this between packets.
    pub fn expired(&self) -> bool {
        self.partial.as_ref().is_some_and(Partial::expired)
    }

    pub fn push(
        &mut self,
        death: bool,
        data: &[u8],
        limit: usize,
    ) -> crate::Result<Option<Vec<u8>>> {
        // Take first: any rejected packet abandons the entire transfer. Only
        // a validated nonfinal part can put it back.
        let partial = self.partial.take();
        if partial.as_ref().is_some_and(Partial::expired) {
            return Err("Maxless transfer timed out".into());
        }
        if data.is_empty() || data.len() > MAXLESS_PART_LIMIT {
            return Err("Invalid Maxless packet length".into());
        }
        if data[0] < PART {
            if partial.is_some() || data[0] > 4 || data.len() > limit {
                return Err("Invalid or interleaved Maxless message".into());
            }
            return Ok(Some(data.to_vec()));
        }

        let (mut p, body) = if let Some(p) = partial {
            let next = 1 + (p.bytes.len() - FIRST) / BODY;
            if p.death != death
                || p.total > limit
                || usize::from(data[0] - PART) != next
                || data.len() != 1 + BODY.min(p.total - p.bytes.len())
            {
                return Err("Inconsistent or out-of-order Maxless part".into());
            }
            (p, &data[1..])
        } else {
            if data[0] != PART || data.len() != MAXLESS_PART_LIMIT || data[HEADER] > 4 {
                return Err("Invalid first Maxless part".into());
            }
            let total = usize::try_from(u32::from_be_bytes(data[1..5].try_into()?))?;
            if total <= MAXLESS_PART_LIMIT || total > limit.min(MAX_MESSAGE) {
                return Err("Invalid Maxless message length".into());
            }
            let p = Partial {
                death,
                total,
                checksum: u32::from_be_bytes(data[5..9].try_into()?),
                hasher: crc32fast::Hasher::new(),
                bytes: Vec::new(),
                expires: Instant::now() + TIMEOUT,
            };
            (p, &data[HEADER..])
        };

        let end = p.bytes.len() + body.len();
        if end > p.bytes.capacity() {
            // Reserve from bytes received, never from a declaration alone.
            // Capped doubling gives amortized linear copying in long transfers.
            let capacity = end.max(p.bytes.capacity().saturating_mul(2).min(p.total));
            p.bytes.try_reserve_exact(capacity - p.bytes.len())?;
        }
        p.bytes.extend_from_slice(body);
        p.hasher.update(body);
        if end == p.total {
            if p.hasher.finalize() != p.checksum {
                return Err("Mismatched Maxless transfer checksum".into());
            }
            return Ok(Some(p.bytes));
        }
        self.partial = Some(p);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(len: usize, opcode: u8) -> Vec<u8> {
        let mut bytes: Vec<_> = (0..len).map(|i| (i % 251) as u8).collect();
        bytes[0] = opcode;
        bytes
    }

    fn with_total(part: &[u8], total: u32) -> Vec<u8> {
        let mut part = part.to_vec();
        part[1..5].copy_from_slice(&total.to_be_bytes());
        part
    }

    #[test]
    fn exact_wire_bytes_and_round_trip_at_packet_and_body_boundaries() {
        assert_eq!(MAXLESS_PART_LIMIT, 8194);
        for (death, opcode) in (0..=4).flat_map(|op| [(false, op), (true, op)]) {
            for len in [
                1,
                BODY,
                MAXLESS_PART_LIMIT - 1,
                MAXLESS_PART_LIMIT,
                MAXLESS_PART_LIMIT + 1,
                FIRST + BODY - 1,
                FIRST + BODY,
                FIRST + BODY + 1,
            ] {
                let original = message(len, opcode);
                let packets = split(original.clone());
                let mut assembly = Assembly::default();
                if len <= MAXLESS_PART_LIMIT {
                    assert_eq!(packets.as_slice(), std::slice::from_ref(&original));
                } else {
                    assert_eq!(packets.len(), 1 + (len - FIRST).div_ceil(BODY));
                }
                for (i, wire) in packets.iter().enumerate() {
                    if len > MAXLESS_PART_LIMIT {
                        assert_eq!(wire[0], 0x80 | i as u8);
                        if i == 0 {
                            assert_eq!(&wire[1..5], &(len as u32).to_be_bytes());
                            assert_eq!(&wire[5..9], &crc32fast::hash(&original).to_be_bytes());
                            assert_eq!(&wire[9..], &original[..FIRST]);
                        } else {
                            let offset = FIRST + (i - 1) * BODY;
                            assert_eq!(&wire[1..], &original[offset..(offset + BODY).min(len)]);
                        }
                    }
                    let result = assembly.push(death, wire, len).unwrap();
                    if i + 1 == packets.len() {
                        assert_eq!(result.as_deref(), Some(original.as_slice()));
                        assert_eq!(assembly.channel(), None);
                    } else {
                        assert!(result.is_none());
                        assert_eq!(assembly.channel(), Some(death));
                    }
                }
            }
        }
    }

    #[test]
    fn rejects_noncanonical_first_parts_and_invalid_single_messages() {
        let len = MAXLESS_PART_LIMIT + 1;
        let parts = split(message(len, 1));
        let first = &parts[0];
        let mut nested = first.clone();
        nested[HEADER] = PART;
        let mut unknown = first.clone();
        unknown[HEADER] = 5;
        let mut oversized = first.clone();
        oversized.push(0);
        let mut assembly = Assembly::default();
        for invalid in [
            vec![],
            vec![PART],
            vec![5],
            vec![0xff],
            message(len, 2),
            first[..HEADER - 1].to_vec(),
            first[..HEADER].to_vec(),
            first[..first.len() - 1].to_vec(),
            oversized,
            nested,
            unknown,
            with_total(first, MAXLESS_PART_LIMIT as u32),
            with_total(first, u32::MAX),
            with_total(first, (MAX_MESSAGE + 1) as u32),
            parts[1].clone(),
        ] {
            assert!(assembly.push(false, &invalid, len).is_err());
            assert_eq!(assembly.channel(), None);
        }
        assert!(assembly.push(false, &[0], 0).is_err());
        assert!(assembly.push(true, &[0, 1], 1).is_err());
        assert_eq!(assembly.push(false, &[4], 1).unwrap(), Some(vec![4]));
    }

    #[test]
    fn an_interleave_gap_duplicate_or_changed_transfer_aborts_and_can_retry() {
        let len = 3 * BODY + 3;
        let parts = split(message(len, 4));
        let mut short = parts[1].clone();
        short.pop();
        let mut assembly = Assembly::default();
        for (death, bad, limit) in [
            (true, parts[1].clone(), len),
            (false, vec![1], len),
            (true, vec![0], len),
            (false, parts[0].clone(), len),
            (false, parts[2].clone(), len),
            (false, short, len),
            (false, parts[1].clone(), len - 1),
        ] {
            assert!(assembly.push(false, &parts[0], len).unwrap().is_none());
            assert!(assembly.push(death, &bad, limit).is_err());
            assert_eq!(assembly.channel(), None);
            assert!(assembly.push(false, &parts[1], len).is_err());
        }
        // A body fragment of the right length at the right index is still
        // covered by the first part's checksum. Verify a middle substitution.
        let mut changed = parts[1].clone();
        changed[BODY / 2] ^= 1;
        for part in [&parts[0], &changed, &parts[2]] {
            assert!(assembly.push(true, part, len).unwrap().is_none());
        }
        assert!(assembly.push(true, &parts[3], len).is_err());
        assert_eq!(assembly.channel(), None);
        for part in &parts[..3] {
            assert!(assembly.push(true, part, len).unwrap().is_none());
        }
        assert_eq!(
            assembly.push(true, &parts[3], len).unwrap(),
            Some(message(len, 4))
        );
    }

    #[test]
    fn checks_final_length_and_crc_before_exposing_data() {
        let len = MAXLESS_PART_LIMIT + 1;
        let parts = split(message(len, 3));
        let mut longer = parts[1].clone();
        longer.push(0);
        let mut corrupt = parts[1].clone();
        corrupt[1] ^= 1;
        let mut assembly = Assembly::default();
        for last in [&parts[1][..parts[1].len() - 1], &longer, &corrupt] {
            assert!(assembly.push(true, &parts[0], len).unwrap().is_none());
            assert!(assembly.push(true, last, len).is_err());
            assert_eq!(assembly.channel(), None);
        }
    }

    #[test]
    fn a_large_declaration_allocates_from_receipts_and_has_a_fixed_deadline() {
        let len = 3 * BODY;
        let parts = split(message(len, 2));
        let mut assembly = Assembly::default();
        for (i, part) in parts[..2].iter().enumerate() {
            let deadline = assembly.partial.as_ref().map(|p| p.expires);
            let packet = if i == 0 {
                with_total(part, MAX_MESSAGE as u32)
            } else {
                part.to_vec()
            };
            assert!(
                assembly
                    .push(false, &packet, MAX_MESSAGE)
                    .unwrap()
                    .is_none()
            );
            let p = assembly.partial.as_ref().unwrap();
            assert_eq!(p.bytes.len(), FIRST + i * BODY);
            assert!(p.bytes.capacity() <= 2 * p.bytes.len());
            if let Some(started_with) = deadline {
                assert_eq!(p.expires, started_with);
            }
        }
        assert!(!assembly.expired());
        assembly.partial.as_mut().unwrap().expires = Instant::now();
        assert!(assembly.expired());
        assert!(assembly.push(false, &parts[2], MAX_MESSAGE).is_err());
        assert!(!assembly.expired());
        assert_eq!(assembly.channel(), None);
        assert_eq!(assembly.push(true, &[0], 1).unwrap(), Some(vec![0]));
    }

    #[test]
    fn maxless_largest_private_message_fits_exactly_128_ordered_packets() {
        let bytes = message(MAX_MESSAGE, 0);
        let parts = split(bytes.clone());
        assert_eq!(parts.len(), 128);
        let mut assembly = Assembly::default();
        for (i, part) in parts.iter().enumerate() {
            assert_eq!(part[0], 0x80 | i as u8);
            assert!(part.len() <= MAXLESS_PART_LIMIT);
            let result = assembly.push(true, part, MAX_MESSAGE).unwrap();
            if i == 127 {
                assert_eq!(result, Some(bytes.clone()));
            } else {
                assert!(result.is_none());
            }
        }
    }
}
