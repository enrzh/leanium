//! Masked depth/stencil blits. Metal can move one aspect of a combined texture
//! through a buffer. Keep the two buffers under the usual GPU memory limit.

use super::*;

struct Plane<'a> {
    texture: &'a Texture,
    at: Spot,
    width: usize,
    height: usize,
    bytes: usize,
    option: usize,
    buffer: Buffer,
}

impl<'a> Plane<'a> {
    fn new(
        gpu: &mut Gpu,
        (texture, at): (&'a Texture, Spot),
        stencil: bool,
    ) -> Result<Self, Refused> {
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
        let (width, height) = (w as usize, h as usize);
        let buffer = gpu.buffer(width * height * bytes)?;
        Ok(Self {
            texture,
            at,
            width,
            height,
            bytes,
            option,
            buffer,
        })
    }

    fn transfer(&self, gpu: &mut Gpu, upload: bool) -> Result<(), Refused> {
        let encoder = gpu.copies(self.width * self.height)?;
        let (slice, z) = self.texture.slice(self.at);
        let origin = Three { x: 0, y: 0, z };
        let size = Three {
            x: self.width,
            y: self.height,
            z: 1,
        };
        let line = self.width * self.bytes;
        // SAFETY: the checked level and slice have exactly this extent. The buffer
        // holds the entire selected aspect. Both commands retain their resources.
        unsafe {
            if upload {
                let () = msg_send![&*encoder, copyFromBuffer: &*self.buffer.object,
                    sourceOffset: 0usize, sourceBytesPerRow: line, sourceBytesPerImage: self.buffer.len,
                    sourceSize: size, toTexture: &*self.texture.object, destinationSlice: slice,
                    destinationLevel: self.at.level as usize, destinationOrigin: origin, options: self.option];
            } else {
                let () = msg_send![&*encoder, copyFromTexture: &*self.texture.object,
                    sourceSlice: slice, sourceLevel: self.at.level as usize, sourceOrigin: origin,
                    sourceSize: size, toBuffer: &*self.buffer.object, destinationOffset: 0usize,
                    destinationBytesPerRow: line, destinationBytesPerImage: self.buffer.len, options: self.option];
            }
        }
        Ok(())
    }
}

impl Gpu {
    /// Copies one depth or stencil plane at the given (source, destination)
    /// coordinates on each axis. Other pixels and the other plane stay intact.
    pub fn copy_plane(
        &mut self,
        from: (&Texture, Spot),
        to: (&Texture, Spot),
        stencil: bool,
        xs: &[(usize, usize)],
        ys: &[(usize, usize)],
    ) -> Result<(), Refused> {
        autoreleasepool(|_| {
            let source = Plane::new(self, from, stencil)?;
            let goal = Plane::new(self, to, stencil)?;
            let fits = |axis: &[(usize, usize)], a, b| {
                axis.len() <= b && axis.iter().all(|&(i, j)| i < a && j < b)
            };
            if source.bytes != goal.bytes
                || !fits(xs, source.width, goal.width)
                || !fits(ys, source.height, goal.height)
            {
                return Err(Refused::Wrong);
            }
            source.transfer(self, false)?;
            goal.transfer(self, false)?;
            self.finish()?;
            let src = source.buffer.bytes();
            // SAFETY: the private destination buffer is fully initialized, has
            // no other users, and both downloads have completed.
            let dst = unsafe {
                let p: *mut c_void = msg_send![&*goal.buffer.object, contents];
                if p.is_null() {
                    return Err(Refused::Memory);
                }
                std::slice::from_raw_parts_mut(p.cast::<u8>(), goal.buffer.len)
            };
            let n = source.bytes;
            for &(y, v) in ys {
                for &(x, u) in xs {
                    let i = (y * source.width + x) * n;
                    let j = (v * goal.width + u) * n;
                    let pixel = src.get(i..i + n).ok_or(Refused::Wrong)?;
                    dst.get_mut(j..j + n)
                        .ok_or(Refused::Wrong)?
                        .copy_from_slice(pixel);
                }
            }
            goal.transfer(self, true)
        })
    }
}
