//! Exercise the real sampler, queue, server worker, v1 and negotiated wire
//! formats and the receiving sampler. No renderer or socket is necessary.
use super::*;
use crate::{
    maxless::BigInt,
    streaming::{LodSampler, LodSource},
};
use std::sync::Arc;

const LEVEL: &str = "minecraft:overworld";

struct Loopback(Arc<Inbox>);

impl Wire for Loopback {
    fn send(&self, data: Vec<u8>) {
        self.0.deliver(data);
    }

    fn send_sections(&self, data: Vec<u8>) {
        if self.0.section_access(&data).is_none() {
            self.0.deliver_on(data, true);
        }
    }

    fn backlog(&self) -> usize {
        0
    }
}

struct Tile(Vec<Column>);

impl LodSource for Tile {
    fn sampler(self: Arc<Self>) -> Box<dyn LodSampler> {
        Box::new(Tile(self.0.clone()))
    }
}

impl LodSampler for Tile {
    fn sample(&mut self, _: i32, _: i32) -> Option<Surface> {
        None
    }
    fn grid(&mut self, _: i32, _: i32, _: i32, _: usize) -> Vec<Column> {
        self.0.clone()
    }
}

fn attach(service: &Service, conn: u32) -> (Arc<Seat>, Arc<Inbox>) {
    let inbox = Arc::new(Inbox::default());
    let seat = service
        .front()
        .seat(conn, Arc::new(Loopback(inbox.clone())));
    let weak = Arc::downgrade(&seat);
    inbox.attach_routed(Arc::new(move |channel, data, inbox, epoch| {
        inbox.send_if_current(epoch, || {
            let seat = weak.upgrade().unwrap();
            let outcome = match channel {
                CHANNEL => seat.request(data, Instant::now()),
                SECTIONS_CHANNEL => seat.request_sections(data, Instant::now()),
                _ => panic!("unexpected wire route"),
            };
            assert_eq!(outcome, Handled::Ok);
            SinkOutcome::Sent
        })
    }));
    (seat, inbox)
}

fn read(inbox: &Arc<Inbox>, sections: bool) -> Vec<Column> {
    let indices = HashMap::from([("dunes".to_string(), 0), ("snow".to_string(), 1)]);
    let source = RemoteSource::for_view(inbox.clone(), Offer::new(16), indices, 256, sections);
    source.sampler().grid(0, 0, 1, SIDE)
}

fn place(seat: &Arc<Seat>, inbox: &Inbox, id: i32, origin: &BigInt, source: &Arc<dyn LodSource>) {
    let continuous = id > 1;
    seat.unsettle();
    inbox.cancel_view(continuous);
    seat.maxless_lod_placement(id, origin, continuous);
    inbox.placement(id, origin, continuous);
    seat.settle_maxless([0.0; 3], LEVEL, Some(source.clone()), None, Some(origin));
}

fn span(min: i16, max: i16, state: u32) -> Span {
    Span {
        min,
        max,
        state: BlockStateId(state),
        biome: 0,
        light: 145,
    }
}

// The shelf, its undercut, and the water all remain inside the overlap.
fn shelf() -> Vec<Column> {
    vec![
        Column {
            surface: Some(Surface {
                height: 100,
                state: BlockStateId(2),
                water: Some((102, BlockStateId(3))),
                biome: 0
            }),
            spans: vec![span(-32, 0, 1), span(80, 100, 2), span(100, 102, 3)].into(),
        };
        SIDE * SIDE
    ]
}

fn climbed() -> Vec<Column> {
    vec![
        Column {
            surface: Some(Surface {
                height: -28,
                state: BlockStateId(2),
                water: Some((-26, BlockStateId(3))),
                biome: 0
            }),
            spans: vec![span(-160, -128, 1), span(-48, -28, 2), span(-28, -26, 3)].into(),
        };
        SIDE * SIDE
    ]
}

fn on_client(mut grid: Vec<Column>) -> Vec<Column> {
    for col in &mut grid {
        if let Some(surface) = col.surface.as_mut() {
            surface.biome = 1;
        }
        col.spans = col
            .spans
            .iter()
            .map(|s| Span { biome: 1, ..*s })
            .collect::<Vec<_>>()
            .into();
    }
    grid
}

#[test]
fn maxless_receipts_survive_a_second_sequential_pass_that_exceeds_the_raw_budget() {
    use super::cache::{Receipt, TileCache};
    let names = vec!["snow".into()];
    let indices = [(String::from("snow"), 0)].into_iter().collect();
    let mut tiles = TileCache::new(256 << 10);
    let mut history = sections::History::default();
    history.place(73, &BigInt::ZERO, false);
    let request = |n: i32| Request {
        id: n as u32 + 1,
        x: 16 * n,
        z: 0,
        stride: 1,
        approximate: false,
    };
    let mut total = 0;
    for n in 0..48 {
        let mut grid = shelf();
        grid[n as usize].spans = vec![span(0, 1, 1)].into();
        let data = Arc::new(encode_tile(Some(&grid), &names));
        total += data.len();
        let compact = Receipt::new(&data);
        assert!(compact.len() < data.len());
        assert_eq!(compact.read().unwrap().as_ref(), data.as_slice());
        let len = compact.len();
        history.keep(request(n), tiles.receipt(compact), len, 64 << 10);
    }
    assert!(total > 256 << 10);
    history.place(74, &BigInt::from(128), true);
    let new = encode_tile(Some(&climbed()), &names);
    for n in 0..48 {
        let base = history.base(request(n)).expect("prior viewer receipt");
        let delta = sections::delta(
            request(n),
            history.frame.as_ref().unwrap(),
            &base,
            &new,
            &names,
            &indices,
        )
        .expect("the compact old tile still permits exact comparison");
        assert!(delta.len() < new.len());
        let next = Receipt::new(&Arc::new(new.clone()));
        let len = next.len();
        history.keep(request(n), tiles.receipt(next), len, 64 << 10);
    }
}

#[test]
fn maxless_sections_confirm_overlap_while_a_legacy_peer_gets_the_whole_tile() {
    let service = Service::with_workers(16, vec!["snow".into(), "dunes".into()], 1);
    let (seat, inbox) = attach(&service, 1);
    let (legacy, old) = attach(&service, 2);
    let a: Arc<dyn LodSource> = Arc::new(Tile(shelf()));
    let b: Arc<dyn LodSource> = Arc::new(Tile(climbed()));
    let base = BigInt::from(1) << 207usize;
    let next = &base + 128i32;
    place(&seat, &inbox, 1, &base, &a);
    assert_eq!(read(&inbox, true), on_client(shelf()));
    let first = inbox.section_stats();
    assert_eq!((first.requests, first.deltas), (1, 0));
    place(&seat, &inbox, 2, &next, &b);
    legacy.settle([0.0; 3], LEVEL, Some(b.clone()), None);
    let expected = on_client(climbed());
    assert_eq!(read(&inbox, true), expected);
    assert_eq!(read(&old, false), expected);
    let crossing = inbox.section_stats();
    assert_eq!((crossing.confirmed, crossing.changed), (32, 8));
    assert!(crossing.reply_bytes - first.reply_bytes < old.section_stats().reply_bytes);
    assert_eq!(old.section_stats().requests, 0);
    place(&seat, &inbox, 3, &base, &a);
    assert_eq!(read(&inbox, true), on_client(shelf()));
    let returned = inbox.section_stats();
    assert_eq!(
        (returned.deltas, returned.confirmed, returned.changed),
        (2, 64, 16)
    );
    // A denied view cannot replay its cached tile or request it via v1.
    seat.settle_maxless([0.0; 3], LEVEL, None, None, Some(&base));
    assert!(inbox.section_blocked());
    assert_eq!(inbox.section_access(&sections::access(2, true)), None);
    assert!(read(&inbox, true).is_empty());
    seat.settle_maxless([0.0; 3], LEVEL, Some(a), None, Some(&base));
    assert!(!inbox.section_blocked());
    assert_eq!(read(&inbox, true), on_client(shelf()));
    assert_eq!(
        inbox.section_stats().deltas,
        2,
        "revoked receipt must fall back to a full tile"
    );
    inbox.reset();
    assert_eq!(inbox.section_stats().requests, 0);
}

#[test]
fn maxless_sections_apply_deletions_and_new_layers_at_negative_altitude() {
    let service = Service::with_workers(16, vec!["snow".into()], 1);
    let (seat, inbox) = attach(&service, 1);
    let a: Arc<dyn LodSource> = Arc::new(Tile(shelf()));
    let base = -(BigInt::from(1) << 207usize);
    place(&seat, &inbox, 1, &base, &a);
    assert_eq!(read(&inbox, true), on_client(shelf()));
    let mut edited = climbed();
    // Remove 16 blocks across one slab, add an island in a newly exposed
    // slab, and change the top summary independently of the retained rock.
    edited[0].spans = vec![span(-144, -128, 1), span(-48, -28, 2), span(-28, -26, 3)].into();
    edited[1].push(span(351, 356, 4));
    edited[1].surface = Some(Surface {
        height: 356,
        state: BlockStateId(4),
        water: None,
        biome: 0,
    });
    let b: Arc<dyn LodSource> = Arc::new(Tile(edited.clone()));
    place(&seat, &inbox, 2, &(&base + 128i32), &b);
    assert_eq!(read(&inbox, true), on_client(edited));
    let stats = inbox.section_stats();
    assert_eq!((stats.confirmed, stats.changed), (31, 9));
}

#[test]
fn maxless_sections_confine_empty_receipts_to_one_view_and_reject_invalid_masks() {
    let mut history = sections::History::default();
    let request = Request {
        id: 89,
        x: 0,
        z: 0,
        stride: 1,
        approximate: false,
    };
    let empty = vec![Column::default(); SIDE * SIDE];
    let body = Arc::new(encode_tile(Some(&empty), &[]));
    history.place(77, &BigInt::ZERO, false);
    let receipt = Arc::new(super::cache::Receipt::new(&body));
    history.keep(request, Arc::downgrade(&receipt), receipt.len(), 2048);
    history.place(78, &BigInt::from(-16), true);
    assert!(
        history
            .base(Request {
                approximate: true,
                ..request
            })
            .is_none()
    );
    assert!(history.base(Request { x: 16, ..request }).is_none());
    let base = history.base(request).unwrap();
    let frame = history.frame.as_ref().unwrap();
    let names = HashMap::new();
    let delta = sections::delta(request, frame, &base, &body, &[], &names).unwrap();
    let retained = crate::lod::TileColumns::pack_grid(&empty).unwrap();
    assert!(retained.heap_bytes() < std::mem::size_of::<Column>() * SIDE);
    assert!(crate::lod::TileColumns::pack_grid(&empty[1..]).is_none());
    let kept = sections::Base {
        receipt: 89,
        dy: -16,
        tile: Arc::new(retained),
    };
    assert_eq!(
        sections::apply(&delta, frame, &kept, &names, 8),
        Some((empty, 1))
    );
    for length in 0..delta.len() {
        assert!(sections::apply(&delta[..length], frame, &kept, &names, 8).is_none());
    }
    // A one-byte id and tag, the placement, receipt, translation and
    // then an eight-byte big-endian mask. The incoming bottom is mandatory.
    let mut malformed = delta;
    malformed[21] = 0;
    assert!(sections::apply(&malformed, frame, &kept, &names, 8).is_none());
    malformed[14] = 0xff;
    assert!(sections::apply(&malformed, frame, &kept, &names, 8).is_none());
    history.place(79, &BigInt::ZERO, false);
    assert!(history.base(request).is_none());
}
