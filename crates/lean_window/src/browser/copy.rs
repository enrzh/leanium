//! "Copy Image": the picture is asked for again, as "Save Image" does it, mostly out of the
//! cache, and becomes a PNG file on the clipboard. That happens on a thread; only the last
//! step is one of the window.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use lean_net::CancelHandle;
use lean_paint::{encode_png, render, Color, DisplayList, FontContext, ImageStore, Rect, Sampling};
use lean_shell::session::{Arrived, Navigation, Reply};

use super::Browser;

/// Most bytes of the file, and most pixels of the picture.
const MAX_FILE: usize = 64 << 20;
const MAX_PIXELS: u64 = 48 << 20;

type Copied = Arc<Mutex<Option<Result<Vec<u8>, String>>>>;

#[derive(Default)]
pub(super) struct State {
    /// The picture that is on its way.
    coming: Option<(Copied, CancelHandle)>,
}

impl Browser {
    /// Puts the picture at this address on the clipboard. One that was on its way will not
    /// come any more.
    pub(super) fn copy_image(&mut self, to: Navigation, now: Instant) {
        if let Some((_, old)) = self.copy.coming.take() {
            old.cancel();
        }
        if self.options.pasteboard.is_none() {
            return self.tell("There is no clipboard".into());
        }
        let to = Navigation { download: Some(String::new()), touched: Some(now), ..to };
        let (done, cancel) = (Copied::default(), CancelHandle::new());
        let (client, session, waker) = (self.shared.client.clone(), self.shared.session.clone(), self.waker.clone());
        let (theirs, stop) = (done.clone(), cancel.clone());
        let begun = std::thread::Builder::new().name("copy".into()).spawn(move || {
            let file = match Arrived::ask(&client, &to, session, stop) {
                Ok(Reply::File(answer)) => answer.read(MAX_FILE),
                Ok(_) => Err("there is no picture".into()),
                Err(e) => Err(e.to_string()),
            };
            *theirs.lock().unwrap_or_else(PoisonError::into_inner) = Some(file.and_then(as_png));
            waker();
        });
        if begun.is_ok() {
            self.copy.coming = Some((done, cancel));
        }
    }

    /// Takes the picture that has come.
    pub(super) fn tend_copies(&mut self) {
        let Some((done, _)) = &self.copy.coming else { return };
        let Some(done) = done.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        self.copy.coming = None;
        let put = |png: Vec<u8>| self.options.pasteboard.as_ref().is_some_and(|p| (p.put_picture)(&png));
        let word = match done.map(put) {
            Ok(true) => "Image copied".into(),
            Ok(false) => "The image could not be copied".into(),
            Err(why) => format!("The image could not be copied: {why}"),
        };
        self.tell(word);
    }
}

/// Any picture as a PNG file. Of one that moves it is the first.
fn as_png(file: Vec<u8>) -> Result<Vec<u8>, String> {
    let store = ImageStore::new(512 << 20);
    let image = store.add(file).map_err(|e| e.to_string())?;
    let (width, height) = store.size(image).ok_or("it has no size")?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("it is too large".into());
    }
    let fonts = FontContext::new();
    store.load_svg_fonts(image, &fonts);
    let mut list = DisplayList::new();
    list.image(image, Rect::new(0.0, 0.0, width as f32, height as f32), None, Sampling::Pixelated);
    let picture = render(&list, &store, &fonts, width, height, 1.0, Color::rgba(0, 0, 0, 0)).map_err(|e| e.to_string())?;
    Ok(encode_png(&picture))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_becomes_png() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='3'><rect width='2' height='3' fill='#f00'/></svg>";
        let png = as_png(svg.as_bytes().to_vec()).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        let store = ImageStore::default();
        let image = store.add(png.clone()).unwrap();
        assert_eq!(store.size(image), Some((4, 3)));
        // Once more it is the same.
        assert_eq!(as_png(png.clone()).unwrap(), png);
        assert!(as_png(b"<html>no picture".to_vec()).is_err());
        let huge = "<svg xmlns='http://www.w3.org/2000/svg' width='16000' height='16000'/>";
        assert!(as_png(huge.as_bytes().to_vec()).is_err());
    }
}
