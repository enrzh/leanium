//! A picture of the page in front, without anything that the window draws around it or above it, for
//! `tabs.captureVisibleTab` of an extension. Whether it may have one is decided in
//! `ext::host::snaps`; here the page has to be still the same.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use super::{view_of, Browser, Frame, PxRect, Seen, Showing};
use crate::ext::host::Snap;

/// Pictures that are written, by the number of the question.
pub(super) type Snaps = Arc<Mutex<Vec<(u64, Option<String>)>>>;

/// Bytes as text of the usual 64 letters.
fn as_text(bytes: &[u8], out: &mut String) {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    out.reserve(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let at = |i: usize| u32::from(three.get(i).copied().unwrap_or(0));
        let all = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            let letter = LETTERS[(all >> (18 - 6 * i) & 63) as usize];
            out.push(if i > three.len() { '=' } else { letter as char });
        }
    }
}

impl Browser {
    /// The page in front as it is in the window: opaque pixels of three bytes, and the size.
    fn snap(&mut self, now: Instant) -> Option<(Vec<u8>, u32, u32)> {
        if self.showing != Showing::Page || self.is_covered() {
            return None;
        }
        let ((w, h), area) = (self.size, self.page_area());
        let shown = self.tabs.get(self.active).and_then(|t| t.shown.as_ref())?;
        let seen = Seen::new(&mut self.tiles, &shown.info, view_of(&shown.info, shown.scroll.offset(), area));
        self.prepare_lens(self.pulled_area(), Some(&seen));
        let mut pixels = vec![0u32; w as usize * h as usize];
        self.panes.hide(true);
        let gaps = self.paint(&mut Frame::part(&mut pixels, w as usize, area), Some(&seen), &[], now);
        self.panes.hide(false);
        if gaps.missing > 0 {
            // Parts of it are not painted yet.
            return None;
        }
        Some((cut(&pixels, w as usize, area), area.w as u32, area.h as u32))
    }

    /// Makes a picture for an extension. It is written by another thread, as that takes a while.
    pub(super) fn capture_page(&mut self, snap: Snap, to: &Snaps, now: Instant) {
        let front = self.tab().filter(|t| t.number.number() == snap.tab).and_then(|t| t.shown.as_ref());
        let same = snap.window == self.window && front.is_some_and(|s| s.info.url == snap.url);
        let picture = if same { self.snap(now) } else { None };
        let (all, waker, ask) = (to.clone(), self.waker.clone(), snap.ask);
        let put = move |done: Option<String>| {
            all.lock().unwrap_or_else(PoisonError::into_inner).push((ask, done));
            waker();
        };
        let Some((pixels, w, h)) = picture else { return put(None) };
        let failed = put.clone();
        let write = move || {
            let mut out = format!("data:image/{};base64,", if snap.quality.is_some() { "jpeg" } else { "png" });
            let file = lean_paint::encode_rgb(&pixels, w, h, snap.quality);
            if let Some(file) = &file {
                as_text(file, &mut out);
            }
            put(file.map(|_| out));
        };
        if std::thread::Builder::new().name("picture of a page".into()).spawn(write).is_err() {
            failed(None);
        }
    }
}

/// The part of a window as bytes for red, green and blue.
fn cut(pixels: &[u32], stride: usize, area: PxRect) -> Vec<u8> {
    let (x, y, w, h) = (area.x.max(0) as usize, area.y.max(0) as usize, area.w.max(0) as usize, area.h.max(0) as usize);
    let mut out = Vec::with_capacity(w * h * 3);
    for row in y..y + h {
        let at = row * stride + x;
        for p in pixels.get(at..at + w).unwrap_or_default() {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_become_text() {
        for (bytes, says) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            let mut out = String::new();
            as_text(bytes.as_bytes(), &mut out);
            assert_eq!(out, says);
        }
    }

    #[test]
    fn only_the_page_is_in_the_picture() {
        let pixels: Vec<u32> = (0..12).map(|i| 0xff00_0000 | i).collect();
        assert_eq!(cut(&pixels, 4, PxRect::new(1, 1, 2, 2)), [0, 0, 5, 0, 0, 6, 0, 0, 9, 0, 0, 10]);
    }
}
