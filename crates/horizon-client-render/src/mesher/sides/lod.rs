//! Refine a tile's existing facing runs without reordering or repacking any quads.
use super::{BUCKETS, Bucket, MARGIN, Sides, TerrainVertex, slot};
use glam::Vec3;
use std::sync::Arc;

const QUADS: usize = 32;

pub(crate) struct LodBatch {
    min: Vec3,
    max: Vec3,
    end: u32,
    bucket: u8,
}

impl LodBatch {
    pub(crate) fn bytes(batches: &[Self]) -> usize {
        std::mem::size_of_val(batches) + 2 * size_of::<usize>() // Arc counters
    }

    /// The final sorted stream, in the local coordinates of the GPU allocation.
    /// A batch never straddles a change of facing or the opaque/cutout split.
    pub(crate) fn build(sides: &Sides, solid: &[TerrainVertex]) -> Option<Arc<[Self]>> {
        let quads = sides.quads() as usize;
        // Tiny streams already have tight bounds. Also keep the maximum number
        // of ranges comfortably below the 16-bit count of a deferred draw.
        if !(QUADS..=8192 * QUADS).contains(&quads) || solid.len() != 4 * quads {
            return None;
        }
        let mut batches = Vec::with_capacity(quads.div_ceil(QUADS) + 13);
        let mut start = 0;
        for (n, &end) in sides.ends.iter().enumerate() {
            let bucket = slot(sides.grouped, n).0 as u8;
            for vertices in solid[start..4 * end as usize].chunks(4 * QUADS) {
                let mut min = Vec3::splat(f32::INFINITY);
                let mut max = Vec3::splat(f32::NEG_INFINITY);
                for vertex in vertices {
                    let p = Vec3::from(vertex.pos);
                    if !p.is_finite() {
                        return None;
                    }
                    min = min.min(p);
                    max = max.max(p);
                }
                start += vertices.len();
                batches.push(Self {
                    min,
                    max,
                    end: (start / 4) as u32,
                    bucket,
                });
            }
        }
        Some(batches.into())
    }

    pub(crate) fn bounds(batches: &[Self]) -> [Vec3; 2] {
        let mut min = batches[0].min;
        let mut max = batches[0].max;
        for batch in &batches[1..] {
            min = min.min(batch.min);
            max = max.max(batch.max);
        }
        [min, max]
    }

    fn faces(&self, eye: Vec3) -> bool {
        match BUCKETS[self.bucket as usize] {
            Bucket::Other => true,
            Bucket::Side(axis, true) => eye[axis] > self.min[axis] - MARGIN,
            Bucket::Side(axis, false) => eye[axis] < self.max[axis] + MARGIN,
        }
    }

    /// Both the eye and the box passed to `intersects` are mesh local.
    /// Coalesce adjacent survivors, including across part boundaries when
    /// the source draw combined them. Never bridge a gap in the source runs.
    #[inline]
    pub(crate) fn draw(
        batches: &[Self],
        first: u32,
        count: u32,
        eye: Vec3,
        intersects: impl Fn(Vec3, Vec3) -> bool,
        mut emit: impl FnMut(u32, u32),
    ) {
        let end = first + count;
        let mut run = first;
        let mut pos = first;
        let from = if first == 0 {
            0
        } else {
            batches.partition_point(|b| b.end <= first)
        };
        for b in &batches[from..] {
            if !b.faces(eye) || !intersects(b.min, b.max) {
                if run < pos {
                    emit(run, pos - run);
                }
                run = b.end;
            }
            pos = b.end;
            if pos >= end {
                break;
            }
        }
        if run < end {
            emit(run, end - run);
        }
    }
}
