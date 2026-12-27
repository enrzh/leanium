//! The picture of a window in memory that the system shows as it is.
//!
//! Handing an image to a layer makes the window server copy all of it. An
//! `IOSurface` is shared instead: it stays, so a frame need only draw what is
//! different from the one that the surface still shows. As the window server
//! may read a surface until another one is shown, there are two or three of
//! them, and one that is read is never written.

use std::ptr;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject};
use objc2::{msg_send, MainThreadMarker};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint};
use objc2_io_surface::{
    kIOSurfaceBytesPerElement, kIOSurfaceBytesPerRow, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth, IOSurfaceLockOptions, IOSurfaceRef,
};
use objc2_quartz_core::{kCAGravityTopLeft, CAAutoresizingMask, CALayer, CATransaction};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Frames after which a surface that was not needed is given back.
const UNUSED: u64 = 30;

/// A surface and the last frame that was drawn on it.
struct Held {
    surface: CFRetained<IOSurfaceRef>,
    frame: u64,
}

/// The surfaces of a window.
#[derive(Default)]
struct Ring {
    size: (u32, u32),
    held: Vec<Held>,
    /// How many frames were begun.
    frames: u64,
    /// The one that is drawn on. It is locked.
    open: Option<Held>,
    /// The frame that is on screen.
    shown: u64,
}

/// What a window shows. It lives on the main thread, as its layers do.
pub struct WindowSurface {
    /// The layer of the view, and ours in it.
    root: Retained<CALayer>,
    layer: Retained<CALayer>,
    /// So many points it is below its place.
    down: f64,
    ring: Ring,
}

fn make(w: u32, h: u32) -> Option<CFRetained<IOSurfaceRef>> {
    let number = |v: u32| i32::try_from(v).ok().map(CFNumber::new_i32);
    // Rows begin where the graphics processor wants them.
    let row = w.checked_mul(4)?.checked_next_multiple_of(64)?;
    let (width, height, row, four, format) = (number(w)?, number(h)?, number(row)?, number(4)?, number(u32::from_be_bytes(*b"BGRA"))?);
    // SAFETY: the names are constants of the system, and the values are
    // numbers, as it wants for each of them.
    unsafe {
        let keys: [&CFString; 5] = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerRow, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat];
        let values: [&CFType; 5] = [&width, &height, &row, &four, &format];
        IOSurfaceRef::new(CFDictionary::<CFString, CFType>::from_slices(&keys, &values).as_opaque())
    }
}

impl Ring {
    fn resize(&mut self, width: u32, height: u32) {
        if self.size != (width, height) {
            self.close();
            self.held.clear();
            self.size = (width, height);
        }
    }

    fn frame(&mut self) -> Result<(&mut [u32], usize, usize), String> {
        self.close();
        let (w, h) = self.size;
        // The newest one has the least to draw.
        let free = self.held.iter().enumerate().filter(|(_, s)| !s.surface.is_in_use());
        let newest = free.max_by_key(|(_, s)| s.frame).map(|(i, _)| i);
        let next = match newest {
            Some(i) => self.held.swap_remove(i),
            None => Held { surface: make(w, h).ok_or("no memory for the window")?, frame: 0 },
        };
        self.frames += 1;
        let age = if next.frame == 0 { 0 } else { usize::try_from(self.frames - next.frame).unwrap_or(0) };
        // SAFETY: nobody looks at the seed, which may be null.
        if unsafe { next.surface.lock(IOSurfaceLockOptions(0), ptr::null_mut()) } != 0 {
            return Err("the surface cannot be written".into());
        }
        let surface = &self.open.insert(next).surface;
        let stride = surface.bytes_per_row() / 4;
        if stride < w as usize || surface.height() < h as usize {
            self.close();
            return Err("the surface is too small".into());
        }
        // SAFETY: while it is locked, this is the memory of the surface, with
        // `height` rows, and aligned to a page. Any bytes are pixels. The window
        // server does not use it, and nobody here has another way to it, as it
        // is borrowed from `self`, which unlocks it in `close` only.
        let pixels = unsafe { std::slice::from_raw_parts_mut(surface.base_address().as_ptr().cast::<u32>(), stride * h as usize) };
        Ok((pixels, stride, age))
    }

    /// Ends drawing.
    fn close(&mut self) {
        let Some(mut held) = self.open.take() else { return };
        // SAFETY: as with `lock`.
        let ok = unsafe { held.surface.unlock(IOSurfaceLockOptions(0), ptr::null_mut()) } == 0;
        held.frame = if ok { self.frames } else { 0 };
        self.held.push(held);
    }

    /// The one with the last frame, which is on screen from now on.
    fn show(&mut self) -> Option<CFRetained<IOSurfaceRef>> {
        self.close();
        let now = self.frames;
        let new = self.held.iter().position(|s| s.frame == now)?;
        self.shown = now;
        self.held.swap(0, new);
        self.held.retain(|s| s.frame + UNUSED > now);
        self.held.first().map(|s| s.surface.clone())
    }

    /// Gives back all that is not on screen.
    fn rest(&mut self) {
        self.close();
        let shown = self.shown;
        self.held.retain(|s| s.frame == shown || s.surface.is_in_use());
    }
}

impl WindowSurface {
    /// Puts a layer into a window. Only on the main thread.
    pub fn new(window: &impl HasWindowHandle) -> Result<WindowSurface, String> {
        MainThreadMarker::new().ok_or("not on the main thread")?;
        let handle = window.window_handle().map_err(|e| e.to_string())?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return Err("not a window of AppKit".into()) };
        // SAFETY: the handle is one of a window that lives, so this is its
        // `NSView`, and this is the main thread.
        let root: Option<Retained<CALayer>> = unsafe {
            let view: &NSObject = handle.ns_view.cast().as_ref();
            let _: () = msg_send![view, setWantsLayer: Bool::YES];
            msg_send![view, layer]
        };
        let root = root.ok_or("the view has no layer")?;
        let layer = CALayer::new();
        layer.setAnchorPoint(CGPoint::new(0.0, 0.0));
        // Until there is a frame for a new size, the old one stays at the top.
        layer.setGeometryFlipped(true);
        // SAFETY: a constant of the system.
        layer.setContentsGravity(unsafe { kCAGravityTopLeft });
        layer.setAutoresizingMask(CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable);
        layer.setFrame(root.bounds());
        // Whatever stands where the alpha would be is not looked at.
        layer.setOpaque(true);
        root.addSublayer(&layer);
        Ok(WindowSurface { root, layer, down: 0.0, ring: Ring::default() })
    }

    /// The window has this many pixels from the next frame on.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.ring.resize(width, height);
    }

    /// Begins a frame: pixels as `0x??RRGGBB`, how many there are from one row
    /// to the next, and how many frames ago what they show was drawn. That is 1
    /// for the frame before this one, and 0 if they show nothing of use.
    pub fn frame(&mut self) -> Result<(&mut [u32], usize, usize), String> {
        self.ring.frame()
    }

    /// Shows the frame that was drawn. One that looks like the last need not
    /// be shown.
    pub fn present(&mut self) {
        let Some(surface) = self.ring.show() else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let scale = self.root.contentsScale();
        self.place();
        if self.layer.contentsScale() != scale {
            self.layer.setContentsScale(scale);
        }
        // SAFETY: an `IOSurfaceRef` is an object like any other, and one of
        // those that a layer takes as its contents.
        unsafe {
            let object: *const IOSurfaceRef = &*surface;
            self.layer.setContents(Some(&*object.cast::<AnyObject>()));
        }
        CATransaction::commit();
    }

    /// Puts the layer where it belongs.
    fn place(&self) {
        let mut area = self.root.bounds();
        area.origin.y += if self.root.contentsAreFlipped() { self.down } else { -self.down };
        if self.layer.frame() != area {
            self.layer.setFrame(area);
        }
    }

    /// Shows all of it so many points further down, at once and without a new frame. What is
    /// then below the window cannot be seen.
    pub fn move_down(&mut self, points: f64) {
        if self.down != points {
            self.down = points;
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.place();
            CATransaction::commit();
        }
    }

    /// The window is calm or hidden: gives back all that is not on screen.
    pub fn rest(&mut self) {
        self.ring.rest();
    }
}

impl Drop for WindowSurface {
    fn drop(&mut self) {
        self.layer.removeFromSuperlayer();
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws a frame of one colour; returns its age and what was there.
    fn draw(r: &mut Ring, color: u32) -> (usize, u32) {
        let (pixels, stride, age) = r.frame().unwrap();
        assert!(stride >= 101 && stride % 16 == 0 && pixels.len() == stride * 50);
        let old = pixels[49 * stride + 100];
        pixels.fill(color);
        (age, old)
    }

    #[test]
    fn surfaces_keep_their_pixels_and_know_their_age() {
        let mut r = Ring::default();
        r.resize(101, 50);
        assert_eq!(draw(&mut r, 1).0, 0);
        // Nobody reads it, so it is the next one, too.
        assert_eq!(draw(&mut r, 2), (1, 1));
        // As when the window server shows it.
        let first = r.show().map(|s| s.id()).unwrap();
        r.held[0].surface.increment_use_count();
        assert_eq!(draw(&mut r, 3).0, 0);
        r.show().unwrap();
        assert_ne!(r.held[0].surface.id(), first);
        assert_eq!(draw(&mut r, 4), (1, 3));
        r.show().unwrap();
        r.held[0].surface.increment_use_count();
        for s in r.held.iter().filter(|s| s.surface.id() == first) {
            s.surface.decrement_use_count();
        }
        assert_eq!(draw(&mut r, 5), (3, 2));
        assert_eq!(r.held.len() + usize::from(r.open.is_some()), 2);
        // Only the one on screen is kept.
        r.show().unwrap();
        r.held.iter().filter(|s| s.surface.is_in_use()).for_each(|s| s.surface.decrement_use_count());
        r.rest();
        assert_eq!((r.held.len(), draw(&mut r, 6)), (1, (1, 5)));
        // Another size begins from nothing.
        r.resize(1000, 50);
        assert_eq!(r.frame().unwrap().2, 0);
        r.resize(0, 0);
        let _ = r.frame();
        r.resize(u32::MAX, u32::MAX);
        assert!(r.frame().is_err());
    }

    #[test]
    fn what_is_not_needed_goes() {
        let mut r = Ring::default();
        r.resize(101, 50);
        draw(&mut r, 1);
        r.show().unwrap();
        r.held[0].surface.increment_use_count();
        draw(&mut r, 2);
        r.show().unwrap();
        assert_eq!(r.held.len(), 2);
        for i in 0..UNUSED as u32 {
            draw(&mut r, i);
            r.show().unwrap();
        }
        assert_eq!(r.held.len(), 1);
    }
}
