//! What CSS sets in a font by the tags of OpenType: features, which choose
//! other glyphs, and axes of variable fonts, which change their outlines.

use crate::fonts::FontRequest;
use crate::opened::Axes;

/// An OpenType feature for all of a text.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FontFeature {
    /// Four letters, such as `tnum`.
    pub tag: [u8; 4],
    /// 0 is off, 1 is on; some features have more than one form.
    pub value: u32,
}

/// The value of an axis of a variable font (CSS `font-variation-settings`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FontVariation {
    /// Four letters, such as `wght`.
    pub tag: [u8; 4],
    bits: u32,
}

impl FontVariation {
    /// Sets an axis. The font limits the value to its range.
    pub fn new(tag: [u8; 4], value: f32) -> Self {
        // Zero has no sign here.
        let bits = (value + 0.0).to_bits();
        Self { tag, bits }
    }
}

/// An axis that a font has.
pub(crate) struct Axis {
    pub tag: [u8; 4],
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

/// Instances of fonts made with the exact values that pages ask for, and with
/// coarse ones after that. Each stays until the page is left, and scripts can
/// ask for another one in every frame.
const EXACT: usize = 2048;
const COARSE: usize = 8192;

/// Changes the axis settings of a face to what a request has on top of weight
/// and slant, and tells whether the optical size is still open. `made` is how
/// many instances of fonts there are.
pub(crate) fn tune(axes: &mut Axes, request: &FontRequest, own: impl Iterator<Item = Axis>, made: usize) -> bool {
    let mut open = true;
    for axis in own {
        let set = request.variations.iter().rfind(|v| v.tag == axis.tag);
        let sized = axis.tag == *b"opsz";
        let value = match set.map(|v| f32::from_bits(v.bits)) {
            Some(v) if v.is_finite() && made < COARSE => v,
            None if sized && !request.optical_sizing => axis.default,
            _ => continue,
        };
        open &= !sized;
        let mut value = value.max(axis.min).min(axis.max);
        if made >= EXACT {
            let step = (axis.max - axis.min) / 64.0;
            value = axis.min + ((value - axis.min) / step).round() * step;
        }
        if !value.is_finite() {
            continue;
        }
        axes.retain(|a| a.0 != axis.tag);
        axes.push((axis.tag, value.to_bits()));
    }
    open
}
