//! PDF files, read and drawn by Core Graphics. The system parses the file in
//! this process, so only `leanium-decode` calls this, behind its fence. The
//! browser goes through `lean_decode`.
//!
//! Core Graphics draws what is on the pages. It runs no script of the file and
//! follows no link. What is in annotations and forms is not drawn.
//!
//! The text of a page, where its characters are and where its links lead comes from
//! PDFKit, which is loaded at the first question for that. It needs nothing more of
//! the fence (tried on macOS 27.2, arm64, with the profile of
//! [`Decodes::Papers`](crate::Decodes::Papers)).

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

/// Most characters of a page that are read, in units of UTF-16.
pub const MAX_UNITS: usize = 1 << 16;
/// Most links of a page that are looked at, and the longest address.
pub const MAX_LINKS: usize = 500;
/// See [`MAX_LINKS`].
pub const MAX_ADDRESS: usize = 2048;

/// What can be read on a page. Places are left, top, right and bottom, each from 0 to
/// 1 in the page as it is seen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Words {
    /// Its characters, with a line break where a line ends and no other control
    /// characters.
    pub text: String,
    /// Where each of them is. A line break has no width.
    pub boxes: Vec<[f32; 4]>,
    /// Its links, and where they lead.
    pub links: Vec<([f32; 4], Goal)>,
}

/// Where a link leads. All other actions are left out.
#[derive(Clone, Debug, PartialEq)]
pub enum Goal {
    /// To an address with `http`, `https` or `mailto`, as the file has it.
    Web(String),
    /// To a page of this file, counted from 0, and to a place on it if the file says one:
    /// how far down that is, between 0 and 1.
    Page(usize, Option<f32>),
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

    /// Converts a widget rectangle to the same coordinates as the links.
    pub fn widget(&self, page: usize, bounds: [f64; 4]) -> Option<[u16; 4]> {
        self.0.widget(page, bounds)
    }

    /// Draws the normal appearances of widgets on top of the page.
    pub fn annotated(&self, page: usize, cut: &Cut, widgets: &[[u16; 4]]) -> Option<PageVec<u8>> {
        if !cut.is_sound(u64::MAX) {
            return None;
        }
        self.0.annotated(page, cut, widgets)
    }

    /// The text of a page and its links. `None` if it is damaged.
    pub fn words(&self, page: usize) -> Option<Words> {
        self.0.words(page)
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

        pub fn widget(&self, _: usize, _: [f64; 4]) -> Option<[u16; 4]> {
            None
        }

        pub fn annotated(&self, _: usize, _: &super::Cut, _: &[[u16; 4]]) -> Option<crate::PageVec<u8>> {
            None
        }

        pub fn words(&self, _: usize) -> Option<super::Words> {
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{Cut, Goal, Refused, Words, MAX_ADDRESS, MAX_LINKS, MAX_UNITS};
    use crate::PageVec;
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject};
    use std::cell::OnceCell;
    use std::ffi::{c_void, CStr};
    use std::ptr::{null, NonNull};

    type Ref = *const c_void;

    // SAFETY: this opaque pointer is a CGContextRef, with the encoding
    // of the pointer expected by PDFAnnotation.
    #[repr(transparent)]
    #[derive(Clone, Copy)]
    struct Context(*mut c_void);

    unsafe impl Encode for Context {
        const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("CGContext", &[]));
    }

    /// A `CGRect`: the origin and the size.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    // SAFETY: a `CGRect` has a point and a size of two `CGFloat` each, which lie in
    // memory as the four do here.
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct(
            "CGRect",
            &[Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]), Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING])],
        );
    }

    /// A `CGPoint`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }

    // SAFETY: a `CGPoint` is two `CGFloat`.
    unsafe impl Encode for Point {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }

    /// An `NSRange`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Range {
        at: usize,
        length: usize,
    }

    // SAFETY: that is what an `NSRange` is.
    unsafe impl Encode for Range {
        const ENCODING: Encoding = Encoding::Struct("_NSRange", &[usize::ENCODING, usize::ENCODING]);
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
        /// The bytes, which `document` has too.
        data: Owned,
        /// The `PDFDocument` that reads the text.
        reader: OnceCell<Option<Retained<AnyObject>>>,
    }

    impl Paper {
        pub fn open(data: &[u8]) -> Result<Paper, Refused> {
            objc2::rc::autoreleasepool(|_| {
                // SAFETY: `CFDataCreate` copies the bytes, so nothing that the
                // system keeps points into `data`. Each object is null or to be
                // released, and holds what it was made from.
                let (data, document) = unsafe {
                    let copy = Owned::new(CFDataCreate(null(), data.as_ptr(), data.len() as isize)).ok_or(Refused::Damaged)?;
                    let provider = Owned::new(CGDataProviderCreateWithCFData(copy.get())).ok_or(Refused::Damaged)?;
                    let document = Owned::new(CGPDFDocumentCreateWithProvider(provider.get())).ok_or(Refused::Damaged)?;
                    (copy, document)
                };
                // SAFETY: `document` is alive. One that opens with an empty
                // password is unlocked from the start.
                let (open, count) = unsafe { (CGPDFDocumentIsUnlocked(document.get()), CGPDFDocumentGetNumberOfPages(document.get())) };
                match () {
                    _ if !open => Err(Refused::Locked),
                    _ if count == 0 => Err(Refused::Damaged),
                    _ => Ok(Paper { document, count, data, reader: OnceCell::new() }),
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
            self.annotated(page, cut, &[])
        }

        pub fn widget(&self, page: usize, [x, y, right, top]: [f64; 4]) -> Option<[u16; 4]> {
            let Place { seen, turns, .. } = self.place(page)?;
            let whole = Cut { page: (1.0, 1.0), corner: (0.0, 0.0), size: (1, 1) };
            let rect = Rect { x, y, width: right - x, height: top - y };
            Some(part_of(&rect, &onto(&seen, turns, &whole))?.map(|v| (v * 65535.0).round() as u16))
        }

        fn appearances(&self, index: usize, context: Ref, widgets: &[[u16; 4]]) -> Option<()> {
            let reader = self.reader()?;
            // SAFETY: PDFDocument, PDFPage and NSArray are retained throughout.
            // PDFAnnotation draws synchronously into our live bitmap context.
            unsafe {
                let pages: usize = msg_send![reader, pageCount];
                if index >= pages {
                    return None;
                }
                let sheet: Option<Retained<AnyObject>> = msg_send![reader, pageAtIndex: index];
                let sheet = sheet?;
                let all: Option<Retained<AnyObject>> = msg_send![&*sheet, annotations];
                let all = all?;
                let count: usize = msg_send![&*all, count];
                for i in 0..count.min(1024) {
                    let one: Retained<AnyObject> = msg_send![&*all, objectAtIndex: i];
                    if short(msg_send![&*one, type], 8).as_deref() != Some("Widget") {
                        continue;
                    }
                    let b: Rect = msg_send![&*one, bounds];
                    let rect = self.widget(index, [b.x, b.y, b.x + b.width, b.y + b.height]);
                    if rect.is_some_and(|r| widgets.contains(&r)) {
                        let _: () = msg_send![&*one, drawWithBox: 1_isize, inContext: Context(context.cast_mut())];
                    }
                }
            }
            Some(())
        }

        pub fn annotated(&self, index: usize, cut: &Cut, widgets: &[[u16; 4]]) -> Option<PageVec<u8>> {
            let page = index;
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
                    if !widgets.is_empty() {
                        self.appearances(index, context.get(), widgets);
                    }
                }
                Some(out)
            })
        }

        fn reader(&self) -> Option<&AnyObject> {
            const PATH: &CStr = c"/System/Library/Frameworks/PDFKit.framework/PDFKit";
            let open = || {
                // SAFETY: the path is a C string; the framework is one of the system and is
                // never closed, so its classes stay.
                if unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) }.is_null() {
                    return None;
                }
                let class = AnyClass::get(c"PDFDocument")?;
                let data: *const AnyObject = self.data.get().cast();
                // SAFETY: a new object, made as every other is. A `CFData` is an `NSData`,
                // and this one is alive; the new object is null or keeps it.
                unsafe {
                    let new: Allocated<AnyObject> = msg_send![class, alloc];
                    msg_send![new, initWithData: data]
                }
            };
            self.reader.get_or_init(open).as_deref()
        }

        pub fn words(&self, page: usize) -> Option<Words> {
            objc2::rc::autoreleasepool(|_| {
                let Place { seen, turns, .. } = self.place(page)?;
                let reader = self.reader()?;
                // To a square with sides of 1.
                let whole = Cut { page: (1.0, 1.0), corner: (0.0, 0.0), size: (1, 1) };
                let to = onto(&seen, turns, &whole);
                // SAFETY: `reader` is a `PDFDocument`. The methods take and return what their
                // headers say; a page is only asked for by a number that there is.
                let sheet: Retained<AnyObject> = unsafe {
                    let count: usize = msg_send![reader, pageCount];
                    if page >= count {
                        return None;
                    }
                    let sheet: Option<Retained<AnyObject>> = msg_send![reader, pageAtIndex: page];
                    sheet?
                };
                let mut out = Words::default();
                read(&sheet, &to, &mut out);
                out.links = links(reader, &sheet, &to, |page, at| {
                    let Place { seen, turns, .. } = self.place(page)?;
                    down(at, &seen, &onto(&seen, turns, &whole))
                });
                Some(out)
            })
        }
    }

    /// The characters of a page, a `PDFPage`.
    fn read(sheet: &AnyObject, to: &Transform, out: &mut Words) {
        // SAFETY: a method without arguments that returns an `NSString` or nothing.
        let text: Option<Retained<AnyObject>> = unsafe { msg_send![sheet, string] };
        let units = text.map(|t| units(&t, MAX_UNITS)).unwrap_or_default();
        let mut at = 0;
        let mut last: Option<[f32; 4]> = None;
        for c in char::decode_utf16(units.iter().copied()) {
            let c = c.unwrap_or('\0');
            let range = Range { at, length: c.len_utf16() };
            at += range.length;
            if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                if let Some([_, top, right, bottom]) = last.filter(|_| !out.text.ends_with('\n')) {
                    out.text.push('\n');
                    out.boxes.push([right, top, right, bottom]);
                }
                continue;
            }
            if c.is_control() {
                continue;
            }
            // SAFETY: the range lies within the string of the page, and what comes back is a
            // `PDFSelection` or nothing. Its method takes the page and returns a `CGRect`.
            let bounds: Option<Rect> = unsafe {
                let part: Option<Retained<AnyObject>> = msg_send![sheet, selectionForRange: range];
                part.map(|part| msg_send![&*part, boundsForPage: sheet])
            };
            // What is outside of the page is not seen.
            let Some(place) = bounds.and_then(|b| part_of(&b, to)) else { continue };
            out.text.push(c);
            out.boxes.push(place);
            last = Some(place);
        }
    }

    /// The first units of an `NSString`.
    fn units(text: &AnyObject, most: usize) -> Vec<u16> {
        // SAFETY: the methods of an `NSString`. The range lies within it, and `out` has
        // room for that many units.
        unsafe {
            let length: usize = msg_send![text, length];
            let mut out = vec![0u16; length.min(most)];
            let () = msg_send![text, getCharacters: out.as_mut_ptr(), range: Range { at: 0, length: out.len() }];
            out
        }
    }

    /// A text of the system, if it is no longer than that.
    fn short(text: Option<Retained<AnyObject>>, most: usize) -> Option<String> {
        let units = units(&*text?, most + 1);
        (units.len() <= most).then(|| String::from_utf16(&units).ok()).flatten()
    }

    /// The links of a page. `down` says how far down a point of a page is.
    fn links(reader: &AnyObject, sheet: &AnyObject, to: &Transform, down: impl Fn(usize, Point) -> Option<f32>) -> Vec<([f32; 4], Goal)> {
        let mut out = Vec::new();
        // SAFETY: the methods of a `PDFPage`, an `NSArray`, a `PDFAnnotation`, an `NSURL`, a
        // `PDFDestination` and a `PDFDocument`, with the types that their headers say. No
        // element is asked for that there is not.
        unsafe {
            let all: Option<Retained<AnyObject>> = msg_send![sheet, annotations];
            let Some(all) = all else { return out };
            let count: usize = msg_send![&*all, count];
            for i in 0..count.min(MAX_LINKS) {
                let one: Retained<AnyObject> = msg_send![&*all, objectAtIndex: i];
                if short(msg_send![&*one, type], 8).as_deref() != Some("Link") {
                    continue;
                }
                let bounds: Rect = msg_send![&*one, bounds];
                let Some(place) = part_of(&bounds, to) else { continue };
                let url: Option<Retained<AnyObject>> = msg_send![&*one, URL];
                let address = url.and_then(|url| short(msg_send![&*url, absoluteString], MAX_ADDRESS));
                if let Some(address) = address {
                    let is_web = ["http://", "https://", "mailto:"].iter().any(|s| address.get(..s.len()).is_some_and(|a| a.eq_ignore_ascii_case(s)));
                    if is_web && address.bytes().all(|b| b.is_ascii_graphic()) {
                        out.push((place, Goal::Web(address)));
                    }
                    continue;
                }
                let goal: Option<Retained<AnyObject>> = msg_send![&*one, destination];
                let Some(goal) = goal else { continue };
                let page: Option<Retained<AnyObject>> = msg_send![&*goal, page];
                let Some(page) = page else { continue };
                let number: usize = msg_send![reader, indexForPage: &*page];
                let count: usize = msg_send![reader, pageCount];
                if number < count {
                    let at: Point = msg_send![&*goal, point];
                    out.push((place, Goal::Page(number, down(number, at))));
                }
            }
        }
        out
    }

    /// How far down a page a point is that a link names. `None` if it names none, and at the
    /// ends of the page: a link to all of it names a corner.
    fn down(at: Point, seen: &Rect, t: &Transform) -> Option<f32> {
        // What is not said is a very large number.
        let known = |v: f64| Some(v).filter(|v| v.is_finite() && v.abs() < 1e7);
        let (x, y) = (known(at.x), known(at.y));
        if x.is_none() && y.is_none() {
            return None;
        }
        let (x, y) = (x.unwrap_or(seen.x), y.unwrap_or(seen.y + seen.height));
        let down = 1.0 - (t.b * x + t.d * y + t.ty);
        (down > 0.0 && down < 1.0).then_some(down as f32)
    }

    /// Where something of a page is seen: left, top, right, bottom. `None` if it is
    /// nowhere on it.
    fn part_of(r: &Rect, t: &Transform) -> Option<[f32; 4]> {
        let put = |x: f64, y: f64| (t.a * x + t.c * y + t.tx, 1.0 - (t.b * x + t.d * y + t.ty));
        let (a, b) = (put(r.x, r.y), put(r.x + r.width, r.y + r.height));
        if ![a.0, a.1, b.0, b.1].iter().all(|v| v.is_finite()) {
            return None;
        }
        let (left, right, top, bottom) = (a.0.min(b.0), a.0.max(b.0), a.1.min(b.1), a.1.max(b.1));
        let on = right > 0.0 && left < 1.0 && bottom > 0.0 && top < 1.0;
        on.then(|| [left, top, right, bottom].map(|v| v.clamp(0.0, 1.0) as f32))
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
