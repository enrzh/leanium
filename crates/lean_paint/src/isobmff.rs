//! What the header of an AVIF file says (ISO/IEC 14496-12 and 23008-12),
//! without a decoder: the brands and the properties of the pictures. The sizes
//! are checked here before the decoder of the system sees the file.

/// Boxes that are looked at in one place.
const MAX_BOXES: usize = 1024;

/// The sizes of an AVIF picture.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Avif {
    /// As it is shown: cut (`clap`) and turned (`irot`).
    pub size: (u32, u32),
    /// The pixels of the largest picture in the file.
    pub coded: u64,
}

/// Whether a file names itself AVIF.
pub(crate) fn is_avif(data: &[u8]) -> bool {
    let Some((b"ftyp", body)) = boxes(data).next() else {
        return false;
    };
    // The major brand, a version, and the compatible brands.
    let major = body.first_chunk::<4>();
    let others = body.get(8..).unwrap_or_default().as_chunks::<4>().0;
    major == Some(b"avif") || others.iter().take(MAX_BOXES).any(|b| b == b"avif")
}

/// The kinds and contents of the boxes in `data`. The last one may be cut off.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let (short, rest) = data.split_first_chunk::<4>()?;
        let (kind, mut rest) = rest.split_first_chunk::<4>()?;
        let mut head = 8;
        let size = match u32::from_be_bytes(*short) {
            0 => u64::MAX,
            1 => {
                let (long, after) = rest.split_first_chunk::<8>()?;
                (rest, head) = (after, 16);
                u64::from_be_bytes(*long)
            }
            n => n.into(),
        };
        let len = usize::try_from(size.checked_sub(head)?).unwrap_or(usize::MAX).min(rest.len());
        let (body, after) = rest.split_at(len);
        data = after;
        Some((kind, body))
    })
    .take(MAX_BOXES)
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|b| b.0 == kind).map(|b| b.1)
}

/// A number of `n` bytes at the front.
fn number(data: &mut &[u8], n: usize) -> Option<u32> {
    let (head, rest) = data.split_at_checked(n)?;
    *data = rest;
    Some(head.iter().fold(0, |v, b| v << 8 | u32::from(*b)))
}

/// Which properties (counted from one) belong to an item.
fn associations(iprp: &[u8], item: u32) -> Option<Vec<usize>> {
    for (kind, mut body) in boxes(iprp) {
        if kind != b"ipma" {
            continue;
        }
        let version = number(&mut body, 1)?;
        let wide = number(&mut body, 3)? & 1 == 1;
        for _ in 0..number(&mut body, 4)? {
            let id = number(&mut body, if version == 0 { 2 } else { 4 })?;
            let count = number(&mut body, 1)?;
            let mut found = Vec::new();
            for _ in 0..count {
                // The top bit says whether it is essential.
                let index = number(&mut body, if wide { 2 } else { 1 })?;
                found.push((index & if wide { 0x7fff } else { 0x7f }) as usize);
            }
            if id == item {
                return Some(found);
            }
        }
    }
    None
}

/// The sizes of the primary item of an AVIF file.
pub(crate) fn avif(data: &[u8]) -> Option<Avif> {
    if !is_avif(data) {
        return None;
    }
    // A full box: a version and flags come first.
    let meta = child(data, b"meta")?.get(4..)?;
    let mut pitm = child(meta, b"pitm")?;
    let version = number(&mut pitm, 1)?;
    number(&mut pitm, 3)?;
    let primary = number(&mut pitm, if version == 0 { 2 } else { 4 })?;
    let iprp = child(meta, b"iprp")?;
    let properties: Vec<_> = boxes(child(iprp, b"ipco")?).collect();
    // Another codec under this name is not for the decoder of that one.
    if !properties.iter().any(|p| p.0 == b"av1C") || properties.iter().any(|p| p.0 == b"hvcC") {
        return None;
    }
    // `ispe`: a version and flags, width, height.
    let extent = |mut body: &[u8]| {
        number(&mut body, 4)?;
        Some((number(&mut body, 4)?, number(&mut body, 4)?))
    };
    let mut coded = 0;
    for (kind, body) in &properties {
        if *kind == b"ispe" {
            let (w, h) = extent(*body)?;
            if w > crate::images::MAX_SIDE || h > crate::images::MAX_SIDE {
                return None;
            }
            coded = coded.max(u64::from(w) * u64::from(h));
        }
    }
    let (mut size, mut clap, mut turned) = (None, None, false);
    for index in associations(iprp, primary)? {
        let Some(&(kind, mut body)) = index.checked_sub(1).and_then(|i| properties.get(i)) else {
            continue;
        };
        match kind {
            b"ispe" => size = extent(body),
            // Width and height of the part that is shown, as fractions.
            b"clap" => {
                let mut side = || -> Option<u32> { number(&mut body, 4)?.checked_div(number(&mut body, 4)?) };
                clap = side().zip(side());
            }
            b"irot" => turned = number(&mut body, 1)? & 1 == 1,
            _ => {}
        }
    }
    let (mut w, mut h) = size?;
    if let Some((cw, ch)) = clap {
        if (1..=w).contains(&cw) && (1..=h).contains(&ch) {
            (w, h) = (cw, ch);
        }
    }
    if w == 0 || h == 0 {
        return None;
    }
    let size = if turned { (h, w) } else { (w, h) };
    Some(Avif { size, coded })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED_BLUE: &[u8] = include_bytes!("../tests/data/red-blue.avif");
    const HALF_GREEN: &[u8] = include_bytes!("../tests/data/half-green.avif");

    #[test]
    fn the_header_gives_the_shown_size() {
        // Coded with even sides, and cut.
        assert_eq!(avif(RED_BLUE), Some(Avif { size: (33, 17), coded: 34 * 18 }));
        assert_eq!(avif(HALF_GREEN), Some(Avif { size: (16, 16), coded: 256 }));
        assert!(!is_avif(include_bytes!("../tests/data/red-blue.heic")));
    }

    #[test]
    fn damage_never_panics() {
        for good in [RED_BLUE, HALF_GREEN] {
            for i in 0..good.len() {
                avif(&good[..i]);
                for flip in [1 << (i % 8), 0x80, 0xff] {
                    let mut data = good.to_vec();
                    data[i] ^= flip;
                    avif(&data);
                }
            }
        }
    }
}
