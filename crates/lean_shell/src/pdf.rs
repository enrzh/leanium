//! A PDF file made of pictures, one on each sheet. The pictures are PNG
//! files without transparency, whose data a PDF file takes as it is.

/// Hint for native printing that all sheets have the same size.
pub(crate) const HEADER: &[u8] = b"%PDF-1.4\n%Leanium uniform sheets\n";

/// A4 in points.
const SHEET: (f32, f32) = (595.0, 842.0);

/// The size of a PNG file with 8 bits of red, green and blue, and its data.
fn parts(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut rest = png.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let (mut size, mut data) = (None, Vec::new());
    while let Some((head, tail)) = rest.split_at_checked(8) {
        let length = u32::from_be_bytes(head.get(..4)?.try_into().ok()?) as usize;
        let chunk = tail.get(..length)?;
        match head.get(4..)? {
            // 8 bits, red green blue, not interlaced.
            b"IHDR" if chunk.get(8..10) == Some(&[8, 2][..]) && chunk.get(12) == Some(&0) => {
                let side = |at: usize| -> Option<u32> {
                    Some(u32::from_be_bytes(chunk.get(at..at + 4)?.try_into().ok()?))
                };
                size = Some((side(0)?, side(4)?));
            }
            b"IHDR" => return None,
            b"IDAT" => data.extend_from_slice(chunk),
            _ => {}
        }
        // And the check sum.
        rest = tail.get(length.checked_add(4)?..)?;
    }
    let (width, height) = size.filter(|s| s.0 > 0 && s.1 > 0)?;
    Some((width, height, data))
}

/// Writes one object and notes where it is.
fn object(out: &mut Vec<u8>, places: &mut Vec<usize>, dictionary: &str, stream: Option<&[u8]>) {
    places.push(out.len());
    let number = places.len();
    match stream {
        Some(stream) => {
            out.extend_from_slice(
                format!(
                    "{number} 0 obj\n<< {dictionary} /Length {} >>\nstream\n",
                    stream.len()
                )
                .as_bytes(),
            );
            out.extend_from_slice(stream);
            out.extend_from_slice(b"\nendstream\nendobj\n");
        }
        None => out
            .extend_from_slice(format!("{number} 0 obj\n<< {dictionary} >>\nendobj\n").as_bytes()),
    }
}

/// The file with a sheet for each picture, which is as wide as the sheet and
/// begins at its top. `None` if one of them cannot be used.
pub fn of_pictures(pictures: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut file = PicturePdf::new([SHEET.0, SHEET.1, 0., 0., SHEET.0]);
    for png in pictures {
        file.push(png)?;
    }
    file.finish()
}

/// Writes each image immediately. Only the bounded output and object offsets survive.
pub struct PicturePdf {
    geometry: [f32; 5],
    out: Vec<u8>,
    places: Vec<usize>,
}

impl PicturePdf {
    /// Paper width, height, left and top margins and content width in points.
    pub fn new(geometry: [f32; 5]) -> Self {
        let mut out = HEADER.to_vec();
        let mut places = Vec::new();
        object(&mut out, &mut places, "/Type /Catalog /Pages 2 0 R", None);
        // Reserve object two for the page tree, whose size is not yet known.
        places.push(0);
        Self {
            geometry,
            out,
            places,
        }
    }

    /// Append a PNG. Reject an oversized job instead of silently truncating it.
    pub fn push(&mut self, png: &[u8]) -> Option<()> {
        let [w, h, left, top, across] = self.geometry;
        let (width, height, data) = parts(png)?;
        let (out, places) = (&mut self.out, &mut self.places);
        if out.len().checked_add(data.len())? > crate::session::MOST_SHEET_BYTES {
            return None;
        }
        let (contents, image) = (places.len() + 2, places.len() + 3);
        let sheet = format!(
            "/Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Contents {contents} 0 R \
             /Resources << /XObject << /P {image} 0 R >> >>",
            w, h
        );
        object(out, places, &sheet, None);
        let tall = across * height as f32 / width as f32;
        let draw = format!(
            "q {across} 0 0 {tall:.3} {left} {:.3} cm /P Do Q",
            h - top - tall
        );
        object(out, places, "", Some(draw.as_bytes()));
        let picture = format!(
            "/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /FlateDecode \
             /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns {width} >>"
        );
        object(out, places, &picture, Some(&data));
        Some(())
    }

    /// Finish the page tree and cross-reference table.
    pub fn finish(self) -> Option<Vec<u8>> {
        let Self {
            mut out,
            mut places,
            ..
        } = self;
        let count = (places.len() - 2) / 3;
        let kids: String = (0..count).map(|i| format!("{} 0 R ", 3 + 3 * i)).collect();
        places[1] = out.len();
        out.extend_from_slice(
            format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {count} >>\nendobj\n")
                .as_bytes(),
        );
        let table = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", places.len() + 1).as_bytes(),
        );
        for place in &places {
            out.extend_from_slice(format!("{place:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
                places.len() + 1
            )
            .as_bytes(),
        );
        (out.len() <= crate::session::MOST_SHEET_BYTES).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sheet_for_each_picture() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |name: &[u8], data: &[u8]| {
            png.extend_from_slice(&(data.len() as u32).to_be_bytes());
            png.extend_from_slice(name);
            png.extend_from_slice(data);
            png.extend_from_slice(&[0; 4]);
        };
        chunk(b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        chunk(b"IDAT", b"abc");
        let pdf = of_pictures(&[png.clone(), png.clone()]).unwrap_or_default();
        let text = String::from_utf8_lossy(&pdf);
        assert!(
            text.starts_with("%PDF-1.4") && text.contains("/Count 2") && text.ends_with("%%EOF\n")
        );
        assert!(of_pictures(&[b"no".to_vec()]).is_none());
        let mut file = PicturePdf::new([612., 792., 36., 36., 540.]);
        for _ in 0..65 {
            file.push(&png).unwrap();
        }
        let bytes = file.finish().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Count 65 ") && text.contains("197 0 obj"));
        assert!(text.contains("540 0 0 270.000 36 486.000 cm"));
    }
}
