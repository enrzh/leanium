//! Pixels that wait: those of rows with holes for far frames, as the page has painted them.
//! Only when a frame shows something else they are needed again. Most of them are the same as
//! the one before (paper, holes), so runs of one color are kept as one. Nothing is lost, and
//! what is all different takes one part in 32,000 more.

/// Most pixels of one part.
const MOST: usize = 1 << 15;
/// A run is only worth its own part from here on.
const LEAST: usize = 4;

/// Pixels, packed.
pub(super) struct Packed {
    /// Parts: how many pixels, twice, and one more if all are the same; then that one, or
    /// all of them.
    parts: Box<[u32]>,
    /// How many there are in all.
    pixels: usize,
}

impl Packed {
    /// `rgba` has four bytes for each.
    pub fn new(rgba: &[u8]) -> Packed {
        // A row may include a second plane. Read both directly, without
        // allocating an unpacked copy of the whole row.
        let all = rgba.as_chunks::<4>().0;
        let mut parts = Vec::new();
        let mut put = |same: bool, pixels: &[[u8; 4]]| {
            for part in pixels.chunks(MOST) {
                parts.push((part.len() as u32) << 1 | u32::from(same));
                let values = if same { &part[..1] } else { part };
                parts.extend(values.iter().copied().map(u32::from_ne_bytes));
            }
        };
        let mut rest = 0;
        let mut at = 0;
        for run in all.chunk_by(|a, b| a == b) {
            if run.len() >= LEAST {
                put(false, &all[rest..at]);
                put(true, run);
                rest = at + run.len();
            }
            at += run.len();
        }
        put(false, &all[rest..]);
        Packed { parts: parts.into(), pixels: all.len() }
    }

    /// Bytes that it takes.
    pub fn bytes(&self) -> usize {
        self.parts.len() * 4
    }

    /// The pixels as they were.
    pub fn open(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels * 4);
        let mut rest = &self.parts[..];
        while let Some((head, tail)) = rest.split_first() {
            let (length, same) = ((head >> 1) as usize, head & 1 == 1);
            let Some((own, next)) = tail.split_at_checked(if same { 1 } else { length }) else { break };
            match own {
                [one] if same => out.extend(std::iter::repeat_n(one.to_ne_bytes(), length).flatten()),
                all => out.extend(all.iter().flat_map(|p| p.to_ne_bytes())),
            }
            rest = next;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_can_cross_the_backdrop_boundary() {
        let front = [[1, 2, 3, 255].repeat(3), [0; 4].repeat(MOST - 1)].concat();
        let back = [[0; 4].repeat(MOST), [3, 2, 1, 255].repeat(2)].concat();
        let row = [front, back].concat();
        let packed = Packed::new(&row);
        assert!(packed.bytes() < 80);
        assert_eq!(packed.open(), row);
    }

    #[test]
    fn pixels_come_back_as_they_were() {
        let run = |n: usize| [1, 2, 3, 4].repeat(n);
        let mixed: Vec<u8> = (0..40_000u32).flat_map(u32::to_ne_bytes).collect();
        for all in [Vec::new(), run(1), run(3), run(100_000), mixed.clone(), [run(3), mixed.clone(), run(50), mixed.clone()].concat()] {
            assert!(Packed::new(&all).open() == all);
        }
        assert!(Packed::new(&run(100_000)).bytes() < 64);
        assert!(Packed::new(&mixed).bytes() <= mixed.len() + 8);
    }
}
