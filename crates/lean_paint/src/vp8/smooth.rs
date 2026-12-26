//! Smooths the edges between blocks (RFC 6386, section 15).

/// How strongly the edges of a large block are smoothed.
pub(crate) struct Edges {
    /// Largest step over an edge of the block, and over one inside of it.
    outer: i16,
    inside: i16,
    /// Largest step between pixels next to it.
    flat: i16,
    /// A step there from which on an edge counts as part of the picture.
    sharp: i16,
}

/// Eight pixels across an edge, for `N` places along it.
type Across<const N: usize> = [[i16; N]; 8];

fn limit(v: i16) -> i16 {
    v.clamp(-128, 127)
}

impl Edges {
    /// `None` if nothing is smoothed. `key` for a picture that stands alone.
    pub fn new(level: i32, sharpness: i32, key: bool) -> Option<Self> {
        if level == 0 {
            return None;
        }
        let flat = match sharpness {
            0 => level,
            1..=4 => (level >> 1).min(9 - sharpness),
            _ => (level >> 2).min(9 - sharpness),
        };
        let flat = flat.max(1);
        let sharp = match (level, key) {
            (40.., true) => 2,
            (40.., false) => 3,
            (20.., false) => 2,
            (15.., _) => 1,
            _ => 0,
        };
        Some(Self {
            outer: ((level + 2) * 2 + flat) as i16,
            inside: (level * 2 + flat) as i16,
            flat: flat as i16,
            sharp,
        })
    }

    /// Smooths a block of a plane at `at`. `near` says whether there are
    /// blocks to the left and above, `inner` whether edges inside count.
    pub fn normal<const N: usize>(&self, lines: &mut [u8], at: usize, stride: usize, near: (bool, bool), inner: bool) {
        for (next, before, along) in [(1, near.0, stride), (stride, near.1, 1)] {
            for edge in (0..N).step_by(4) {
                if !(if edge == 0 { before } else { inner }) {
                    continue;
                }
                let place = at + edge * next - 4 * next;
                let mut pixels = read::<N>(lines, place, next, along);
                self.filter(&mut pixels, edge == 0);
                write(lines, place, next, along, &pixels);
            }
        }
    }

    /// The simple kind, only for luma.
    pub fn simple(&self, lines: &mut [u8], at: usize, stride: usize, near: (bool, bool), inner: bool) {
        for (next, before, along) in [(1, near.0, stride), (stride, near.1, 1)] {
            for edge in (0..16).step_by(4) {
                if !(if edge == 0 { before } else { inner }) {
                    continue;
                }
                let place = at + edge * next - 4 * next;
                let mut pixels = read::<16>(lines, place, next, along);
                let most = if edge == 0 { self.outer } else { self.inside };
                for i in 0..16 {
                    let [p1, p0, q0, q1] = [2, 3, 4, 5].map(|k: usize| pixels[k][i]);
                    if (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 <= most {
                        let step = limit(limit(p1 - q1) + 3 * (q0 - p0));
                        pixels[3][i] = limit(p0 + (limit(step + 3) >> 3));
                        pixels[4][i] = limit(q0 - (limit(step + 4) >> 3));
                    }
                }
                write(lines, place, next, along, &pixels);
            }
        }
    }

    /// Smooths all places along an edge at once. There are no branches, so
    /// that the compiler can use vectors.
    #[inline]
    fn filter<const N: usize>(&self, pixels: &mut Across<N>, outer: bool) {
        let most = if outer { self.outer } else { self.inside };
        let [p3, p2, p1, p0, q0, q1, q2, q3] = pixels;
        for i in 0..N {
            let far = |a: i16, b: i16| (a - b).abs();
            let steps = far(p3[i], p2[i])
                .max(far(p2[i], p1[i]))
                .max(far(q2[i], q1[i]))
                .max(far(q3[i], q2[i]));
            let near = far(p1[i], p0[i]).max(far(q1[i], q0[i]));
            let on = (far(p0[i], q0[i]) * 2 + far(p1[i], q1[i]) / 2 <= most) & (steps.max(near) <= self.flat);
            // 0 or -1, for `&`.
            let on = -i16::from(on);
            let sharp = -i16::from(near > self.sharp);
            let wide = limit(p1[i] - q1[i]);
            let base = 3 * (q0[i] - p0[i]);
            if outer {
                let step = limit(wide + base);
                // Sharp edges change only the two pixels next to them.
                let (up, down) = (limit(step + 3) >> 3, limit(step + 4) >> 3);
                let part = |factor: i16| (factor * step + 63) >> 7;
                let up = up & sharp | part(27) & !sharp;
                let down = down & sharp | part(27) & !sharp;
                p0[i] = limit(p0[i] + (up & on));
                q0[i] = limit(q0[i] - (down & on));
                let rest = !sharp & on;
                p1[i] = limit(p1[i] + (part(18) & rest));
                q1[i] = limit(q1[i] - (part(18) & rest));
                p2[i] = limit(p2[i] + (part(9) & rest));
                q2[i] = limit(q2[i] - (part(9) & rest));
            } else {
                let step = limit((wide & sharp) + base);
                let (up, down) = (limit(step + 3) >> 3, limit(step + 4) >> 3);
                p0[i] = limit(p0[i] + (up & on));
                q0[i] = limit(q0[i] - (down & on));
                let half = (down + 1) >> 1 & !sharp & on;
                p1[i] = limit(p1[i] + half);
                q1[i] = limit(q1[i] - half);
            }
        }
    }
}

/// Reads the pixels across an edge, less 128. `next` is the step from one to
/// the next across it, `along` that to the next place.
#[inline]
fn read<const N: usize>(lines: &[u8], at: usize, next: usize, along: usize) -> Across<N> {
    let mut out = [[0; N]; 8];
    if along == 1 {
        for (k, row) in out.iter_mut().enumerate() {
            for (v, p) in row.iter_mut().zip(&lines[at + k * next..][..N]) {
                *v = i16::from(*p) - 128;
            }
        }
    } else {
        for i in 0..N {
            for (row, p) in out.iter_mut().zip(&lines[at + i * along..][..8]) {
                row[i] = i16::from(*p) - 128;
            }
        }
    }
    out
}

/// Puts back what [`read`] read, but for the first and the last, which stay.
#[inline]
fn write<const N: usize>(lines: &mut [u8], at: usize, next: usize, along: usize, pixels: &Across<N>) {
    let byte = |v: i16| (v + 128) as u8;
    if along == 1 {
        for (k, row) in pixels.iter().enumerate().take(7).skip(1) {
            for (p, v) in lines[at + k * next..][..N].iter_mut().zip(row) {
                *p = byte(*v);
            }
        }
    } else {
        for i in 0..N {
            for (p, row) in lines[at + i * along..][..8].iter_mut().zip(pixels) {
                *p = byte(row[i]);
            }
        }
    }
}
