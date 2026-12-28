//! Masked depth/stencil blits through bounded strips of one aspect.

use super::*;

const STRIP: usize = 4 << 20;
type Axis = [(usize, usize)];

/// Source origin and extent, then destination origin. The caller maps
/// consecutive destination pixels, possibly reversing or scaling the source.
fn span(axis: &Axis, from: usize, to: usize) -> Result<(usize, usize, usize), Refused> {
    let &(mut low, start) = axis.first().ok_or(Refused::Wrong)?;
    let mut high = low;
    for (n, &(i, j)) in axis.iter().enumerate() {
        if i >= from || j >= to || j != start + n {
            return Err(Refused::Wrong);
        }
        low = low.min(i);
        high = high.max(i);
    }
    Ok((low, high - low + 1, start))
}

/// Bound both the downloaded and the resampled rectangle, even for steep reductions.
fn rows(ys: &Axis, source_line: usize, goal_line: usize) -> usize {
    let (mut low, mut high) = (usize::MAX, 0);
    ys.iter()
        .take(STRIP / goal_line)
        .take_while(|&&(y, _)| {
            low = low.min(y);
            high = high.max(y);
            high - low < STRIP / source_line
        })
        .count()
}

struct Plane<'a> {
    texture: &'a Texture,
    at: Spot,
    width: usize,
    height: usize,
    bytes: usize,
    option: usize,
}

impl<'a> Plane<'a> {
    fn new((texture, at): (&'a Texture, Spot), stencil: bool) -> Result<Self, Refused> {
        let plan = texture.plan;
        let [w, h, _] = plan.level(at.level).ok_or(Refused::Wrong)?;
        if plan.samples != 1 || !texture.has(at, [0, 0, w, h]) {
            return Err(Refused::Wrong);
        }
        // MTLBlitOptionDepthFromDepthStencil and StencilFromDepthStencil.
        let (bytes, option) = match (plan.pixels, stencil) {
            (Pixels::Depth32FStencil8, true) => (1, 2),
            (Pixels::Depth32FStencil8, false) => (4, 1),
            (Pixels::Depth32F, false) => (4, 0),
            (Pixels::Depth16, false) => (2, 0),
            _ => return Err(Refused::Wrong),
        };
        Ok(Self {
            texture,
            at,
            width: w as usize,
            height: h as usize,
            bytes,
            option,
        })
    }

    fn transfer(
        &self,
        gpu: &mut Gpu,
        buffer: &Buffer,
        [x, y, w, h]: [usize; 4],
        upload: bool,
    ) -> Result<(), Refused> {
        let line = w * self.bytes;
        if x + w > self.width || y + h > self.height || line * h > buffer.len {
            return Err(Refused::Wrong);
        }
        let encoder = gpu.copies(w * h)?;
        let (slice, z) = self.texture.slice(self.at);
        let origin = Three { x, y, z };
        let size = Three { x: w, y: h, z: 1 };
        // SAFETY: the checked rectangle fits the slice and buffer. Both commands retain their resources.
        unsafe {
            if upload {
                let () = msg_send![&*encoder, copyFromBuffer: &*buffer.object,
                    sourceOffset: 0usize, sourceBytesPerRow: line, sourceBytesPerImage: line * h,
                    sourceSize: size, toTexture: &*self.texture.object, destinationSlice: slice,
                    destinationLevel: self.at.level as usize, destinationOrigin: origin, options: self.option];
            } else {
                let () = msg_send![&*encoder, copyFromTexture: &*self.texture.object,
                    sourceSlice: slice, sourceLevel: self.at.level as usize, sourceOrigin: origin,
                    sourceSize: size, toBuffer: &*buffer.object, destinationOffset: 0usize,
                    destinationBytesPerRow: line, destinationBytesPerImage: line * h, options: self.option];
            }
        }
        Ok(())
    }
}

impl Gpu {
    /// Copies one aspect to consecutive destination coordinates on each axis.
    pub fn copy_plane(
        &mut self,
        from: (&Texture, Spot),
        to: (&Texture, Spot),
        stencil: bool,
        xs: &Axis,
        mut ys: &Axis,
    ) -> Result<(), Refused> {
        let source = Plane::new(from, stencil)?;
        let goal = Plane::new(to, stencil)?;
        let n = source.bytes;
        if n != goal.bytes
            || (Retained::as_ptr(&from.0.object) == Retained::as_ptr(&to.0.object)
                && from.1 == to.1)
        {
            return Err(Refused::Wrong);
        }
        if xs.is_empty() || ys.is_empty() {
            return Ok(());
        }
        let (x, w, u) = span(xs, source.width, goal.width)?;
        span(ys, source.height, goal.height)?;
        let straight =
            |axis: &Axis, start| axis.iter().enumerate().all(|(i, &(v, _))| v == start + i);
        let straight_x = straight(xs, x);
        // Blits on this queue are ordered. Reuse the download buffer even
        // when a straight copy never needs to wait for the CPU.
        let mut scratch: Option<Buffer> = None;
        while !ys.is_empty() {
            let count = rows(ys, w * n, xs.len() * n);
            if count == 0 {
                return Err(Refused::Memory);
            }
            let (strip, rest) = ys.split_at(count);
            ys = rest;
            autoreleasepool(|_| {
                let (y, h, v) = span(strip, source.height, goal.height)?;
                let area = [u, v, xs.len(), count];
                let need = w * h * n;
                if scratch.as_ref().is_none_or(|b| b.len < need) {
                    scratch = Some(self.buffer(need)?);
                }
                let input = scratch.as_ref().ok_or(Refused::Memory)?;
                source.transfer(self, input, [x, y, w, h], false)?;
                if straight_x && straight(strip, y) {
                    return goal.transfer(self, input, area, true);
                }
                let output = self.buffer(xs.len() * count * n)?;
                self.finish()?;
                let src = input.bytes();
                // SAFETY: this new, zeroed buffer has no other users.
                let dst = unsafe {
                    let p: *mut c_void = msg_send![&*output.object, contents];
                    if p.is_null() {
                        return Err(Refused::Memory);
                    }
                    std::slice::from_raw_parts_mut(p.cast::<u8>(), output.len)
                };
                let mut pixels = dst.chunks_exact_mut(n);
                for &(row, _) in strip {
                    for &(col, _) in xs {
                        let i = ((row - y) * w + col - x) * n;
                        pixels
                            .next()
                            .ok_or(Refused::Wrong)?
                            .copy_from_slice(src.get(i..i + n).ok_or(Refused::Wrong)?);
                    }
                }
                goal.transfer(self, &output, area, true)
            })?;
        }
        Ok(())
    }
}

#[test]
fn one_pixel_and_reversed_strips_in_large_depth_planes() {
    assert_eq!(span(&[(5600, 12)], 5632, 5632).unwrap(), (5600, 1, 12));
    let mut ys: Vec<_> = (0..4096).map(|i| (4095 - i, i)).collect();
    let line = 5632 * 4;
    let count = rows(&ys, line, line);
    assert_eq!(count, STRIP / line);
    assert_eq!(
        span(&ys[..count], 4096, 4096).unwrap(),
        (4096 - count, count, 0)
    );
    ys[1].0 = 0;
    assert_eq!(rows(&ys, line, line), 1);
    assert_eq!(rows(&[(1, 0); 4096], 4, line), count);
}
