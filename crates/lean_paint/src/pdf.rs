//! PDF 1.4 from a print display list. Shared resources live on the page tree.
//! Only one sheet's commands and one fallback patch are needed at a time.
use crate::geometry::IRect;
use crate::*;
use std::collections::HashMap;
use std::fmt::Write as FmtWrite;
use std::io::Write as IoWrite;

mod drawing;
mod text;
pub(crate) use text::Sources;

/// Generated sheets all use one paper size, even beyond the decoder's initial size list.
pub const HEADER: &[u8] = b"%PDF-1.4\n%Leanium uniform sheets\n";

struct File {
    bytes: Vec<u8>,
    offsets: Vec<usize>,
    limit: usize,
}

impl File {
    fn object(&mut self, dict: &str, stream: Option<&[u8]>) -> Option<usize> {
        let n = self.offsets.len() + 1;
        if n > 300_000
            || self.bytes.len() + dict.len() + stream.map_or(0, <[u8]>::len) + 100 > self.limit
        {
            return None;
        }
        self.offsets.push(self.bytes.len());
        write!(self.bytes, "{n} 0 obj\n<< {dict} ").ok()?;
        if let Some(data) = stream {
            writeln!(self.bytes, "/Length {} >>\nstream", data.len()).ok()?;
            self.bytes.extend_from_slice(data);
            self.bytes.extend_from_slice(b"\nendstream");
        } else {
            self.bytes.extend_from_slice(b">>");
        }
        self.bytes.extend_from_slice(b"\nendobj\n");
        Some(n)
    }
}

fn hex(data: &[u8]) -> String {
    let mut s = String::new();
    for b in data {
        let _ = write!(s, "{b:02X}");
    }
    s
}
fn unicode(s: &str) -> String {
    let mut out = String::new();
    for c in s[..s.char_indices().nth(2048).map_or(s.len(), |p| p.0)].encode_utf16() {
        let _ = write!(out, "{c:04X}");
    }
    out
}

/// One bounded print job. Use the same image and font stores for all pages.
pub struct Pdf {
    file: File,
    paper: [f32; 5],
    pages: Vec<usize>,
    fonts: text::Subsets,
    images: HashMap<u64, usize>,
    pictures: String,
    shadings: String,
    alpha: [bool; 256],
    // Raster fallback work across all sheets, including repeated prefix replay.
    pixels: usize,
    work: usize,
}

impl Pdf {
    /// Paper width, height, left margin, top margin and content width in points.
    pub fn new(paper: [f32; 5], title: &str, lang: &str, limit: usize) -> Option<Self> {
        if !paper.iter().all(|v| v.is_finite()) {
            return None;
        }
        let mut file = File {
            bytes: HEADER.to_vec(),
            offsets: Vec::new(),
            limit,
        };
        let lang = if !lang.is_empty()
            && lang.len() <= 128
            && lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            format!("/Lang ({lang})")
        } else {
            String::new()
        };
        file.object(&format!("/Type /Catalog /Pages 2 0 R {lang}"), None)?;
        file.offsets.push(0);
        file.object(&format!("/Title <FEFF{}>", unicode(title)), None)?;
        Some(Self {
            file,
            paper,
            pages: vec![],
            fonts: Default::default(),
            images: HashMap::new(),
            pictures: String::new(),
            shadings: String::new(),
            alpha: [false; 256],
            pixels: 128_000_000,
            work: 256 << 20,
        })
    }

    /// Append a page in CSS pixels. Links are clipped to the printed slice.
    pub fn sheet<'a>(
        &mut self,
        list: &DisplayList,
        fonts: &FontContext,
        images: &ImageStore,
        size: (f32, f32),
        scale: f32,
        links: impl Iterator<Item = (Rect, &'a str)>,
    ) -> Option<()> {
        let [w, h, left, top, across] = self.paper;
        let (width, height) = size;
        let zoom = across / width;
        let bottom = h - top;
        if ![width, height, zoom, scale]
            .iter()
            .all(|v| v.is_finite() && *v > 0.)
            || width.max(height) * scale > 3002.
        {
            return None;
        }
        let mut annots = String::new();
        for (r, url) in links {
            if r.is_empty()
                || url.len() > 8192
                || !url.starts_with("https://") && !url.starts_with("http://")
            {
                continue;
            }
            let (x, y, right, end) = (
                r.x.max(0.),
                r.y.max(0.),
                r.right().min(width),
                r.bottom().min(height),
            );
            if right <= x || end <= y {
                continue;
            }
            let id=self.file.object(&format!("/Type /Annot /Subtype /Link /Rect [{} {} {} {}] /Border [0 0 0] /A << /S /URI /URI <{}> >>",left+x*zoom,bottom-end*zoom,left+right*zoom,bottom-y*zoom,hex(url.as_bytes())),None)?;
            write!(annots, "{id} 0 R ").ok()?;
        }
        let mut s =
            format!("q {zoom} 0 0 -{zoom} {left} {bottom} cm\n0 0 {width} {height} re W n\n");
        self.draw(
            &mut s,
            list,
            fonts,
            images,
            scale,
            Rect::new(0., 0., width * scale, height * scale).round_out(),
        )?;
        s.push_str("Q\n");
        if s.contains("NaN") || s.contains("inf") {
            return None;
        }
        let contents = self.file.object("", Some(s.as_bytes()))?;
        let page=self.file.object(&format!("/Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents {contents} 0 R /Annots [{annots}]"),None)?;
        self.pages.push(page);
        Some(())
    }

    /// Write shared fonts, page tree and cross-reference offsets.
    pub fn finish(mut self) -> Option<Vec<u8>> {
        if self.pages.is_empty() {
            return None;
        }
        let fonts = self.fonts.finish(&mut self.file)?;
        let mut states = String::new();
        for (a, used) in self.alpha.into_iter().enumerate() {
            if used {
                write!(states, "/A{a} << /ca {} >> ", a as f32 / 255.).ok()?;
            }
        }
        let File {
            mut bytes,
            mut offsets,
            limit,
        } = self.file;
        offsets[1] = bytes.len();
        write!(
            bytes,
            "2 0 obj\n<< /Type /Pages /Count {} /Kids [",
            self.pages.len()
        )
        .ok()?;
        for id in self.pages {
            write!(bytes, "{id} 0 R ").ok()?;
        }
        writeln!(bytes,"] /Resources << /Font << {fonts} >> /XObject << {} >> /Shading << {} >> /ExtGState << {states} >> >> >>\nendobj",self.pictures,self.shadings).ok()?;
        let start = bytes.len();
        let size = offsets.len() + 1;
        writeln!(bytes, "xref\n0 {size}\n0000000000 65535 f ").ok()?;
        for offset in offsets {
            writeln!(bytes, "{offset:010} 00000 n ").ok()?;
        }
        writeln!(
            bytes,
            "trailer\n<< /Size {size} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{start}\n%%EOF"
        )
        .ok()?;
        (bytes.len() <= limit).then_some(bytes)
    }
}

#[cfg(test)]
mod tests;
