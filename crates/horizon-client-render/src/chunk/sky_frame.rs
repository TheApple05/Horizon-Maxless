//! Daylight entering a bounded slice of a larger world. The generator owns
//! the absolute source planes; the light engine only sees local block Ys.
#[derive(Clone, PartialEq, Eq)]
pub struct SkyFrame {
    /// Inclusive top of each daylight band inside this frame, in ascending order.
    pub planes: Box<[i32]>,
    /// No intrinsic direct sky source exists below this local Y.
    pub min_direct: i32,
    /// State immediately above the frame when a direct ray reaches that
    /// cell. None means the ray was blocked before it reached the frame.
    incoming: Incoming,
    /// Transparent motion-blocking surfaces between the upper face of
    /// this frame and its sky. Opaque lanes already stop the light.
    rain_shelter: [u64; 4],
}

#[derive(Clone, PartialEq, Eq)]
enum Incoming {
    Uniform(Option<u32>),
    Columns(Box<[Option<u32>; 256]>),
}

impl SkyFrame {
    pub fn new(planes: Box<[i32]>, min_direct: i32, top: [Option<u32>; 256]) -> Self {
        let incoming = if top.iter().all(|v| *v == top[0]) {
            Incoming::Uniform(top[0])
        } else {
            Incoming::Columns(Box::new(top))
        };
        Self {
            planes,
            min_direct,
            incoming,
            rain_shelter: [0; 4],
        }
    }

    #[inline]
    pub fn above(&self, x: i32, z: i32) -> Option<u32> {
        match &self.incoming {
            Incoming::Uniform(state) => *state,
            Incoming::Columns(states) => states[((z & 15) * 16 + (x & 15)) as usize],
        }
    }

    pub fn with_rain_shelter(mut self, mask: [u64; 4]) -> Self {
        self.rain_shelter = mask;
        self
    }

    pub fn admits_rain(&self, x: i32, z: i32) -> bool {
        let i = ((z & 15) * 16 + (x & 15)) as usize;
        self.above(x, z).is_some() && self.rain_shelter[i / 64] & (1u64 << (i % 64)) == 0
    }

    pub(crate) fn clear_without_planes(&self, min_y: i32) -> bool {
        self.planes.is_empty()
            && self.min_direct <= min_y
            && matches!(self.incoming, Incoming::Uniform(Some(0)))
    }

    pub fn has_sources(&self) -> bool {
        !self.planes.is_empty() || !matches!(self.incoming, Incoming::Uniform(None))
    }
}
