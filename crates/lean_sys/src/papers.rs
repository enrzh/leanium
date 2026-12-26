//! PDF files, read and drawn by Core Graphics. The system parses the file in
//! this process, so only `leanium-decode` calls this, behind its fence. The
//! browser goes through `lean_decode`.
//!
//! Core Graphics draws what is on the pages. It runs no script of the file and
//! follows no link. Of the annotations only the fields of forms are drawn, by PDFKit, which runs
//! none of their actions.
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
    /// To an address with `http` or `https`, or for another program, as the file has it.
    Web(String),
    /// To a page of this file, counted from 0, and to a place on it if the file says one:
    /// how far down that is, between 0 and 1.
    Page(usize, Option<f32>),
}

/// A text for a field, see [`Paper::faces`].
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    /// The page, counted from 0.
    pub page: usize,
    /// The `Rect` of the field in the file.
    pub rect: [f64; 4],
    /// What it is to show.
    pub text: String,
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

    /// Whether it says that it has a form with fields. Then they are drawn with their pages.
    pub fn has_form(&self) -> bool {
        self.0.has_form()
    }

    /// Whether it is encrypted. One that is open wants no password for reading.
    pub fn is_encrypted(&self) -> bool {
        self.0.is_encrypted()
    }

    /// Where a rectangle of a page is seen on it, like the places of [`Words`].
    pub fn seen(&self, page: usize, rect: [f64; 4]) -> Option<[f32; 4]> {
        self.0.seen(page, rect)
    }

    /// What fields look like with other texts: a new PDF file that has a page for each of
    /// them, as large as the field and at its place, with all fonts it needs. `None` if there
    /// is no such field.
    pub fn faces(&self, all: &[Face]) -> Option<Vec<u8>> {
        self.0.faces(all)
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

        pub fn has_form(&self) -> bool {
            false
        }

        pub fn is_encrypted(&self) -> bool {
            false
        }

        pub fn seen(&self, _: usize, _: [f64; 4]) -> Option<[f32; 4]> {
            None
        }

        pub fn faces(&self, _: &[super::Face]) -> Option<Vec<u8>> {
            None
        }

        pub fn words(&self, _: usize) -> Option<super::Words> {
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{Cut, Face, Goal, Refused, Words, MAX_ADDRESS, MAX_LINKS, MAX_UNITS};
    use crate::PageVec;
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject};
    use std::cell::OnceCell;
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::{null, NonNull};

    type Ref = *const c_void;

    /// A `CGContextRef`.
    #[repr(transparent)]
    #[derive(Clone, Copy)]
    struct Context(*mut c_void);

    // SAFETY: it is a pointer to a `struct CGContext`, of which nobody says what is in it.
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
    /// `kPDFDisplayBoxCropBox`, the same for PDFKit.
    const DISPLAY_CROP_BOX: isize = 1;
    /// So many annotations of a page are looked at for fields.
    const MAX_ANNOTATIONS: usize = 4096;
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
        fn CFDataCreateMutable(allocator: Ref, capacity: isize) -> Ref;
        fn CFDataGetBytePtr(data: Ref) -> *const u8;
        fn CFDataGetLength(data: Ref) -> isize;
        fn CFStringCreateWithBytes(allocator: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        static kCGColorSpaceSRGB: Ref;
        fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
        fn CGDataProviderCreateWithCFData(data: Ref) -> Ref;
        fn CGPDFDocumentCreateWithProvider(provider: Ref) -> Ref;
        fn CGPDFDocumentGetCatalog(document: Ref) -> Ref;
        fn CGPDFDocumentIsEncrypted(document: Ref) -> bool;
        fn CGPDFDictionaryGetDictionary(dictionary: Ref, key: *const c_char, value: *mut Ref) -> bool;
        fn CGPDFDictionaryGetArray(dictionary: Ref, key: *const c_char, value: *mut Ref) -> bool;
        fn CGPDFArrayGetCount(array: Ref) -> usize;
        fn CGDataConsumerCreateWithCFData(data: Ref) -> Ref;
        fn CGPDFContextCreate(consumer: Ref, media_box: *const Rect, info: Ref) -> Ref;
        fn CGPDFContextClose(context: Ref);
        fn CGContextBeginPage(context: Ref, media_box: *const Rect);
        fn CGContextEndPage(context: Ref);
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

    impl Owned {
        /// An `NSString`.
        fn text(text: &str) -> Option<Self> {
            const UTF_8: u32 = 0x0800_0100;
            // SAFETY: the bytes are copied, and the string is null or ours.
            unsafe { Self::new(CFStringCreateWithBytes(null(), text.as_ptr(), text.len() as isize, UTF_8, 0)) }
        }

        fn object(&self) -> *const AnyObject {
            self.get().cast()
        }
    }

    /// Where a page is in its file.
    #[derive(Clone, Copy)]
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

        pub fn has_form(&self) -> bool {
            // SAFETY: the document is alive. What comes back is null or belongs to it, and
            // only counts if the call says that there is such an entry.
            unsafe {
                let catalog = CGPDFDocumentGetCatalog(self.document.get());
                let (mut form, mut fields) = (null(), null());
                !catalog.is_null()
                    && CGPDFDictionaryGetDictionary(catalog, c"AcroForm".as_ptr(), &mut form)
                    && CGPDFDictionaryGetArray(form, c"Fields".as_ptr(), &mut fields)
                    && CGPDFArrayGetCount(fields) > 0
            }
        }

        pub fn is_encrypted(&self) -> bool {
            // SAFETY: the document is alive.
            unsafe { CGPDFDocumentIsEncrypted(self.document.get()) }
        }

        pub fn seen(&self, page: usize, [x, y, right, top]: [f64; 4]) -> Option<[f32; 4]> {
            let Place { seen, turns, .. } = self.place(page)?;
            let whole = Cut { page: (1.0, 1.0), corner: (0.0, 0.0), size: (1, 1) };
            part_of(&Rect { x, y, width: right - x, height: top - y }, &onto(&seen, turns, &whole))
        }

        /// Draws the fields of a page into a context that has the space of the page.
        fn draw_fields(&self, index: usize, place: &Place, context: Ref) -> Option<()> {
            let sheet = sheet_of(self.reader()?, index)?;
            let flags = Owned::text("/F")?;
            let number = AnyClass::get(c"NSNumber")?;
            // SAFETY: `context` is alive during all of this, and what is drawn is drawn before
            // the calls return. The methods are those of a `PDFAnnotation` and an `NSNumber`,
            // with the types that their headers say.
            unsafe {
                CGContextConcatCTM(context, unturned(place)?);
                for one in widgets(&sheet) {
                    let value: Option<Retained<AnyObject>> = msg_send![&*one, valueForAnnotationKey: flags.object()];
                    let value = value.filter(|v| msg_send![&**v, isKindOfClass: number]);
                    let bits: isize = value.map_or(0, |v| msg_send![&*v, integerValue]);
                    // Hidden, or not for the screen. PDFKit would draw it all the same.
                    if bits & (2 | 32) == 0 {
                        let () = msg_send![&*one, drawWithBox: DISPLAY_CROP_BOX, inContext: Context(context.cast_mut())];
                    }
                }
            }
            Some(())
        }

        pub fn faces(&self, all: &[Face]) -> Option<Vec<u8>> {
            objc2::rc::autoreleasepool(|_| {
                // One of its own: pages are still drawn with what the file says.
                let reader = open_reader(&self.data)?;
                // SAFETY: each object is null or to be released, and holds what it was made
                // from. The context writes into `out`, which is only read when it is closed.
                // PDFKit draws into it before the call returns, and the methods are those of a
                // `PDFAnnotation` with the types that its header says.
                unsafe {
                    let out = Owned::new(CFDataCreateMutable(null(), 0))?;
                    let consumer = Owned::new(CGDataConsumerCreateWithCFData(out.get()))?;
                    let context = Owned::new(CGPDFContextCreate(consumer.get(), null(), null()))?;
                    for face in all {
                        let place = self.place(face.page)?;
                        let sheet = sheet_of(&reader, face.page)?;
                        let [x, y, right, top] = face.rect;
                        let rect = Rect { x: x.min(right), y: y.min(top), width: (right - x).abs(), height: (top - y).abs() };
                        let one = widgets(&sheet).find(|one| {
                            let b: Rect = msg_send![&**one, bounds];
                            let near = |a: f64, b: f64| (a - b).abs() < 0.01;
                            let kind = short(msg_send![&**one, widgetFieldType], 8);
                            near(b.x, rect.x) && near(b.y, rect.y) && near(b.width, rect.width) && near(b.height, rect.height)
                                && matches!(kind.as_deref(), Some("/Tx" | "/Ch"))
                        })?;
                        let text = Owned::text(&face.text)?;
                        let () = msg_send![&*one, setWidgetStringValue: text.object()];
                        CGContextBeginPage(context.get(), &rect);
                        if let Some(back) = unturned(&place) {
                            CGContextConcatCTM(context.get(), back);
                            let () = msg_send![&*one, drawWithBox: DISPLAY_CROP_BOX, inContext: Context(context.get().cast_mut())];
                        }
                        CGContextEndPage(context.get());
                    }
                    CGPDFContextClose(context.get());
                    let (bytes, length) = (CFDataGetBytePtr(out.get()), usize::try_from(CFDataGetLength(out.get())).ok()?);
                    if bytes.is_null() || length == 0 {
                        return None;
                    }
                    Some(std::slice::from_raw_parts(bytes, length).to_vec())
                }
            })
        }

        pub fn draw(&self, index: usize, cut: &Cut) -> Option<PageVec<u8>> {
            objc2::rc::autoreleasepool(|_| {
                let place = self.place(index)?;
                let Place { page, seen, turns } = place;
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
                    if self.has_form() {
                        self.draw_fields(index, &place, context.get());
                    }
                }
                Some(out)
            })
        }

        fn reader(&self) -> Option<&AnyObject> {
            self.reader.get_or_init(|| open_reader(&self.data)).as_deref()
        }

        pub fn words(&self, page: usize) -> Option<Words> {
            objc2::rc::autoreleasepool(|_| {
                let Place { seen, turns, .. } = self.place(page)?;
                let reader = self.reader()?;
                // To a square with sides of 1.
                let whole = Cut { page: (1.0, 1.0), corner: (0.0, 0.0), size: (1, 1) };
                let to = onto(&seen, turns, &whole);
                let sheet = sheet_of(reader, page)?;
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

    /// A `PDFDocument` of these bytes.
    fn open_reader(data: &Owned) -> Option<Retained<AnyObject>> {
        const PATH: &CStr = c"/System/Library/Frameworks/PDFKit.framework/PDFKit";
        // SAFETY: the path is a C string; the framework is one of the system and is
        // never closed, so its classes stay.
        if unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) }.is_null() {
            return None;
        }
        let class = AnyClass::get(c"PDFDocument")?;
        // SAFETY: a new object, made as every other is. A `CFData` is an `NSData`,
        // and this one is alive; the new object is null or keeps it.
        unsafe {
            let new: Allocated<AnyObject> = msg_send![class, alloc];
            msg_send![new, initWithData: data.object()]
        }
    }

    /// A page of a `PDFDocument`.
    fn sheet_of(reader: &AnyObject, page: usize) -> Option<Retained<AnyObject>> {
        // SAFETY: the methods take and return what their headers say; a page is only asked
        // for by a number that there is.
        unsafe {
            let count: usize = msg_send![reader, pageCount];
            if page >= count {
                return None;
            }
            msg_send![reader, pageAtIndex: page]
        }
    }

    /// The fields on a `PDFPage`, each a `PDFAnnotation`.
    fn widgets(sheet: &AnyObject) -> impl Iterator<Item = Retained<AnyObject>> {
        // SAFETY: methods of a `PDFPage` and of the `NSArray` that it returns. The iterator
        // holds the array, and asks for no element that it does not have.
        let all: Option<Retained<AnyObject>> = unsafe { msg_send![sheet, annotations] };
        let count: usize = all.as_ref().map_or(0, |all| unsafe { msg_send![&**all, count] });
        (0..count.min(MAX_ANNOTATIONS)).filter_map(move |i| {
            // SAFETY: as above; `type` returns an `NSString` or nothing.
            let (one, kind) = unsafe {
                let one: Retained<AnyObject> = msg_send![&**all.as_ref()?, objectAtIndex: i];
                let kind: Option<Retained<AnyObject>> = msg_send![&*one, type];
                (one, kind)
            };
            (short(kind, 8).as_deref() == Some("Widget")).then_some(one)
        })
    }

    /// Takes back what PDFKit does to the space of a page before it draws an annotation: it
    /// moves the corner of what is seen to 0 and turns it.
    fn unturned(place: &Place) -> Option<Transform> {
        let Place { seen, turns, .. } = place;
        let (w, h) = if turns % 2 == 0 { (seen.width, seen.height) } else { (seen.height, seen.width) };
        let t = onto(seen, *turns, &Cut { page: (1.0, 1.0), corner: (0.0, 0.0), size: (1, 1) });
        let t = Transform { a: t.a * w, b: t.b * h, c: t.c * w, d: t.d * h, tx: t.tx * w, ty: t.ty * h };
        let det = t.a * t.d - t.b * t.c;
        let back = Transform {
            a: t.d / det,
            b: -t.b / det,
            c: -t.c / det,
            d: t.a / det,
            tx: (t.c * t.ty - t.d * t.tx) / det,
            ty: (t.b * t.tx - t.a * t.ty) / det,
        };
        [back.a, back.b, back.c, back.d, back.tx, back.ty].iter().all(|v| v.is_finite()).then_some(back)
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
                    let is_web = ["http://", "https://"].iter().any(|s| address.get(..s.len()).is_some_and(|a| a.eq_ignore_ascii_case(s)))
                        || crate::outside_scheme(&address).is_some();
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
