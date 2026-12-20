//! Maxless v6 multipart payloads. Ordinary messages are sent verbatim. A part
//! carries 0xf6, the total length (u64), CRC32 (u32), byte offset (u64), then
//! the body. All integers are big-endian. Every nonfinal part fills its packet.

use std::time::{Duration, Instant};

use horizon_protocol::packets::custom_payload::MAXLESS_PART_LIMIT;

const PART: u8 = 0xf6;
const HEADER: usize = 1 + 8 + 4 + 8;
const BODY: usize = MAXLESS_PART_LIMIT - HEADER;
const TIMEOUT: Duration = Duration::from_secs(30);

pub fn split(bytes: Vec<u8>) -> Vec<Vec<u8>> {
    debug_assert!(matches!(bytes.first(), Some(0..=4)));
    if bytes.len() <= MAXLESS_PART_LIMIT {
        return vec![bytes];
    }
    let total = (bytes.len() as u64).to_be_bytes();
    let crc = crc32fast::hash(&bytes).to_be_bytes();
    bytes
        .chunks(BODY)
        .enumerate()
        .map(|(index, body)| {
            let offset = (index * BODY) as u64;
            let mut part = Vec::with_capacity(HEADER + body.len());
            part.push(PART);
            part.extend_from_slice(&total);
            part.extend_from_slice(&crc);
            part.extend_from_slice(&offset.to_be_bytes());
            part.extend_from_slice(body);
            part
        })
        .collect()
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
        if data[0] != PART {
            if partial.is_some() || data[0] > 4 || data.len() > limit {
                return Err("Invalid or interleaved Maxless message".into());
            }
            return Ok(Some(data.to_vec()));
        }

        let (header, body) = data
            .split_first_chunk::<HEADER>()
            .ok_or("Incomplete Maxless part header")?;
        let total = usize::try_from(u64::from_be_bytes(header[1..9].try_into()?))?;
        let checksum = u32::from_be_bytes(header[9..13].try_into()?);
        let offset = usize::try_from(u64::from_be_bytes(header[13..21].try_into()?))?;
        if total <= MAXLESS_PART_LIMIT
            || total > limit
            || offset >= total
            || body.len() != BODY.min(total - offset)
        {
            return Err("Invalid Maxless part size or offset".into());
        }
        let mut p = if let Some(p) = partial {
            if p.death != death
                || p.total != total
                || p.checksum != checksum
                || offset != p.bytes.len()
            {
                return Err("Inconsistent or out-of-order Maxless part".into());
            }
            p
        } else {
            if offset != 0 || !matches!(body.first(), Some(0..=4)) {
                return Err("Invalid first Maxless part".into());
            }
            Partial {
                death,
                total,
                checksum,
                hasher: crc32fast::Hasher::new(),
                bytes: Vec::new(),
                expires: Instant::now() + TIMEOUT,
            }
        };

        let end = offset + body.len(); // body is at most total - offset
        if end > p.bytes.capacity() {
            // Reserve from bytes received, never from a declaration alone.
            // Capped doubling gives amortized linear copying in long transfers.
            let capacity = end.max(p.bytes.capacity().saturating_mul(2).min(total));
            p.bytes.try_reserve_exact(capacity - p.bytes.len())?;
        }
        p.bytes.extend_from_slice(body);
        p.hasher.update(body);
        if end == total {
            if p.hasher.finalize() != checksum {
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

    fn with_total(part: &[u8], total: u64) -> Vec<u8> {
        let mut part = part.to_vec();
        part[1..9].copy_from_slice(&total.to_be_bytes());
        part
    }

    fn with_offset(part: &[u8], offset: u64) -> Vec<u8> {
        let mut part = part.to_vec();
        part[13..21].copy_from_slice(&offset.to_be_bytes());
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
                2 * BODY - 1,
                2 * BODY,
                2 * BODY + 1,
            ] {
                let original = message(len, opcode);
                let packets = split(original.clone());
                let mut assembly = Assembly::default();
                if len <= MAXLESS_PART_LIMIT {
                    assert_eq!(packets.as_slice(), std::slice::from_ref(&original));
                } else {
                    assert_eq!(packets.len(), len.div_ceil(BODY));
                }
                for (i, wire) in packets.iter().enumerate() {
                    if len > MAXLESS_PART_LIMIT {
                        let offset = i * BODY;
                        let end = (offset + BODY).min(len);
                        assert_eq!(wire.len(), HEADER + end - offset);
                        assert_eq!(wire[0], 0xf6);
                        assert_eq!(&wire[1..9], &(len as u64).to_be_bytes());
                        assert_eq!(&wire[9..13], &crc32fast::hash(&original).to_be_bytes());
                        assert_eq!(&wire[13..21], &(offset as u64).to_be_bytes());
                        assert_eq!(&wire[21..], &original[offset..end]);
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
            with_total(first, MAXLESS_PART_LIMIT as u64),
            with_total(first, u64::MAX),
            with_offset(first, 1),
            with_offset(first, u64::MAX),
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
        let other = split(message(len, 3));
        let mut assembly = Assembly::default();
        for (death, bad, limit) in [
            (true, parts[1].clone(), len),
            (false, vec![1], len),
            (true, vec![0], len),
            (false, parts[0].clone(), len),
            (false, parts[2].clone(), len),
            (false, with_offset(&parts[1], BODY as u64 - 1), len),
            (false, with_total(&parts[1], len as u64 + 1), len + 1),
            (false, other[1].clone(), len),
            (false, parts[1].clone(), len - 1),
        ] {
            assert!(assembly.push(false, &parts[0], len).unwrap().is_none());
            assert!(assembly.push(death, &bad, limit).is_err());
            assert_eq!(assembly.channel(), None);
            assert!(assembly.push(false, &parts[1], len).is_err());
        }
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
        corrupt[HEADER] ^= 1;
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
            assert!(
                assembly
                    .push(false, &with_total(part, usize::MAX as u64), usize::MAX)
                    .unwrap()
                    .is_none()
            );
            let p = assembly.partial.as_ref().unwrap();
            assert_eq!(p.bytes.len(), (i + 1) * BODY);
            assert!(p.bytes.capacity() <= (i + 1) * BODY * 2);
            if let Some(started_with) = deadline {
                assert_eq!(p.expires, started_with);
            }
        }
        assert!(!assembly.expired());
        assembly.partial.as_mut().unwrap().expires = Instant::now();
        assert!(assembly.expired());
        assert!(
            assembly
                .push(false, &with_total(&parts[2], usize::MAX as u64), usize::MAX)
                .is_err()
        );
        assert!(!assembly.expired());
        assert_eq!(assembly.channel(), None);
        assert_eq!(assembly.push(true, &[0], 1).unwrap(), Some(vec![0]));
    }
}
