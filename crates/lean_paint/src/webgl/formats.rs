//! How the pixels of textures and renderbuffers are kept, for each format that script can name.

use lean_sys::metal::Pixels;
use lean_sys::shader::Base;

use super::names::*;
use super::Extension;

/// Whether one can draw on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Draws {
    No,
    Yes,
    /// If the page has asked for one of the extensions for that.
    Float,
    Half,
}

/// The format of an image.
#[derive(Debug, PartialEq, Eq)]
pub struct Format {
    /// What script calls it.
    pub internal: u32,
    /// Which parts it has: `RGBA`, `RED`, `DEPTH_COMPONENT` ...
    pub base: u32,
    pub pixels: Pixels,
    pub draws: Draws,
    /// The formats and types of pixels that can go into it.
    pub takes: &'static [(u32, u32)],
}

const UB: u32 = UNSIGNED_BYTE;
const HF: u32 = HALF_FLOAT;
const REV: u32 = UNSIGNED_INT_2_10_10_10_REV;

macro_rules! formats {
    ($name:ident: $($internal:ident $base:ident $pixels:ident $draws:ident [$($format:ident $kind:ident),*];)*) => {
        static $name: &[Format] = &[$(Format {
            internal: $internal, base: $base, pixels: Pixels::$pixels, draws: Draws::$draws, takes: &[$(($format, $kind)),*],
        }),*];
    };
}

// The names without a size, which take the size of what goes into them.
formats! { PLAIN:
    RGBA RGBA Rgba8 Yes [RGBA UB, RGBA UNSIGNED_SHORT_4_4_4_4, RGBA UNSIGNED_SHORT_5_5_5_1];
    RGB RGB Rgba8 Yes [RGB UB, RGB UNSIGNED_SHORT_5_6_5];
    LUMINANCE_ALPHA LUMINANCE_ALPHA Rgba8 No [LUMINANCE_ALPHA UB];
    LUMINANCE LUMINANCE Rgba8 No [LUMINANCE UB];
    ALPHA ALPHA Rgba8 No [ALPHA UB];
}

// With `OES_texture_float`, `OES_texture_half_float` and `WEBGL_depth_texture`.
formats! { FLOATS:
    RGBA RGBA Rgba32F Float [RGBA FLOAT];
    RGB RGB Rgba32F Float [RGB FLOAT];
    LUMINANCE_ALPHA LUMINANCE_ALPHA Rgba32F No [LUMINANCE_ALPHA FLOAT];
    LUMINANCE LUMINANCE Rgba32F No [LUMINANCE FLOAT];
    ALPHA ALPHA Rgba32F No [ALPHA FLOAT];
}
formats! { HALVES:
    RGBA RGBA Rgba16F Half [RGBA HALF_FLOAT_OES];
    RGB RGB Rgba16F Half [RGB HALF_FLOAT_OES];
    LUMINANCE_ALPHA LUMINANCE_ALPHA Rgba16F No [LUMINANCE_ALPHA HALF_FLOAT_OES];
    LUMINANCE LUMINANCE Rgba16F No [LUMINANCE HALF_FLOAT_OES];
    ALPHA ALPHA Rgba16F No [ALPHA HALF_FLOAT_OES];
}
formats! { DEPTHS:
    DEPTH_COMPONENT DEPTH_COMPONENT Depth16 Yes [DEPTH_COMPONENT UNSIGNED_SHORT];
    DEPTH_COMPONENT DEPTH_COMPONENT Depth32F Yes [DEPTH_COMPONENT UNSIGNED_INT];
    DEPTH_STENCIL DEPTH_STENCIL Depth32FStencil8 Yes [DEPTH_STENCIL UNSIGNED_INT_24_8];
}

// Those of WebGL 2.
formats! { SIZED:
    RGBA8 RGBA Rgba8 Yes [RGBA UB];
    SRGB8_ALPHA8 RGBA Srgb8 Yes [RGBA UB];
    RGB5_A1 RGBA Rgba8 Yes [RGBA UB, RGBA UNSIGNED_SHORT_5_5_5_1, RGBA REV];
    RGBA4 RGBA Rgba8 Yes [RGBA UB, RGBA UNSIGNED_SHORT_4_4_4_4];
    RGB10_A2 RGBA Rgb10A2 Yes [RGBA REV];
    RGBA16F RGBA Rgba16F Half [RGBA HF, RGBA FLOAT];
    RGBA32F RGBA Rgba32F Float [RGBA FLOAT];
    RGBA8_SNORM RGBA Rgba8S No [RGBA BYTE];
    RGBA8UI RGBA Rgba8U Yes [RGBA_INTEGER UB];
    RGBA8I RGBA Rgba8I Yes [RGBA_INTEGER BYTE];
    RGB10_A2UI RGBA Rgb10A2U Yes [RGBA_INTEGER REV];
    RGBA16UI RGBA Rgba16U Yes [RGBA_INTEGER UNSIGNED_SHORT];
    RGBA16I RGBA Rgba16I Yes [RGBA_INTEGER SHORT];
    RGBA32UI RGBA Rgba32U Yes [RGBA_INTEGER UNSIGNED_INT];
    RGBA32I RGBA Rgba32I Yes [RGBA_INTEGER INT];
    RGB8 RGB Rgba8 Yes [RGB UB];
    SRGB8 RGB Srgb8 No [RGB UB];
    RGB565 RGB Rgba8 Yes [RGB UB, RGB UNSIGNED_SHORT_5_6_5];
    RGB8_SNORM RGB Rgba8S No [RGB BYTE];
    R11F_G11F_B10F RGB Rg11B10F Float [RGB UNSIGNED_INT_10F_11F_11F_REV, RGB HF, RGB FLOAT];
    RGB9_E5 RGB Rgb9E5F No [RGB UNSIGNED_INT_5_9_9_9_REV, RGB HF, RGB FLOAT];
    RGB16F RGB Rgba16F No [RGB HF, RGB FLOAT];
    RGB32F RGB Rgba32F No [RGB FLOAT];
    RGB8UI RGB Rgba8U No [RGB_INTEGER UB];
    RGB8I RGB Rgba8I No [RGB_INTEGER BYTE];
    RGB16UI RGB Rgba16U No [RGB_INTEGER UNSIGNED_SHORT];
    RGB16I RGB Rgba16I No [RGB_INTEGER SHORT];
    RGB32UI RGB Rgba32U No [RGB_INTEGER UNSIGNED_INT];
    RGB32I RGB Rgba32I No [RGB_INTEGER INT];
    RG8 RG Rg8 Yes [RG UB];
    RG8_SNORM RG Rg8S No [RG BYTE];
    RG16F RG Rg16F Half [RG HF, RG FLOAT];
    RG32F RG Rg32F Float [RG FLOAT];
    RG8UI RG Rg8U Yes [RG_INTEGER UB];
    RG8I RG Rg8I Yes [RG_INTEGER BYTE];
    RG16UI RG Rg16U Yes [RG_INTEGER UNSIGNED_SHORT];
    RG16I RG Rg16I Yes [RG_INTEGER SHORT];
    RG32UI RG Rg32U Yes [RG_INTEGER UNSIGNED_INT];
    RG32I RG Rg32I Yes [RG_INTEGER INT];
    R8 RED R8 Yes [RED UB];
    R8_SNORM RED R8S No [RED BYTE];
    R16F RED R16F Half [RED HF, RED FLOAT];
    R32F RED R32F Float [RED FLOAT];
    R8UI RED R8U Yes [RED_INTEGER UB];
    R8I RED R8I Yes [RED_INTEGER BYTE];
    R16UI RED R16U Yes [RED_INTEGER UNSIGNED_SHORT];
    R16I RED R16I Yes [RED_INTEGER SHORT];
    R32UI RED R32U Yes [RED_INTEGER UNSIGNED_INT];
    R32I RED R32I Yes [RED_INTEGER INT];
    DEPTH_COMPONENT16 DEPTH_COMPONENT Depth16 Yes [DEPTH_COMPONENT UNSIGNED_SHORT, DEPTH_COMPONENT UNSIGNED_INT];
    DEPTH_COMPONENT24 DEPTH_COMPONENT Depth32F Yes [DEPTH_COMPONENT UNSIGNED_INT];
    DEPTH_COMPONENT32F DEPTH_COMPONENT Depth32F Yes [DEPTH_COMPONENT FLOAT];
    DEPTH24_STENCIL8 DEPTH_STENCIL Depth32FStencil8 Yes [DEPTH_STENCIL UNSIGNED_INT_24_8];
    DEPTH32F_STENCIL8 DEPTH_STENCIL Depth32FStencil8 Yes [DEPTH_STENCIL FLOAT_32_UNSIGNED_INT_24_8_REV];
}

// Only for renderbuffers.
formats! { RENDERS:
    STENCIL_INDEX8 STENCIL_INDEX8 Depth32FStencil8 Yes [];
    DEPTH_STENCIL DEPTH_STENCIL Depth32FStencil8 Yes [];
}

macro_rules! packed {
    ($($extension:ident: $($internal:literal $base:ident $pixels:ident),*;)*) => {
        static PACKED: &[(Extension, Format)] = &[$($((Extension::$extension, Format {
            internal: $internal, base: $base, pixels: Pixels::$pixels, draws: Draws::No, takes: &[],
        }),)*)*];
    };
}

packed! {
    WEBGL_compressed_texture_s3tc: 0x83f0 RGB Bc1, 0x83f1 RGBA Bc1, 0x83f2 RGBA Bc2, 0x83f3 RGBA Bc3;
    WEBGL_compressed_texture_s3tc_srgb: 0x8c4c RGB Bc1Srgb, 0x8c4d RGBA Bc1Srgb, 0x8c4e RGBA Bc2Srgb, 0x8c4f RGBA Bc3Srgb;
    EXT_texture_compression_rgtc: 0x8dbb RED Bc4, 0x8dbc RED Bc4S, 0x8dbd RG Bc5, 0x8dbe RG Bc5S;
    EXT_texture_compression_bptc: 0x8e8c RGBA Bc7, 0x8e8d RGBA Bc7Srgb, 0x8e8e RGB Bc6F, 0x8e8f RGB Bc6Uf;
    WEBGL_compressed_texture_etc: 0x9270 RED EacR, 0x9271 RED EacRS, 0x9272 RG EacRg, 0x9273 RG EacRgS, 0x9274 RGB Etc2,
        0x9275 RGB Etc2Srgb, 0x9276 RGBA Etc2A, 0x9277 RGBA Etc2ASrgb, 0x9278 RGBA EacRgba, 0x9279 RGBA EacSrgba;
    WEBGL_compressed_texture_astc: 0x93b0 RGBA Astc4x4, 0x93b1 RGBA Astc5x4, 0x93b2 RGBA Astc5x5, 0x93b3 RGBA Astc6x5, 0x93b4 RGBA Astc6x6,
        0x93b5 RGBA Astc8x5, 0x93b6 RGBA Astc8x6, 0x93b7 RGBA Astc8x8, 0x93b8 RGBA Astc10x5, 0x93b9 RGBA Astc10x6, 0x93ba RGBA Astc10x8,
        0x93bb RGBA Astc10x10, 0x93bc RGBA Astc12x10, 0x93bd RGBA Astc12x12,
        0x93d0 RGBA Astc4x4Srgb, 0x93d1 RGBA Astc5x4Srgb, 0x93d2 RGBA Astc5x5Srgb, 0x93d3 RGBA Astc6x5Srgb, 0x93d4 RGBA Astc6x6Srgb,
        0x93d5 RGBA Astc8x5Srgb, 0x93d6 RGBA Astc8x6Srgb, 0x93d7 RGBA Astc8x8Srgb, 0x93d8 RGBA Astc10x5Srgb, 0x93d9 RGBA Astc10x6Srgb,
        0x93da RGBA Astc10x8Srgb, 0x93db RGBA Astc10x10Srgb, 0x93dc RGBA Astc12x10Srgb, 0x93dd RGBA Astc12x12Srgb;
}

/// The format of the drawing buffer.
pub fn screen(alpha: bool) -> &'static Format {
    // It has the same pixels in both cases.
    &PLAIN[usize::from(!alpha)]
}

/// That of a renderbuffer that has none yet.
pub fn first() -> &'static Format {
    // `RGBA4`, as the tests say.
    &SIZED[3]
}

/// What the page may use.
#[derive(Clone, Copy, Debug)]
pub struct Rights {
    pub is_two: bool,
    /// A bit for each [`Extension`].
    pub extensions: u32,
}

impl Rights {
    pub fn has(self, extension: Extension) -> bool {
        self.extensions & 1 << extension as u32 != 0
    }

    /// All formats of images that are not packed.
    fn all(self) -> impl Iterator<Item = &'static Format> {
        let lists = [
            (true, PLAIN),
            (self.is_two, SIZED),
            (self.has(Extension::OES_texture_float), FLOATS),
            (self.has(Extension::OES_texture_half_float), HALVES),
            (self.has(Extension::WEBGL_depth_texture), DEPTHS),
        ];
        lists.into_iter().filter(|l| l.0).flat_map(|l| l.1)
    }

    /// The format of a new image that gets such pixels, or the error.
    pub fn image(self, internal: u32, format: u32, kind: u32) -> Result<&'static Format, u32> {
        if let Some(found) = self.all().find(|f| f.internal == internal && f.takes.contains(&(format, kind))) {
            return Ok(found);
        }
        let any = |test: &dyn Fn(&(u32, u32)) -> bool| self.all().any(|f| f.takes.iter().any(test));
        if !any(&|t| t.0 == format) || !any(&|t| t.1 == kind) {
            return Err(INVALID_ENUM);
        }
        let known = self.all().any(|f| f.internal == internal);
        Err(if known { INVALID_OPERATION } else { INVALID_VALUE })
    }

    /// Checks the format and type of pixels alone.
    pub fn takes(self, format: u32, kind: u32) -> Result<(), u32> {
        let any = |test: &dyn Fn(&(u32, u32)) -> bool| self.all().any(|f| f.takes.iter().any(test));
        match (any(&|t| t.0 == format) && any(&|t| t.1 == kind), any(&|t| *t == (format, kind))) {
            (false, _) => Err(INVALID_ENUM),
            (_, false) => Err(INVALID_OPERATION),
            _ => Ok(()),
        }
    }

    /// A format with a size, for `texStorage`.
    pub fn sized(self, internal: u32) -> Option<&'static Format> {
        SIZED.iter().find(|f| f.internal == internal).filter(|_| self.is_two).or_else(|| self.packed(internal))
    }

    /// The format of an image whose pixels are copied from a framebuffer.
    pub fn copied(self, internal: u32) -> Option<&'static Format> {
        self.all().find(|f| f.internal == internal)
    }

    pub fn packed(self, internal: u32) -> Option<&'static Format> {
        PACKED.iter().find(|(e, f)| f.internal == internal && self.has(*e)).map(|p| &p.1)
    }

    /// The names of all packed ones.
    pub fn all_packed(self) -> Vec<u32> {
        PACKED.iter().filter(|p| self.has(p.0)).map(|p| p.1.internal).collect()
    }

    pub fn renderbuffer(self, internal: u32) -> Option<&'static Format> {
        let old = matches!(internal, RGBA4 | RGB5_A1 | RGB565 | DEPTH_COMPONENT16);
        // The names of the extensions for WebGL 1.
        let float = matches!(internal, RGBA32F | RGBA16F) && !self.is_two;
        let mut all = SIZED.iter().filter(|_| self.is_two || old || float).chain(RENDERS);
        all.find(|f| f.internal == internal && self.draws(f))
    }

    /// Whether one can draw on it.
    pub fn draws(self, format: &Format) -> bool {
        use Extension::*;
        let float = [EXT_color_buffer_float, WEBGL_color_buffer_float].iter().any(|e| self.has(*e));
        match format.draws {
            Draws::No => false,
            Draws::Yes => true,
            Draws::Float => float,
            // Asking for the larger ones makes the smaller ones work too.
            Draws::Half => float || self.has(EXT_color_buffer_half_float),
        }
    }

    /// Whether it is smooth between its pixels.
    pub fn smooths(self, format: &Format) -> bool {
        let is_half = matches!(format.pixels, Pixels::R16F | Pixels::Rg16F | Pixels::Rgba16F);
        if is_half && !self.is_two {
            return self.has(Extension::OES_texture_half_float_linear);
        }
        format.pixels.smooths(self.has(Extension::OES_texture_float_linear))
    }
}

impl Format {
    pub fn has_alpha(&self) -> bool {
        matches!(self.base, RGBA | ALPHA | LUMINANCE_ALPHA)
    }

    pub fn is_depth(&self) -> bool {
        self.pixels.has_depth()
    }

    /// Bits of red, green, blue, alpha, depth and stencil.
    pub fn bits(&self) -> [u32; 6] {
        let each = match self.internal {
            RGBA4 => [4, 4, 4, 4],
            RGB5_A1 => [5, 5, 5, 1],
            RGB565 => [5, 6, 5, 0],
            RGB10_A2 | RGB10_A2UI => [10, 10, 10, 2],
            R11F_G11F_B10F => [11, 11, 10, 0],
            RGB9_E5 => [9, 9, 9, 0],
            _ => {
                let parts = match self.base {
                    RED => 1,
                    RG => 2,
                    _ => 4,
                };
                [self.pixels.bytes() * 8 / parts; 4]
            }
        };
        let [r, g, b, a] = each;
        let depth = match self.internal {
            DEPTH_COMPONENT32F | DEPTH32F_STENCIL8 => 32,
            _ if self.pixels == Pixels::Depth16 => 16,
            _ => 24,
        };
        match self.base {
            RGBA => [r, g, b, a, 0, 0],
            RGB => [r, g, b, 0, 0, 0],
            RG => [r, g, 0, 0, 0, 0],
            RED => [r, 0, 0, 0, 0, 0],
            DEPTH_COMPONENT => [0, 0, 0, 0, depth, 0],
            DEPTH_STENCIL => [0, 0, 0, 0, depth, 8],
            STENCIL_INDEX8 => [0, 0, 0, 0, 0, 8],
            _ => [0; 6],
        }
    }

    /// The type of its numbers, as `FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE` says it.
    pub fn component(&self) -> u32 {
        use Pixels::*;
        match (self.pixels.base(), self.pixels) {
            (Base::Int, _) => INT,
            (Base::Uint, _) => UNSIGNED_INT,
            (_, R16F | Rg16F | Rgba16F | R32F | Rg32F | Rgba32F | Rg11B10F | Rgb9E5F) => FLOAT,
            _ if self.internal == DEPTH_COMPONENT32F || self.internal == DEPTH32F_STENCIL8 => FLOAT,
            _ => UNSIGNED_NORMALIZED,
        }
    }

    /// The bytes of a pixel that has nothing, if they are not all 0: what has no alpha is solid, though there is a place for it.
    pub fn blank(&self) -> Option<Vec<u8>> {
        use Pixels::*;
        if self.base != RGB && self.base != LUMINANCE {
            return None;
        }
        Some(match self.pixels {
            Rgba8 | Srgb8 => vec![0, 0, 0, 255],
            Rgba8S => vec![0, 0, 0, 127],
            Rgba8U | Rgba8I => vec![0, 0, 0, 1],
            Rgba16U | Rgba16I => vec![0, 0, 0, 0, 0, 0, 1, 0],
            Rgba16F => vec![0, 0, 0, 0, 0, 0, 0, 0x3c],
            Rgba32U | Rgba32I => [[0; 12].as_slice(), &[1, 0, 0, 0]].concat(),
            Rgba32F => [[0; 12].as_slice(), &1f32.to_le_bytes()].concat(),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_what_the_rights_allow() {
        let one = Rights { is_two: false, extensions: 0 };
        assert_eq!(one.image(RGBA, RGBA, UB).unwrap().pixels, Pixels::Rgba8);
        assert_eq!(one.image(RGBA, RGBA, FLOAT), Err(INVALID_ENUM));
        assert_eq!(one.image(RGBA, RGB, UB), Err(INVALID_OPERATION));
        assert_eq!(one.image(RGBA8, RGBA, UB), Err(INVALID_VALUE));
        let more = Rights { is_two: false, extensions: 1 << Extension::OES_texture_float as u32 };
        assert_eq!(more.image(RGBA, RGBA, FLOAT).unwrap().pixels, Pixels::Rgba32F);
        assert!(!more.draws(more.image(RGBA, RGBA, FLOAT).unwrap()));
        let two = Rights { is_two: true, extensions: 0 };
        assert_eq!(two.image(RGBA16F, RGBA, FLOAT).unwrap().pixels, Pixels::Rgba16F);
        assert_eq!(two.image(RGBA32F, RGBA, HF), Err(INVALID_OPERATION));
        assert!(two.packed(0x83f1).is_none() && two.sized(RGBA).is_none() && two.renderbuffer(RGB9_E5).is_none());
        assert!(one.renderbuffer(RGBA8).is_none() && one.renderbuffer(DEPTH_STENCIL).is_some());
    }

    #[test]
    fn blanks_have_the_size_of_a_pixel() {
        for f in [PLAIN, FLOATS, HALVES, SIZED].into_iter().flatten() {
            assert!(f.blank().is_none_or(|b| b.len() == f.pixels.bytes() as usize), "{f:?}");
        }
    }
}

#[test]
fn depth_bits_follow_the_requested_format() {
    let rights = Rights { is_two: true, extensions: 0 };
    for (name, bits) in [(DEPTH_COMPONENT16, 16), (DEPTH_COMPONENT24, 24), (DEPTH_COMPONENT32F, 32), (DEPTH24_STENCIL8, 24), (DEPTH32F_STENCIL8, 32)] {
        assert_eq!(rights.sized(name).unwrap().bits()[4], bits);
    }
}
