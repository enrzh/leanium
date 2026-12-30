use std::path::Path;
use std::time::Instant;

use lean_paint::{encode_png, Pixmap};
use super::Browser;

/// Composes the window contents once more and writes them as PNG.
pub(crate) fn screenshot(b: &mut Browser, file: &Path, now: Instant) -> Result<(), String> {
    let area = b.page_area();
    let (w, h) = (area.w as u32, (area.y + area.h) as u32);
    let mut pixels = vec![0u32; w as usize * h as usize];
    b.draw(&mut pixels, now);
    let mut p = Pixmap::new(w, h).ok_or("the window is too large")?;
    for (out, c) in p.data_mut().as_chunks_mut::<4>().0.iter_mut().zip(&pixels) {
        let [_, r, g, b] = c.to_be_bytes();
        *out = [r, g, b, 255];
    }
    std::fs::write(file, encode_png(&p))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))
}
