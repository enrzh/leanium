//! Colour profiles of pictures: everything is converted to sRGB.

use moxcms::{
    Chromaticity, CicpProfile, ColorPrimaries, ColorProfile, DataColorSpace, Layout, MatrixCoefficients,
    RenderingIntent, Transform8BitExecutor, TransformOptions,
};
use std::hash::{DefaultHasher, Hash, Hasher};

mod hdr;
use std::sync::{Arc, Mutex};

/// What a file says about its colours.
#[derive(Hash)]
pub(crate) enum Profile {
    Icc(Vec<u8>),
    /// Code points of ITU-T H.273 for the primaries and the transfer curve.
    Codes(u8, u8),
    /// A gamma, and white, red, green and blue as x and y; in 1/100000.
    Gamma(u32, Option<[(u32, u32); 4]>),
}

/// Ready to use.
#[derive(Clone)]
enum Convert {
    /// Through an ICC transform.
    Icc { run: Arc<Transform8BitExecutor>, grey: bool },
    /// High dynamic range: PQ or HLG, mapped down to what an sRGB screen shows.
    Hdr(Arc<hdr::Hdr>),
}

/// Pictures of a page mostly have the same few profiles. `None` is for those
/// that change nothing or are of no use.
type Known = Vec<(u64, Option<Convert>)>;
const MAX_KNOWN: usize = 8;
static KNOWN: Mutex<Known> = Mutex::new(Vec::new());

/// A transform from the four inks of a CMYK profile to sRGB, or `None` if the
/// profile is not one of those.
pub(crate) fn cmyk_to_srgb(icc: &[u8]) -> Option<Arc<Transform8BitExecutor>> {
    let source = ColorProfile::new_from_slice(icc).ok()?;
    if source.color_space != DataColorSpace::Cmyk {
        return None;
    }
    let options = TransformOptions { rendering_intent: RenderingIntent::Perceptual, ..Default::default() };
    source.create_transform_8bit(Layout::Rgba, &ColorProfile::new_srgb(), Layout::Rgb, options).ok()
}

/// One row of inks, 255 for no ink (as Adobe stores them), as RGB.
pub(crate) fn inks_row(transform: &Transform8BitExecutor, inks: &[u8], rgb: &mut [u8]) -> bool {
    let mut straight = [0u8; 4 * 4096];
    for (from, to) in inks.chunks(4 * 4096).zip(rgb.chunks_mut(3 * 4096)) {
        let part = &mut straight[..from.len()];
        for (s, f) in part.iter_mut().zip(from) {
            *s = 255 - f;
        }
        if transform.transform(part, to).is_err() {
            return false;
        }
    }
    true
}

/// Pixels converted at once.
const BATCH: usize = 1024;

/// Converts premultiplied RGBA pixels.
pub(crate) fn to_srgb(pixels: &mut [u8], profile: &Profile) {
    let mut hasher = DefaultHasher::new();
    profile.hash(&mut hasher);
    let key = hasher.finish();
    let convert = {
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        match known.iter().position(|k| k.0 == key) {
            Some(i) => {
                let k = known.remove(i);
                known.push(k);
            }
            None => {
                if known.len() == MAX_KNOWN {
                    known.remove(0);
                }
                known.push((key, prepare(profile)));
            }
        }
        known.last().and_then(|k| k.1.clone())
    };
    let Some(convert) = convert else { return };
    let mut from = [0u8; BATCH * 4];
    let mut to = [0u8; BATCH * 4];
    for batch in pixels.chunks_mut(BATCH * 4) {
        let from = &mut from[..batch.len()];
        from.copy_from_slice(batch);
        let solid = batch.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
        if !solid {
            for p in from.as_chunks_mut::<4>().0 {
                let a = u32::from(p[3]);
                for c in &mut p[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a.max(1)).min(255) as u8;
                }
            }
        }
        let to = &mut to[..batch.len()];
        if !convert.apply(from, to) {
            return;
        }
        for (p, new) in batch.as_chunks_mut::<4>().0.iter_mut().zip(to.as_chunks::<4>().0) {
            let a = u32::from(p[3]);
            for (c, new) in p[..3].iter_mut().zip(new) {
                *c = crate::geometry::div255(u32::from(*new) * a);
            }
        }
    }
}

impl Convert {
    /// From RGBA to RGBA, not premultiplied, of at most [`BATCH`] pixels.
    fn apply(&self, from: &[u8], to: &mut [u8]) -> bool {
        let (run, grey) = match self {
            Convert::Hdr(h) => return h.apply(from, to),
            Convert::Icc { run, grey } => (run, *grey),
        };
        if !grey {
            return run.transform(from, to).is_ok();
        }
        let mut grey = [0u8; BATCH];
        let grey = &mut grey[..from.len() / 4];
        for (g, p) in grey.iter_mut().zip(from.as_chunks::<4>().0) {
            *g = p[0];
        }
        run.transform(grey, to).is_ok()
    }
}

fn set_gamma(profile: &mut ColorProfile, gamma: f64) {
    // As a table, because a plain gamma is only kept to 1/256.
    let table = (0..1024).map(|i| ((f64::from(i) / 1023.0).powf(gamma) * 65535.0).round() as u16);
    let curve = moxcms::ToneReprCurve::Lut(table.collect());
    profile.cicp = None;
    profile.red_trc = Some(curve.clone());
    profile.green_trc = Some(curve.clone());
    profile.blue_trc = Some(curve);
}

/// `None` if the colours are sRGB to within a rounding error, or if the
/// profile is damaged or of another kind of colours.
fn prepare(profile: &Profile) -> Option<Convert> {
    let source = match profile {
        Profile::Icc(data) => {
            let source = ColorProfile::new_from_slice(data).ok()?;
            // A profile that only says "PQ" or "HLG" with code points.
            if let Some(c) = source.cicp.as_ref() {
                let (primaries, transfer) = (c.color_primaries as u8, c.transfer_characteristics as u8);
                if matches!(transfer, 16 | 18) {
                    return hdr::Hdr::new(primaries, transfer).map(|h| Convert::Hdr(Arc::new(h)));
                }
            }
            source
        }
        Profile::Codes(primaries, transfer @ (16 | 18)) => {
            return hdr::Hdr::new(*primaries, *transfer).map(|h| Convert::Hdr(Arc::new(h)));
        }
        Profile::Codes(primaries, transfer) => {
            let codes = CicpProfile {
                color_primaries: (*primaries).try_into().ok()?,
                transfer_characteristics: (*transfer).try_into().ok()?,
                matrix_coefficients: MatrixCoefficients::Identity,
                full_range: true,
            };
            let mut source = ColorProfile::new_from_cicp(codes);
            source.red_trc.as_ref()?;
            if matches!(transfer, 1 | 6 | 14 | 15) {
                // These describe cameras; a screen has this gamma (BT.1886).
                set_gamma(&mut source, 2.4);
            }
            source
        }
        Profile::Gamma(gamma, places) => {
            let mut source = ColorProfile::new_srgb();
            if let Some(places) = places {
                if places.iter().any(|p| p.1 == 0) {
                    return None;
                }
                let place = |(x, y): (u32, u32)| Chromaticity { x: x as f32 / 1e5, y: y as f32 / 1e5 };
                let [white, red, green, blue] = places.map(place);
                source.update_rgb_colorimetry(white.to_xyyb(), ColorPrimaries { red, green, blue });
            }
            if !(10_000..=1_000_000).contains(gamma) {
                return None;
            }
            // Alone, about this gamma stands for sRGB.
            if places.is_none() && gamma.abs_diff(45_455) < 45_455 / 20 {
                return None;
            }
            set_gamma(&mut source, 1e5 / f64::from(*gamma));
            source
        }
    };
    let grey = source.color_space == DataColorSpace::Gray;
    if !grey && source.color_space != DataColorSpace::Rgb {
        return None;
    }
    let options = TransformOptions { rendering_intent: RenderingIntent::Perceptual, ..Default::default() };
    let layout = if grey { Layout::Gray } else { Layout::Rgba };
    let run = source.create_transform_8bit(layout, &ColorProfile::new_srgb(), Layout::Rgba, options).ok()?;
    let convert = Convert::Icc { run, grey };
    // Most profiles are sRGB in some spelling.
    let mut from = Vec::new();
    for i in 0..9 * 9 * 9 {
        let level = |i: i32| (i % 9 * 255 / 8) as u8;
        let px = if grey { [level(i); 3] } else { [level(i), level(i / 9), level(i / 81)] };
        from.extend([px[0], px[1], px[2], 255]);
    }
    let mut to = vec![0; from.len()];
    if !convert.apply(&from, &mut to) || from.iter().zip(&to).all(|(a, b)| a.abs_diff(*b) <= 1) {
        return None;
    }
    Some(convert)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_colours_become_srgb() {
        let p3 = ColorProfile::new_display_p3().encode().expect("encodes");
        let mut px = [200, 50, 50, 255, 255, 0, 0, 255, 90, 90, 90, 255, 64, 64, 64, 128, 0, 0, 0, 0];
        to_srgb(&mut px, &Profile::Icc(p3));
        // Greys and alpha stay; red is outside of sRGB and is cut off.
        assert_eq!(px[4..8], [255, 0, 0, 255]);
        assert_eq!(px[8..], [90, 90, 90, 255, 64, 64, 64, 128, 0, 0, 0, 0]);
        assert!(px[0] > 210 && px[1] < 45, "{px:?}");
    }

    #[test]
    fn srgb_and_damage_change_nothing() {
        let all: Vec<u8> = (0..=255).flat_map(|v| [v, 255 - v, v / 2, 255]).collect();
        let srgb = ColorProfile::new_srgb().encode().expect("encodes");
        let mut profiles = vec![Profile::Icc(Vec::new()), Profile::Icc(vec![1; 200]), Profile::Codes(1, 13)];
        profiles.extend([Profile::Codes(200, 200), Profile::Gamma(0, None), Profile::Gamma(45_455, None), Profile::Gamma(45_455, Some([(0, 0); 4]))]);
        for i in (0..srgb.len()).step_by(7) {
            // Must not panic; some changes make another valid profile.
            let mut bad = srgb.clone();
            bad[i] ^= 0x5a;
            to_srgb(&mut all.clone(), &Profile::Icc(bad));
            to_srgb(&mut all.clone(), &Profile::Icc(srgb[..i].to_vec()));
        }
        profiles.push(Profile::Icc(srgb));
        for p in profiles {
            let mut px = all.clone();
            to_srgb(&mut px, &p);
            assert!(px == all);
        }
    }
}
