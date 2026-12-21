//! Directional discard-fallback limits for configuration and play custom payloads.
//! Existing registered engine channels retain their own codec constraints.
mod registry;
pub use registry::{PayloadCodecs, PayloadFlow, PayloadProtocol};

// Generated retained-allocation traversals; regenerate with protocol-retained-gen.
impl crate::retained::OwnedHeap for CustomPayload {
    fn owned_heap_bytes(&self) -> usize {
        let Self { channel, data } = self;
        0usize
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(channel))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(data))
    }
}
impl crate::retained::OwnedHeap for PayloadTooLarge {
    fn owned_heap_bytes(&self) -> usize {
        let Self { id, size, limit } = self;
        0usize
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(id))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(size))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(limit))
    }
}
// End generated retained traversals.

#[cfg(test)]
#[path = "custom_payload/registry_tests.rs"]
mod registry_tests;

use crate::{
    Error, Result,
    buf::{Codec, Ident, Reader, Writer},
};

/// Exact application bytes following a namespaced channel identifier.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomPayload {
    pub channel: String,
    pub data: Vec<u8>,
}

/// Details of a directional payload size refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadTooLarge {
    pub id: String,
    pub size: usize,
    pub limit: usize,
}

/// ServerboundCustomPayloadPacket.MAX_PAYLOAD_SIZE in vanilla 26.3.
pub const SERVERBOUND_LIMIT: usize = 32_767;
/// ClientboundCustomPayloadPacket.MAX_PAYLOAD_SIZE in vanilla 26.3.
pub const CLIENTBOUND_LIMIT: usize = 1_048_576;

/// Maxless v8 frames and v5 private death markers are clientbound only.
/// This bounds a single part before copying. Logical records have a
/// separate receive credit and never share a part.
pub const MAXLESS_ORIGIN_CHANNEL: &str = "horizon:maxless_origin";
/// Optional, bidirectional play messages for an already offered far view.
pub const MAXLESS_LOD_CHANNEL: &str = "horizon:maxless_lod";
pub const MAXLESS_DEATH_CHANNEL: &str = "horizon:maxless_death";
pub const MAXLESS_PART_LIMIT: usize = 8194;

/// A configured roof is a positive, unsigned big-endian height. The largest
/// 4096-digit creation setting occupies ceil(4096 * log2(10) / 8) bytes.
pub const MAXLESS_CEILING_CHANNEL: &str = "horizon:maxless_ceiling";
const MAXLESS_CEILING_BYTES: usize = 1701;

pub fn valid_maxless_ceiling(data: &[u8]) -> bool {
    match data {
        [height] => *height >= 128,
        [first, ..] => *first != 0 && data.len() <= MAXLESS_CEILING_BYTES,
        [] => false,
    }
}

/// Refused item starts are matched to their positive play prediction sequence.
pub const MAXLESS_REJECT_USE_CHANNEL: &str = "horizon:maxless_reject_use";
pub fn maxless_rejected_use_sequence(data: &[u8]) -> Option<i32> {
    let sequence = i32::from_be_bytes(data.try_into().ok()?);
    (sequence > 0).then_some(sequence)
}

/// Common payload with a directional unknown-id limit, excluding the identifier.
/// Registered payloads use their own codec constraints, not this discard cap.
pub struct PayloadCodec<const CLIENTBOUND: bool, const PLAY: bool>;
pub type ServerboundPayload = PayloadCodec<false, false>;
pub type ClientboundPayload = PayloadCodec<true, false>;
pub type ServerboundPlayPayload = PayloadCodec<false, true>;
pub type ClientboundPlayPayload = PayloadCodec<true, true>;

/// The single registered-codec lookup seam. The transport registration work
/// replaces this engine-only classification with its frozen codec lookup.
/// These channels already have engine decoders; they are not discard payloads.
fn uses_registered_payload_codec(channel: &str, play: bool, clientbound: bool) -> bool {
    match channel {
        "minecraft:brand" => true,
        crate::mod_list::CHANNEL => !play && !clientbound,
        "horizon:block_registry" => !play,
        crate::quiet::CHANNEL => {
            if play {
                !clientbound
            } else {
                clientbound
            }
        }
        "horizon:lod" => play || clientbound,
        crate::attachment_sync::CHANNEL
        | crate::general_entity::CHANNEL
        | crate::anvil_cost::CHANNEL
        | crate::head_rotation_sync::CHANNEL
        | crate::map_custom_data::CHANNEL
        | crate::passage_sync::CHANNEL
        | MAXLESS_ORIGIN_CHANNEL
        | MAXLESS_DEATH_CHANNEL
        | MAXLESS_CEILING_CHANNEL
        | MAXLESS_REJECT_USE_CHANNEL
        | "horizon:recipe_content"
        | "horizon:selector_tokens" => play && clientbound,
        // Configuration both ways (the capability), play clientbound only.
        crate::menu_extra::CHANNEL => !play || clientbound,
        "horizon:recipe_transfer" | MAXLESS_LOD_CHANNEL => play,
        crate::passage_sync::CROSS_CHANNEL => play && !clientbound,
        crate::player_displacement::CHANNEL => play,
        crate::custom_book::CHANNEL => play || clientbound,
        // Configuration both ways (the capability), play clientbound only.
        crate::viewed_levels::CHANNEL => !play || clientbound,
        _ => false,
    }
}

/// Channels owned by engine services or transport control, not mod registrations
/// or the generic mod packet API. Reuse the codec authority in every direction.
pub fn is_reserved_channel(channel: &str) -> bool {
    channel == crate::payload_negotiation::CHANNEL
        || [false, true].into_iter().any(|play| {
            [false, true]
                .into_iter()
                .any(|clientbound| uses_registered_payload_codec(channel, play, clientbound))
        })
}

impl<const CLIENTBOUND: bool, const PLAY: bool> PayloadCodec<CLIENTBOUND, PLAY> {
    fn check(channel: &str, size: usize, codecs: Option<&PayloadCodecs>) -> Result<()> {
        if channel == MAXLESS_LOD_CHANNEL {
            if !PLAY {
                return Err(Error::new("Maxless terrain is play data"));
            }
            // A placement, an optional receipt and one ordinary tile request.
            let limit = if CLIENTBOUND { 512 * 1024 } else { 32 };
            if size > limit {
                return Err(Error::payload_too_large(channel, size, limit));
            }
        }
        if channel == MAXLESS_CEILING_CHANNEL {
            if !PLAY || !CLIENTBOUND || size == 0 {
                return Err(Error::new("expected a clientbound Maxless ceiling"));
            }
            if size > MAXLESS_CEILING_BYTES {
                return Err(Error::payload_too_large(
                    channel,
                    size,
                    MAXLESS_CEILING_BYTES,
                ));
            }
        }
        if channel == MAXLESS_REJECT_USE_CHANNEL && (!PLAY || !CLIENTBOUND || size != 4) {
            return Err(Error::new("expected one clientbound Maxless use sequence"));
        }
        if matches!(channel, MAXLESS_ORIGIN_CHANNEL | MAXLESS_DEATH_CHANNEL) {
            let limit = MAXLESS_PART_LIMIT;
            if !PLAY || !CLIENTBOUND {
                return Err(Error::new("Maxless origins are clientbound play data"));
            }
            if size > limit {
                return Err(Error::payload_too_large(channel, size, limit));
            }
        }
        let limit = if CLIENTBOUND {
            CLIENTBOUND_LIMIT
        } else {
            SERVERBOUND_LIMIT
        };
        let registered = codecs.map_or_else(
            || uses_registered_payload_codec(channel, PLAY, CLIENTBOUND),
            |codecs| codecs.contains(channel, PLAY, CLIENTBOUND),
        );
        if !registered && size > limit {
            return Err(Error::payload_too_large(channel, size, limit));
        }
        Ok(())
    }

    fn validate_body(channel: &str, body: &[u8]) -> Result<()> {
        if channel == MAXLESS_CEILING_CHANNEL && !valid_maxless_ceiling(body) {
            return Err(Error::new("invalid Maxless ceiling"));
        }
        if channel == MAXLESS_REJECT_USE_CHANNEL && maxless_rejected_use_sequence(body).is_none() {
            return Err(Error::new("invalid Maxless use sequence"));
        }
        if !PLAY && CLIENTBOUND && channel == crate::quiet::CHANNEL && !body.is_empty() {
            return Err(Error::new(format!(
                "{channel} configuration advertisement must be empty"
            )));
        }
        if !PLAY
            && CLIENTBOUND
            && channel == crate::custom_book::CHANNEL
            && body != crate::custom_book::CAPABILITY
        {
            return Err(Error::new("invalid custom-book capability version"));
        }
        if PLAY && !CLIENTBOUND && channel == crate::viewed_levels::CHANNEL {
            return Err(Error::new(format!("{channel} is clientbound only in play")));
        }
        validate_brand(channel, body)
    }
}

impl<const CLIENTBOUND: bool, const PLAY: bool> Codec<CustomPayload>
    for PayloadCodec<CLIENTBOUND, PLAY>
{
    fn read(r: &mut Reader) -> Result<CustomPayload> {
        let channel = Ident::read(r)?;
        let size = r.remaining();
        Self::check(&channel, size, r.payload_codecs())?;
        let body = r.rest();
        Self::validate_body(&channel, body)?;
        Ok(CustomPayload {
            channel,
            data: body.to_vec(),
        })
    }

    fn validate(v: &CustomPayload) -> Result<()> {
        Self::check(&v.channel, v.data.len(), None)?;
        Self::validate_body(&v.channel, &v.data)
    }

    fn validate_with_payload_codecs(v: &CustomPayload, codecs: &PayloadCodecs) -> Result<()> {
        Self::check(&v.channel, v.data.len(), Some(codecs))?;
        Self::validate_body(&v.channel, &v.data)
    }

    fn write(v: &CustomPayload, w: &mut Writer) {
        Ident::write(&v.channel, w);
        w.bytes(&v.data);
    }
}

fn validate_brand(channel: &str, body: &[u8]) -> Result<()> {
    if channel == "minecraft:brand" {
        let mut reader = Reader::new(body);
        reader.string(32_767)?;
        if reader.remaining() != 0 {
            return Err(Error::new("brand payload has trailing bytes"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ids,
        packets::{configuration, play},
    };

    #[test]
    fn directional_limits_in_both_states() {
        check(32_767, |b| {
            configuration::Serverbound::decode(ids::configuration::serverbound::CUSTOM_PAYLOAD, b)
                .map(|_| ())
        });
        check(1_048_576, |b| {
            configuration::Clientbound::decode(ids::configuration::clientbound::CUSTOM_PAYLOAD, b)
                .map(|_| ())
        });
        check(32_767, |b| {
            play::Serverbound::decode(ids::play::serverbound::CUSTOM_PAYLOAD, b).map(|_| ())
        });
        check(1_048_576, |b| {
            play::Clientbound::decode(ids::play::clientbound::CUSTOM_PAYLOAD, b).map(|_| ())
        });
    }

    #[test]
    fn refusal_leaves_body_unconsumed_and_legal_bytes_stay_exact() {
        let mut body = Writer::new();
        body.string("test:opaque");
        body.bytes(&vec![0x83; 32_768]);
        let mut reader = Reader::new(&body.data);
        assert!(ServerboundPayload::read(&mut reader).is_err());
        assert_eq!(reader.remaining(), 32_768);
        body.data.pop();
        let packet = ServerboundPayload::read(&mut Reader::new(&body.data)).unwrap();
        assert_eq!(packet.channel, "test:opaque");
        assert_eq!(packet.data, vec![0x83; 32_767]);
    }

    #[test]
    fn registered_codec_seam_exempts_only_existing_engine_ids() {
        // Expected receiving codecs: configuration server/client, then play server/client.
        for (channel, expected) in [
            ("minecraft:brand", [true, true, true, true]),
            ("horizon:quiet_commands", [false, true, true, false]),
            ("horizon:mod_list", [true, false, false, false]),
            ("horizon:attachment_sync", [false, false, false, true]),
            ("horizon:head_rotation_sync", [false, false, false, true]),
            ("horizon:general_entity", [false, false, false, true]),
            ("horizon:menu_extra", [true, true, false, true]),
            ("horizon:anvil_cost", [false, false, false, true]),
            ("horizon:map_custom_data", [false, false, false, true]),
            ("horizon:passage_sync", [false, false, false, true]),
            ("horizon:passage_cross", [false, false, true, false]),
            ("horizon:player_displacement", [false, false, true, true]),
            ("horizon:maxless_origin", [false, false, false, true]),
            ("horizon:maxless_death", [false, false, false, true]),
            ("horizon:lod", [false, true, true, true]),
            ("horizon:block_registry", [true, true, false, false]),
            ("horizon:recipe_content", [false, false, false, true]),
            ("horizon:recipe_transfer", [false, false, true, true]),
            ("horizon:recipe_book_settings", [false, true, true, true]),
            ("horizon:levels", [true, true, false, true]),
        ] {
            for ((play, clientbound), registered) in
                [(false, false), (false, true), (true, false), (true, true)]
                    .into_iter()
                    .zip(expected)
            {
                assert_eq!(
                    uses_registered_payload_codec(channel, play, clientbound),
                    registered,
                    "{channel} play={play} clientbound={clientbound}"
                );
            }
        }
        for channel in [
            "horizon:not_registered",
            "farmersdelight:flip_skillet",
            "minecraft:unknown",
            "other:application",
        ] {
            assert!(
                !uses_registered_payload_codec(channel, false, false),
                "{channel}"
            );
            assert!(ServerboundPayload::check(channel, 32_768, None).is_err());
            assert!(ClientboundPayload::check(channel, 1_048_577, None).is_err());
        }
    }

    #[test]
    fn wrong_phase_and_wrong_direction_use_discard_limits() {
        type Decode = fn(&[u8]) -> Result<()>;
        let cases: [(&str, usize, Decode); 4] = [
            ("horizon:recipe_content", 32_767, |b| {
                configuration::Serverbound::decode(
                    ids::configuration::serverbound::CUSTOM_PAYLOAD,
                    b,
                )
                .map(|_| ())
            }),
            ("horizon:anvil_cost", 1_048_576, |b| {
                configuration::Clientbound::decode(
                    ids::configuration::clientbound::CUSTOM_PAYLOAD,
                    b,
                )
                .map(|_| ())
            }),
            ("horizon:anvil_cost", 32_767, |b| {
                play::Serverbound::decode(ids::play::serverbound::CUSTOM_PAYLOAD, b).map(|_| ())
            }),
            ("horizon:mod_list", 1_048_576, |b| {
                play::Clientbound::decode(ids::play::clientbound::CUSTOM_PAYLOAD, b).map(|_| ())
            }),
        ];
        for (channel, limit, decode) in cases {
            let mut body = Writer::new();
            body.string(channel);
            body.bytes(&vec![0; limit]);
            assert!(decode(&body.data).is_ok());
            body.data.push(0);
            let error = decode(&body.data).unwrap_err();
            assert_eq!(error.payload_limit().unwrap().id, channel);
        }
    }

    #[test]
    fn configuration_feature_advertisements_have_empty_body_codecs() {
        let channel = "horizon:quiet_commands";
        let mut payload = CustomPayload {
            channel: channel.into(),
            data: vec![],
        };
        assert!(
            configuration::Clientbound::CustomPayload(payload.clone())
                .try_encode()
                .is_ok()
        );
        payload.data.push(1);
        assert!(
            configuration::Clientbound::CustomPayload(payload)
                .try_encode()
                .unwrap_err()
                .0
                .contains("must be empty")
        );
        let mut body = Writer::new();
        body.string(channel);
        body.bytes(&vec![0; 1_048_577]);
        let error = configuration::Clientbound::decode(
            ids::configuration::clientbound::CUSTOM_PAYLOAD,
            &body.data,
        )
        .unwrap_err();
        assert!(error.0.contains("must be empty"));
        assert!(error.payload_limit().is_none());
    }

    #[test]
    fn a_serverbound_play_payload_on_the_viewed_levels_channel_is_refused() {
        let payload = CustomPayload {
            channel: "horizon:levels".into(),
            data: vec![1, 1, 2],
        };
        assert!(is_reserved_channel(&payload.channel));
        let error = play::Serverbound::CustomPayload(payload.clone())
            .try_encode()
            .unwrap_err();
        assert_eq!(error.0, "horizon:levels is clientbound only in play");
        let mut body = Writer::new();
        body.string(&payload.channel);
        body.bytes(&payload.data);
        let error = play::Serverbound::decode(ids::play::serverbound::CUSTOM_PAYLOAD, &body.data)
            .unwrap_err();
        assert_eq!(error.0, "horizon:levels is clientbound only in play");
        // The same bytes are an answer in configuration.
        assert!(
            configuration::Serverbound::decode(
                ids::configuration::serverbound::CUSTOM_PAYLOAD,
                &body.data
            )
            .is_ok()
        );
    }

    #[test]
    fn custom_book_capability_requires_exact_version_in_configuration() {
        for bytes in [vec![], vec![0], vec![2], vec![1, 0], vec![1; 1_048_577]] {
            let payload = CustomPayload {
                channel: crate::custom_book::CHANNEL.into(),
                data: bytes,
            };
            assert!(
                configuration::Clientbound::CustomPayload(payload.clone())
                    .try_encode()
                    .is_err()
            );
            let mut body = Writer::new();
            body.string(&payload.channel);
            body.bytes(&payload.data);
            assert!(
                configuration::Clientbound::decode(
                    ids::configuration::clientbound::CUSTOM_PAYLOAD,
                    &body.data
                )
                .is_err()
            );
        }
        let packet = configuration::Clientbound::CustomPayload(CustomPayload {
            channel: crate::custom_book::CHANNEL.into(),
            data: crate::custom_book::CAPABILITY.to_vec(),
        });
        let encoded = packet.try_encode().unwrap();
        let mut reader = Reader::new(&encoded);
        let id = reader.varint().unwrap();
        assert_eq!(
            configuration::Clientbound::decode(id, reader.rest()).unwrap(),
            packet
        );
    }

    #[test]
    fn maxless_sections_are_bounded_in_both_play_directions() {
        assert!(is_reserved_channel(MAXLESS_LOD_CHANNEL));
        let packet = |len| CustomPayload {
            channel: MAXLESS_LOD_CHANNEL.into(),
            data: vec![0; len],
        };
        assert!(
            play::Serverbound::CustomPayload(packet(32))
                .try_encode()
                .is_ok()
        );
        assert!(
            play::Serverbound::CustomPayload(packet(33))
                .try_encode()
                .is_err()
        );
        assert!(
            configuration::Clientbound::CustomPayload(packet(8))
                .try_encode()
                .is_err()
        );
        let mut body = Writer::new();
        body.string(MAXLESS_LOD_CHANNEL);
        body.bytes(&vec![0; 512 * 1024]);
        assert!(ClientboundPlayPayload::read(&mut Reader::new(&body.data)).is_ok());
        body.data.push(0);
        assert!(ClientboundPlayPayload::read(&mut Reader::new(&body.data)).is_err());
    }

    #[test]
    fn maxless_origin_is_only_accepted_as_bounded_clientbound_play_data() {
        let payload = CustomPayload {
            channel: MAXLESS_ORIGIN_CHANNEL.into(),
            data: b"\x00-128".to_vec(),
        };
        assert!(is_reserved_channel(MAXLESS_ORIGIN_CHANNEL));
        assert!(
            play::Serverbound::CustomPayload(payload.clone())
                .try_encode()
                .is_err()
        );
        assert!(
            configuration::Clientbound::CustomPayload(payload)
                .try_encode()
                .is_err()
        );
        let mut body = Writer::new();
        body.string(MAXLESS_ORIGIN_CHANNEL);
        body.bytes(b"\x00-1");
        body.bytes(&vec![b'0'; MAXLESS_PART_LIMIT - 3]);
        assert!(ClientboundPlayPayload::read(&mut Reader::new(&body.data)).is_ok());
        body.data.push(b'0');
        assert!(ClientboundPlayPayload::read(&mut Reader::new(&body.data)).is_err());
    }

    #[test]
    fn maxless_ceiling_is_one_bounded_unsigned_clientbound_height() {
        assert!(is_reserved_channel(MAXLESS_CEILING_CHANNEL));
        let packet = |bytes: &[u8]| {
            let mut body = Writer::new();
            body.string(MAXLESS_CEILING_CHANNEL);
            body.bytes(bytes);
            body.data
        };
        let valid = packet(&[128]);
        assert!(ServerboundPlayPayload::read(&mut Reader::new(&valid)).is_err());
        assert!(ClientboundPayload::read(&mut Reader::new(&valid)).is_err());
        assert!(ClientboundPlayPayload::read(&mut Reader::new(&valid)).is_ok());
        let full = packet(&[1; 1701]);
        assert!(ClientboundPlayPayload::read(&mut Reader::new(&full)).is_ok());
        for data in [
            packet(&[]),
            packet(&[127]),
            packet(&[0, 128]),
            packet(&[1; 1702]),
        ] {
            assert!(ClientboundPlayPayload::read(&mut Reader::new(&data)).is_err());
        }
    }

    #[test]
    fn maxless_use_rejections_are_one_positive_clientbound_play_sequence() {
        assert!(is_reserved_channel(MAXLESS_REJECT_USE_CHANNEL));
        let mut body = Writer::new();
        body.string(MAXLESS_REJECT_USE_CHANNEL);
        body.bytes(&17_i32.to_be_bytes());
        assert!(ServerboundPlayPayload::read(&mut Reader::new(&body.data)).is_err());
        assert!(ClientboundPayload::read(&mut Reader::new(&body.data)).is_err());
        let payload = ClientboundPlayPayload::read(&mut Reader::new(&body.data)).unwrap();
        assert_eq!(payload.data, 17_i32.to_be_bytes());
        let end = body.data.len();
        assert!(ClientboundPlayPayload::read(&mut Reader::new(&body.data[..end - 1])).is_err());
        body.data.push(0);
        let mut reader = Reader::new(&body.data);
        assert!(ClientboundPlayPayload::read(&mut reader).is_err());
        assert_eq!(reader.remaining(), 5);
        for sequence in [0_i32, -1] {
            let mut invalid = payload.clone();
            invalid.data = sequence.to_be_bytes().to_vec();
            assert!(
                play::Clientbound::CustomPayload(invalid)
                    .try_encode()
                    .is_err()
            );
        }
    }

    #[test]
    fn maxless_death_is_private_play_data_and_rejects_oversize_before_copying() {
        assert!(is_reserved_channel(MAXLESS_DEATH_CHANNEL));
        let mut body = Writer::new();
        body.string(MAXLESS_DEATH_CHANNEL);
        body.bytes(&vec![0; MAXLESS_PART_LIMIT]);
        assert!(ServerboundPayload::read(&mut Reader::new(&body.data)).is_err());
        assert!(ServerboundPlayPayload::read(&mut Reader::new(&body.data)).is_err());
        assert!(ClientboundPayload::read(&mut Reader::new(&body.data)).is_err());
        let mut packet = ClientboundPlayPayload::read(&mut Reader::new(&body.data)).unwrap();
        body.data.push(0);
        let mut reader = Reader::new(&body.data);
        assert!(ClientboundPlayPayload::read(&mut reader).is_err());
        assert_eq!(reader.remaining(), MAXLESS_PART_LIMIT + 1);
        packet.data.push(0);
        assert!(
            play::Clientbound::CustomPayload(packet)
                .try_encode()
                .is_err()
        );
    }

    #[test]
    fn registered_brand_is_not_bounded_by_discard_capacity() {
        // A legal UTF-8 brand can exceed 32,767 bytes while staying below
        // FriendlyByteBuf's 32,767 UTF-16 code-unit string limit.
        let mut brand = Writer::new();
        brand.string(&"é".repeat(16_384));
        let payload = CustomPayload {
            channel: "minecraft:brand".into(),
            data: brand.data,
        };
        assert!(payload.data.len() > 32_767);
        for packet in [
            configuration::Serverbound::CustomPayload(payload.clone())
                .try_encode()
                .unwrap(),
            play::Serverbound::CustomPayload(payload)
                .try_encode()
                .unwrap(),
        ] {
            let mut reader = Reader::new(&packet);
            reader.varint().unwrap();
            assert!(ServerboundPayload::read(&mut reader).is_ok());
        }
    }

    #[test]
    fn checked_encoding_applies_both_limits_in_both_states() {
        for (limit, encode) in [
            (
                32_767,
                (|p| configuration::Serverbound::CustomPayload(p).try_encode())
                    as fn(CustomPayload) -> Result<Vec<u8>>,
            ),
            (1_048_576, |p| {
                configuration::Clientbound::CustomPayload(p).try_encode()
            }),
            (32_767, |p| play::Serverbound::CustomPayload(p).try_encode()),
            (1_048_576, |p| {
                play::Clientbound::CustomPayload(p).try_encode()
            }),
        ] {
            let mut payload = CustomPayload {
                channel: "test:opaque".into(),
                data: vec![0x83; limit],
            };
            assert!(encode(payload.clone()).is_ok());
            payload.data.push(0);
            assert!(encode(payload).unwrap_err().0.contains("PayloadTooLarge"));
        }
    }

    fn check(limit: usize, decode: impl Fn(&[u8]) -> Result<()>) {
        let mut body = Writer::new();
        body.string("test:opaque");
        body.bytes(&vec![0x83; limit]);
        decode(&body.data).unwrap();
        body.data.push(0);
        let error = decode(&body.data).unwrap_err();
        assert!(error.0.contains("PayloadTooLarge"));
        assert!(error.0.contains("test:opaque"));
        assert!(error.0.contains(&format!("size: {}", limit + 1)));
        assert!(error.0.contains(&format!("limit: {limit}")));
    }
}
