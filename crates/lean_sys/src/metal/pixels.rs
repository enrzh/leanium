//! How the pictures of [`metal`](super) are written.

use crate::shader::Base;

macro_rules! pixels {
    ($($(#[$doc:meta])* $name:ident = $code:literal, $bytes:literal, $wide:literal x $high:literal, $class:ident;)*) => {
        /// What one pixel is, or a block of them. The numbers in the names are bits; `S` is -1 to 1, `U` and `I` are whole numbers,
        /// `F` are floats, `Srgb` has the curve of screens.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[allow(missing_docs)]
        pub enum Pixels { $($(#[$doc])* $name,)* }

        impl Pixels {
            /// `MTLPixelFormat`, bytes of a block, its width and height, and what one can do with it.
            fn all(self) -> (usize, u32, u32, u32, Class) {
                match self { $(Pixels::$name => ($code, $bytes, $wide, $high, Class::$class),)* }
            }
            /// Each one that there is.
            #[cfg(test)]
            pub(crate) const LIST: &'static [Pixels] = &[$(Pixels::$name),*];
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// Numbers that can be drawn, mixed and smoothed.
    Color,
    /// They can only be read, smoothly.
    Read,
    /// Floats of 32 bits: mixed always, smoothed if the processor can.
    Wide,
    Int,
    Uint,
    Depth,
    DepthStencil,
}

pixels! {
    R8 = 10, 1, 1 x 1, Color;
    R8S = 12, 1, 1 x 1, Read;
    R8U = 13, 1, 1 x 1, Uint;
    R8I = 14, 1, 1 x 1, Int;
    R16U = 23, 2, 1 x 1, Uint;
    R16I = 24, 2, 1 x 1, Int;
    R16F = 25, 2, 1 x 1, Color;
    Rg8 = 30, 2, 1 x 1, Color;
    Rg8S = 32, 2, 1 x 1, Read;
    Rg8U = 33, 2, 1 x 1, Uint;
    Rg8I = 34, 2, 1 x 1, Int;
    R32U = 53, 4, 1 x 1, Uint;
    R32I = 54, 4, 1 x 1, Int;
    R32F = 55, 4, 1 x 1, Wide;
    Rg16U = 63, 4, 1 x 1, Uint;
    Rg16I = 64, 4, 1 x 1, Int;
    Rg16F = 65, 4, 1 x 1, Color;
    Rgba8 = 70, 4, 1 x 1, Color;
    Srgb8 = 71, 4, 1 x 1, Color;
    Rgba8S = 72, 4, 1 x 1, Read;
    Rgba8U = 73, 4, 1 x 1, Uint;
    Rgba8I = 74, 4, 1 x 1, Int;
    Rgb10A2 = 90, 4, 1 x 1, Color;
    Rgb10A2U = 91, 4, 1 x 1, Uint;
    Rg11B10F = 92, 4, 1 x 1, Color;
    Rgb9E5F = 93, 4, 1 x 1, Read;
    Rg32U = 103, 8, 1 x 1, Uint;
    Rg32I = 104, 8, 1 x 1, Int;
    Rg32F = 105, 8, 1 x 1, Wide;
    Rgba16U = 113, 8, 1 x 1, Uint;
    Rgba16I = 114, 8, 1 x 1, Int;
    Rgba16F = 115, 8, 1 x 1, Color;
    Rgba32U = 123, 16, 1 x 1, Uint;
    Rgba32I = 124, 16, 1 x 1, Int;
    Rgba32F = 125, 16, 1 x 1, Wide;
    Bc1 = 130, 8, 4 x 4, Read;
    Bc1Srgb = 131, 8, 4 x 4, Read;
    Bc2 = 132, 16, 4 x 4, Read;
    Bc2Srgb = 133, 16, 4 x 4, Read;
    Bc3 = 134, 16, 4 x 4, Read;
    Bc3Srgb = 135, 16, 4 x 4, Read;
    Bc4 = 140, 8, 4 x 4, Read;
    Bc4S = 141, 8, 4 x 4, Read;
    Bc5 = 142, 16, 4 x 4, Read;
    Bc5S = 143, 16, 4 x 4, Read;
    Bc6F = 150, 16, 4 x 4, Read;
    /// Without a sign.
    Bc6Uf = 151, 16, 4 x 4, Read;
    Bc7 = 152, 16, 4 x 4, Read;
    Bc7Srgb = 153, 16, 4 x 4, Read;
    EacR = 170, 8, 4 x 4, Read;
    EacRS = 172, 8, 4 x 4, Read;
    EacRg = 174, 16, 4 x 4, Read;
    EacRgS = 176, 16, 4 x 4, Read;
    EacRgba = 178, 16, 4 x 4, Read;
    EacSrgba = 179, 16, 4 x 4, Read;
    Etc2 = 180, 8, 4 x 4, Read;
    Etc2Srgb = 181, 8, 4 x 4, Read;
    /// With one bit of alpha.
    Etc2A = 182, 8, 4 x 4, Read;
    Etc2ASrgb = 183, 8, 4 x 4, Read;
    Astc4x4 = 204, 16, 4 x 4, Read;
    Astc5x4 = 205, 16, 5 x 4, Read;
    Astc5x5 = 206, 16, 5 x 5, Read;
    Astc6x5 = 207, 16, 6 x 5, Read;
    Astc6x6 = 208, 16, 6 x 6, Read;
    Astc8x5 = 210, 16, 8 x 5, Read;
    Astc8x6 = 211, 16, 8 x 6, Read;
    Astc8x8 = 212, 16, 8 x 8, Read;
    Astc10x5 = 213, 16, 10 x 5, Read;
    Astc10x6 = 214, 16, 10 x 6, Read;
    Astc10x8 = 215, 16, 10 x 8, Read;
    Astc10x10 = 216, 16, 10 x 10, Read;
    Astc12x10 = 217, 16, 12 x 10, Read;
    Astc12x12 = 218, 16, 12 x 12, Read;
    Astc4x4Srgb = 186, 16, 4 x 4, Read;
    Astc5x4Srgb = 187, 16, 5 x 4, Read;
    Astc5x5Srgb = 188, 16, 5 x 5, Read;
    Astc6x5Srgb = 189, 16, 6 x 5, Read;
    Astc6x6Srgb = 190, 16, 6 x 6, Read;
    Astc8x5Srgb = 192, 16, 8 x 5, Read;
    Astc8x6Srgb = 193, 16, 8 x 6, Read;
    Astc8x8Srgb = 194, 16, 8 x 8, Read;
    Astc10x5Srgb = 195, 16, 10 x 5, Read;
    Astc10x6Srgb = 196, 16, 10 x 6, Read;
    Astc10x8Srgb = 197, 16, 10 x 8, Read;
    Astc10x10Srgb = 198, 16, 10 x 10, Read;
    Astc12x10Srgb = 199, 16, 12 x 10, Read;
    Astc12x12Srgb = 200, 16, 12 x 12, Read;
    Depth16 = 250, 2, 1 x 1, Depth;
    Depth32F = 252, 4, 1 x 1, Depth;
    /// Counts for more than it has when it is written, which it never is.
    Depth32FStencil8 = 260, 8, 1 x 1, DepthStencil;
}

impl Pixels {
    pub(super) fn code(self) -> usize {
        self.all().0
    }
    /// Bytes of a pixel, or of a block of them.
    pub fn bytes(self) -> u32 {
        self.all().1
    }
    /// Width and height of a block, 1 and 1 if there is none.
    pub fn block(self) -> (u32, u32) {
        (self.all().2, self.all().3)
    }
    /// Whether it is written in blocks.
    pub fn is_packed(self) -> bool {
        self.block() != (1, 1)
    }
    /// Bytes of a line of blocks, and how many lines there are.
    pub fn lines(self, width: u32, height: u32) -> (usize, usize) {
        let (_, bytes, wide, high, _) = self.all();
        (width.div_ceil(wide) as usize * bytes as usize, height.div_ceil(high) as usize)
    }
    /// Bytes of an area.
    pub fn size(self, width: u32, height: u32) -> usize {
        let (line, lines) = self.lines(width, height);
        line * lines
    }
    /// Whether it has depths.
    pub fn has_depth(self) -> bool {
        matches!(self.all().4, Class::Depth | Class::DepthStencil)
    }
    /// Whether it has a stencil.
    pub fn has_stencil(self) -> bool {
        self.all().4 == Class::DepthStencil
    }
    /// The kind of number that a program reads or writes.
    pub fn base(self) -> Base {
        match self.all().4 {
            Class::Int => Base::Int,
            Class::Uint => Base::Uint,
            _ => Base::Float,
        }
    }
    /// Whether one can draw colors on it.
    pub fn draws(self) -> bool {
        matches!(self.all().4, Class::Color | Class::Wide | Class::Int | Class::Uint)
    }
    /// Whether new colors can be mixed with it.
    pub fn mixes(self) -> bool {
        matches!(self.all().4, Class::Color | Class::Wide)
    }
    /// Whether it is smooth between its pixels. `wide` says if floats of 32 bits are.
    pub fn smooths(self, wide: bool) -> bool {
        match self.all().4 {
            Class::Color | Class::Read => true,
            Class::Wide => wide,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_have_whole_blocks() {
        assert_eq!(Pixels::Rgba8.size(3, 2), 24);
        assert_eq!(Pixels::Bc1.size(5, 4), 16);
        assert_eq!(Pixels::Astc6x5.lines(7, 11), (32, 3));
        for (i, p) in Pixels::LIST.iter().enumerate() {
            assert!(Pixels::LIST[..i].iter().all(|o| o.code() != p.code()), "{p:?}");
            assert!(!(p.is_packed() && p.draws()), "{p:?}");
        }
    }
}
