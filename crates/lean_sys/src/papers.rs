//! PDF files, read and drawn by Core Graphics. The system parses the file in
//! this process, so only `leanium-decode` calls this, behind its fence. The
//! browser goes through `lean_decode`.
//!
//! Core Graphics draws what is on the pages. It runs no script of the file and
//! follows no link. What is in annotations and forms is not drawn.

use crate::PageVec;

/// Why a file is not opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It wants a password.
    Locked,
    /// It is no PDF file, or damaged, or none of its pages can be shown.
    Damaged,
}

/// Which part of a page to draw, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    /// The size of the whole page.
    pub page: (f32, f32),
    /// Where its upper left corner is, seen from that of the picture.
    pub corner: (f32, f32),
    /// The size of the picture.
    pub size: (u32, u32),
}

impl Cut {
    /// Whether it is one that can be drawn with no more than `most` pixels.
    pub fn is_sound(&self, most: u64) -> bool {
        let side = |v: f32| v > 0.0 && v <= 1e6;
        let place = |v: f32| v.abs() <= 1e6;
        let area = u64::from(self.size.0).saturating_mul(u64::from(self.size.1));
        side(self.page.0) && side(self.page.1) && place(self.corner.0) && place(self.corner.1) && (1..=most).contains(&area)
    }
}

/// A PDF file that is open.
pub struct Paper(imp::Paper);

impl Paper {
    /// Opens a file. The bytes are copied.
    pub fn open(data: &[u8]) -> Result<Paper, Refused> {
        imp::Paper::open(data).map(Paper)
    }

    /// How many pages it says it has.
    pub fn count(&self) -> usize {
        self.0.count()
    }

    /// The size of a page as it is seen, in points, counted from 0. `None` if it is
    /// damaged.
    pub fn size(&self, page: usize) -> Option<(f32, f32)> {
        self.0.size(page)
    }

    /// Draws a part of a page on white: premultiplied RGBA in sRGB, row by row
    /// from the top, clear where there is no page.
    pub fn draw(&self, page: usize, cut: &Cut) -> Option<PageVec<u8>> {
        cut.is_sound(u64::MAX).then(|| self.0.draw(page, cut)).flatten()
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{Cut, Refused};

    pub struct Paper;

    impl Paper {
        pub fn open(_: &[u8]) -> Result<Paper, Refused> {
            Err(Refused::Damaged)
        }

        pub fn count(&self) -> usize {
            0
        }

        pub fn size(&self, _: usize) -> Option<(f32, f32)> {
            None
        }

        pub fn draw(&self, _: usize, _: &Cut) -> Option<crate::PageVec<u8>> {
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{Cut, Refused};
    use crate::PageVec;
    use std::ffi::c_void;
    use std::ptr::{null, NonNull};

    type Ref = *const c_void;

    /// A `CGRect`: the origin and the size.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    /// A `CGAffineTransform`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Transform {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        tx: f64,
        ty: f64,
    }

    /// `kCGPDFCropBox`: what is seen of a page.
    const CROP_BOX: i32 = 1;
    /// `kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big`: the bytes
    /// are red, green, blue, alpha.
    const RGBA: u32 = 1 | (4 << 12);
    /// Larger pages are not shown, in points. The standard ends at 14400 in units
    /// that a file may stretch.
    const MAX_SIDE: f64 = 200_000.0;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(object: Ref);
        fn CFDataCreate(allocator: Ref, bytes: *const u8, len: isize) -> Ref;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        static kCGColorSpaceSRGB: Ref;
        fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
        fn CGDataProviderCreateWithCFData(data: Ref) -> Ref;
        fn CGPDFDocumentCreateWithProvider(provider: Ref) -> Ref;
        fn CGPDFDocumentIsUnlocked(document: Ref) -> bool;
        fn CGPDFDocumentGetNumberOfPages(document: Ref) -> usize;
        fn CGPDFDocumentGetPage(document: Ref, number: usize) -> Ref;
        fn CGPDFPageGetBoxRect(page: Ref, which: i32) -> Rect;
        fn CGPDFPageGetRotationAngle(page: Ref) -> i32;
        fn CGBitmapContextCreate(
            data: *mut u8,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: Ref,
            info: u32,
        ) -> Ref;
        fn CGContextSetRGBFillColor(context: Ref, red: f64, green: f64, blue: f64, alpha: f64);
        fn CGContextFillRect(context: Ref, rect: Rect);
        fn CGContextClipToRect(context: Ref, rect: Rect);
        fn CGContextConcatCTM(context: Ref, transform: Transform);
        fn CGContextDrawPDFPage(context: Ref, page: Ref);
    }

    /// An object of which this program holds one reference.
    struct Owned(NonNull<c_void>);

    impl Owned {
        /// # Safety
        /// `object` is null or a reference that the caller has to release.
        unsafe fn new(object: Ref) -> Option<Self> {
            NonNull::new(object.cast_mut()).map(Self)
        }

        fn get(&self) -> Ref {
            self.0.as_ptr()
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: `new` got this reference, and it is given back once. All
            // objects here are ones that `CFRelease` takes.
            unsafe { CFRelease(self.get()) }
        }
    }

    /// Where a page is in its file.
    struct Place {
        /// Belongs to the document.
        page: Ref,
        seen: Rect,
        /// Quarter turns to the right.
        turns: i32,
    }

    pub struct Paper {
        document: Owned,
        count: usize,
    }

    impl Paper {
        pub fn open(data: &[u8]) -> Result<Paper, Refused> {
            objc2::rc::autoreleasepool(|_| {
                // SAFETY: `CFDataCreate` copies the bytes, so nothing that the
                // system keeps points into `data`. Each object is null or to be
                // released, and holds what it was made from.
                let document = unsafe {
                    let copy = Owned::new(CFDataCreate(null(), data.as_ptr(), data.len() as isize)).ok_or(Refused::Damaged)?;
                    let provider = Owned::new(CGDataProviderCreateWithCFData(copy.get())).ok_or(Refused::Damaged)?;
                    Owned::new(CGPDFDocumentCreateWithProvider(provider.get())).ok_or(Refused::Damaged)?
                };
                // SAFETY: `document` is alive. One that opens with an empty
                // password is unlocked from the start.
                let (open, count) = unsafe { (CGPDFDocumentIsUnlocked(document.get()), CGPDFDocumentGetNumberOfPages(document.get())) };
                match () {
                    _ if !open => Err(Refused::Locked),
                    _ if count == 0 => Err(Refused::Damaged),
                    _ => Ok(Paper { document, count }),
                }
            })
        }

        pub fn count(&self) -> usize {
            self.count
        }

        fn place(&self, page: usize) -> Option<Place> {
            if page >= self.count {
                return None;
            }
            // SAFETY: the document is alive, and its pages are counted from 1. The
            // page is null or lives as long as the document.
            let (page, seen, angle) = unsafe {
                let page = CGPDFDocumentGetPage(self.document.get(), page + 1);
                if page.is_null() {
                    return None;
                }
                (page, CGPDFPageGetBoxRect(page, CROP_BOX), CGPDFPageGetRotationAngle(page))
            };
            let side = |v: f64| v > 0.0 && v <= MAX_SIDE;
            let near = |v: f64| v.abs() <= 1e9;
            if !(side(seen.width) && side(seen.height) && near(seen.x) && near(seen.y)) {
                return None;
            }
            Some(Place { page, seen, turns: angle.rem_euclid(360) / 90 })
        }

        pub fn size(&self, page: usize) -> Option<(f32, f32)> {
            objc2::rc::autoreleasepool(|_| {
                let Place { seen, turns, .. } = self.place(page)?;
                let (w, h) = (seen.width as f32, seen.height as f32);
                Some(if turns % 2 == 0 { (w, h) } else { (h, w) })
            })
        }

        pub fn draw(&self, page: usize, cut: &Cut) -> Option<PageVec<u8>> {
            objc2::rc::autoreleasepool(|_| {
                let Place { page, seen, turns } = self.place(page)?;
                let (across, down) = (cut.size.0 as usize, cut.size.1 as usize);
                let row = across.checked_mul(4)?;
                let mut out = PageVec::<u8>::zeroed(row.checked_mul(down)?);
                // SAFETY: the objects are of the types the calls want and
                // alive, the page as long as `self`. The context writes into
                // `out`, which has `down` rows of `row` bytes and is neither
                // moved nor read until the context is gone at the end of this
                // block.
                unsafe {
                    let space = Owned::new(CGColorSpaceCreateWithName(kCGColorSpaceSRGB))?;
                    let context = Owned::new(CGBitmapContextCreate(out.as_mut_ptr(), across, down, 8, row, space.get(), RGBA))?;
                    CGContextConcatCTM(context.get(), onto(&seen, turns, cut));
                    CGContextClipToRect(context.get(), seen);
                    CGContextSetRGBFillColor(context.get(), 1.0, 1.0, 1.0, 1.0);
                    CGContextFillRect(context.get(), seen);
                    CGContextSetRGBFillColor(context.get(), 0.0, 0.0, 0.0, 1.0);
                    CGContextDrawPDFPage(context.get(), page);
                }
                Some(out)
            })
        }
    }

    /// From the space of a page to that of the picture. In both, up is up.
    fn onto(seen: &Rect, turns: i32, cut: &Cut) -> Transform {
        let Rect { x, y, width: w, height: h } = *seen;
        // First onto a square with sides of 1.
        let t = match turns {
            1 => Transform { a: 0.0, b: -1.0 / w, c: 1.0 / h, d: 0.0, tx: -y / h, ty: 1.0 + x / w },
            2 => Transform { a: -1.0 / w, b: 0.0, c: 0.0, d: -1.0 / h, tx: 1.0 + x / w, ty: 1.0 + y / h },
            3 => Transform { a: 0.0, b: 1.0 / w, c: -1.0 / h, d: 0.0, tx: 1.0 + y / h, ty: -x / w },
            _ => Transform { a: 1.0 / w, b: 0.0, c: 0.0, d: 1.0 / h, tx: -x / w, ty: -y / h },
        };
        let (across, down) = (f64::from(cut.page.0), f64::from(cut.page.1));
        let left = f64::from(cut.corner.0);
        let bottom = f64::from(cut.size.1) - f64::from(cut.corner.1) - down;
        Transform {
            a: t.a * across,
            b: t.b * down,
            c: t.c * across,
            d: t.d * down,
            tx: t.tx * across + left,
            ty: t.ty * down + bottom,
        }
    }
}
