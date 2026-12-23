//! Pictures in PQ (SMPTE ST 2084) or HLG (ARIB STD-B67, ITU-R BT.2100), shown
//! on an sRGB screen.
//!
//! The steps, per pixel: the signal of each channel becomes light in units of
//! the reference white of 203 nits (BT.2408); a PQ signal is that light as
//! it is, an HLG signal is made display light of a 1000-nit screen (scene
//! light to the power of 1.2, 1000 nits at the top); the primaries are
//! converted to those of sRGB; each channel is then compressed by a curve that
//! is linear up to about half of reference white and rolls off smoothly to
//! white; colours outside of sRGB are cut off per channel.
//!
//! The curve and the factor 0.51 were fitted to what Chrome 158 for Testing
//! shows for ramps of grey in PQ and HLG on an sRGB screen (see the test; the
//! largest difference of one channel is 5 steps of 255 for PQ and 6 for HLG),
//! because the specifications leave this choice to the user agent.

/// Linear light per level of the signal, the matrix from the primaries, and
/// the curve with the sRGB transfer function, as a table.
pub(super) struct Hdr {
    light: [f32; 256],
    matrix: [[f32; 3]; 3],
    /// For `x` in 0 to 8 reference whites; index is `sqrt(x / 8)` in 4096 steps.
    encode: Vec<u8>,
}

const KNEE: f64 = 0.51;

/// What an sRGB display makes of `x` reference whites.
pub(super) fn tone(x: f64) -> f64 {
    let y = KNEE * x;
    y / (1.0 + y.powf(2.5)).powf(0.4)
}

fn srgb(l: f64) -> u8 {
    let l = l.clamp(0.0, 1.0);
    let v = if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    (v * 255.0 + 0.5) as u8
}

/// Nits of a PQ signal between 0 and 1.
fn pq(e: f64) -> f64 {
    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = 2523.0 / 4096.0 * 128.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = 2413.0 / 4096.0 * 32.0;
    const C3: f64 = 2392.0 / 4096.0 * 32.0;
    let p = e.powf(1.0 / M2);
    10_000.0 * ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
}

/// Scene light, 0 to 1, of an HLG signal.
fn hlg(v: f64) -> f64 {
    const A: f64 = 0.178_832_77;
    const B: f64 = 1.0 - 4.0 * A;
    let c = 0.5 - A * (4.0 * A).ln();
    if v <= 0.5 {
        v * v / 3.0
    } else {
        (((v - c) / A).exp() + B) / 12.0
    }
}

/// Linear light from the primaries to those of sRGB.
fn matrix(primaries: u8) -> Option<[[f32; 3]; 3]> {
    Some(match primaries {
        // BT.709 and the alike.
        1 | 5 | 6 | 7 => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        // BT.2020 and BT.2100.
        9 => [[1.6605, -0.5876, -0.0728], [-0.1246, 1.1329, -0.0083], [-0.0182, -0.1006, 1.1187]],
        // P3 with the white of D65.
        11 | 12 => [[1.2249, -0.2247, 0.0], [-0.0420, 1.0419, 0.0], [-0.0197, -0.0786, 1.0979]],
        _ => return None,
    })
}

impl Hdr {
    /// `None` for primaries that are not known.
    pub fn new(primaries: u8, transfer: u8) -> Option<Hdr> {
        let matrix = matrix(primaries)?;
        let mut light = [0f32; 256];
        for (i, l) in light.iter_mut().enumerate() {
            let v = i as f64 / 255.0;
            let nits = if transfer == 16 { pq(v) } else { 1000.0 * hlg(v).powf(1.2) };
            *l = (nits / 203.0) as f32;
        }
        let encode = (0..=4096).map(|i| srgb(tone(8.0 * (f64::from(i) / 4096.0).powi(2)))).collect();
        Some(Hdr { light, matrix, encode })
    }

    fn channel(&self, x: f32) -> u8 {
        let i = ((x.max(0.0) / 8.0).sqrt() * 4096.0 + 0.5).min(4096.0) as usize;
        self.encode[i]
    }

    /// RGBA to RGBA, not premultiplied.
    pub fn apply(&self, from: &[u8], to: &mut [u8]) -> bool {
        if from.len() != to.len() {
            return false;
        }
        for (f, t) in from.as_chunks::<4>().0.iter().zip(to.as_chunks_mut::<4>().0) {
            let l = [self.light[usize::from(f[0])], self.light[usize::from(f[1])], self.light[usize::from(f[2])]];
            for (c, row) in self.matrix.iter().enumerate() {
                t[c] = self.channel(row[0] * l[0] + row[1] * l[1] + row[2] * l[2]);
            }
            t[3] = f[3];
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Chrome 158 for Testing showed for these inputs of grey (PQ and
    /// HLG, BT.2020) on an sRGB screen: `(input, output)`.
    const PQ: [(u8, u8); 8] = [(16, 1), (32, 5), (64, 30), (96, 70), (128, 132), (148, 187), (160, 213), (192, 255)];
    const HLG: [(u8, u8); 9] = [(0, 0), (32, 14), (64, 43), (96, 71), (128, 99), (160, 135), (192, 189), (224, 228), (255, 255)];

    fn grey(h: &Hdr, v: u8) -> [u8; 3] {
        let mut to = [0; 4];
        assert!(h.apply(&[v, v, v, 255], &mut to));
        [to[0], to[1], to[2]]
    }

    #[test]
    fn grey_ramps_follow_what_chrome_shows() {
        let pq = Hdr::new(9, 16).unwrap();
        for (i, o) in PQ {
            let got = grey(&pq, i);
            assert!(got[0].abs_diff(o) <= 8 && got[0] == got[1] && got[1] == got[2], "pq {i}: {got:?} want {o}");
        }
        let hlg = Hdr::new(9, 18).unwrap();
        for (i, o) in HLG {
            let got = grey(&hlg, i);
            assert!(got[0].abs_diff(o) <= 8, "hlg {i}: {got:?} want {o}");
        }
    }

    #[test]
    fn colours_outside_srgb_are_cut_off() {
        let pq = Hdr::new(9, 16).unwrap();
        let mut to = [0; 4];
        pq.apply(&[128, 64, 32, 200], &mut to);
        // Chrome: (165, 0, 0).
        assert!(to[0].abs_diff(165) <= 10 && to[1] == 0 && to[2] == 0 && to[3] == 200, "{to:?}");
        pq.apply(&[255, 0, 0, 255], &mut to);
        assert!(to[0] >= 250 && to[1] == 0 && to[2] == 0, "{to:?}");
        assert!(Hdr::new(200, 16).is_none());
    }

    #[test]
    fn through_the_profile_code_points() {
        // Premultiplied, half transparent: the colours are mapped as they are.
        let mut px = [74, 74, 74, 128, 0, 0, 0, 0];
        super::super::to_srgb(&mut px, &super::super::Profile::Codes(9, 16));
        assert_ne!(px[0], 74);
        assert!(px[0] == px[1] && px[1] == px[2] && px[3] == 128);
        assert_eq!(px[4..], [0, 0, 0, 0]);
    }
}
