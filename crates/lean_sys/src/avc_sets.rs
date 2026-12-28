//! Length-prefixed AVC samples may carry new parameter sets before the slices.
#[derive(Default)]
pub(super) struct Sets {
    pub length: u8,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl Sets {
    pub fn update(&mut self, mut sample: &[u8]) -> Option<bool> {
        let n = usize::from(self.length);
        if !matches!(n, 1 | 2 | 4) {
            return None;
        }
        let (mut sps, mut pps) = (Vec::new(), Vec::new());
        while !sample.is_empty() {
            let size = sample
                .get(..n)?
                .iter()
                .fold(0usize, |x, b| x << 8 | usize::from(*b));
            sample = sample.get(n..)?;
            let nal = sample.get(..size)?;
            sample = sample.get(size..)?;
            let sets = match nal.first()? & 31 {
                7 => &mut sps,
                8 => &mut pps,
                1..=5 => break,
                _ => continue,
            };
            if sets.len() >= 32 || size > 32 << 10 {
                return None;
            }
            sets.push(nal.to_vec());
        }
        let mut changed = false;
        for (old, new) in [(&mut self.sps, sps), (&mut self.pps, pps)] {
            if !new.is_empty() && *old != new {
                *old = new;
                changed = true;
            }
        }
        Some(changed)
    }
}

#[test]
fn in_band_changes() {
    let mut sets = Sets {
        length: 2,
        ..Default::default()
    };
    let first = [0, 2, 103, 7, 0, 2, 104, 8, 0, 1, 101];
    assert_eq!(sets.update(&first), Some(true));
    assert_eq!(sets.update(&first), Some(false));
    assert_eq!(sets.update(&[0, 2, 104, 9]), Some(true));
    assert_eq!(sets.sps, [vec![103, 7]]);
    assert_eq!(sets.pps, [vec![104, 9]]);
    assert_eq!(sets.update(&[255, 255, 103]), None);
}
