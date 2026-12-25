//! A PDF file made of pictures, one on each sheet of A4. The pictures are PNG
//! files without transparency, whose data a PDF file takes as it is.

/// A4 in points.
const SHEET: (f32, f32) = (595.0, 842.0);
/// Height of a sheet for a width of one.
pub(crate) const SHAPE: f32 = SHEET.1 / SHEET.0;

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
                let side = |at: usize| -> Option<u32> { Some(u32::from_be_bytes(chunk.get(at..at + 4)?.try_into().ok()?)) };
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
            out.extend_from_slice(format!("{number} 0 obj\n<< {dictionary} /Length {} >>\nstream\n", stream.len()).as_bytes());
            out.extend_from_slice(stream);
            out.extend_from_slice(b"\nendstream\nendobj\n");
        }
        None => out.extend_from_slice(format!("{number} 0 obj\n<< {dictionary} >>\nendobj\n").as_bytes()),
    }
}

/// The file with a sheet for each picture, which is as wide as the sheet and
/// begins at its top. `None` if one of them cannot be used.
pub(crate) fn of_pictures(pictures: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut places = Vec::new();
    // Objects 1 and 2, then three for each sheet.
    object(&mut out, &mut places, "/Type /Catalog /Pages 2 0 R", None);
    let kids: String = (0..pictures.len()).map(|i| format!("{} 0 R ", 3 + 3 * i)).collect();
    object(&mut out, &mut places, &format!("/Type /Pages /Kids [{kids}] /Count {}", pictures.len()), None);
    for (i, png) in pictures.iter().enumerate() {
        let (width, height, data) = parts(png)?;
        let (contents, image) = (4 + 3 * i, 5 + 3 * i);
        let sheet = format!(
            "/Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Contents {contents} 0 R \
             /Resources << /XObject << /P {image} 0 R >> >>",
            SHEET.0, SHEET.1
        );
        object(&mut out, &mut places, &sheet, None);
        let tall = SHEET.0 * height as f32 / width as f32;
        let draw = format!("q {} 0 0 {tall:.2} 0 {:.2} cm /P Do Q", SHEET.0, SHEET.1 - tall);
        object(&mut out, &mut places, "", Some(draw.as_bytes()));
        let picture = format!(
            "/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /FlateDecode \
             /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns {width} >>"
        );
        object(&mut out, &mut places, &picture, Some(&data));
    }
    let table = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", places.len() + 1).as_bytes());
    for place in &places {
        out.extend_from_slice(format!("{place:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n", places.len() + 1).as_bytes());
    Some(out)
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
        let pdf = of_pictures(&[png.clone(), png]).unwrap_or_default();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4") && text.contains("/Count 2") && text.ends_with("%%EOF\n"));
        assert!(of_pictures(&[b"no".to_vec()]).is_none());
    }
}
