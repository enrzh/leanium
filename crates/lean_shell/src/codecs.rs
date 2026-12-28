//! The names of codecs that only some machines decode, and of WebM. A page asks
//! before it chooses what to send, so the answer is that of the system: VP9 and
//! AV1 only with hardware for them, see [`lean_sys::video::decodes`]. Else the
//! page takes H.264, which is always there.

use lean_js::MediaSupport;
use lean_sys::aac::decodes_vorbis;
use lean_sys::video::{decodes, Codec};

use crate::segments::{AUDIO, VIDEO};

/// The kind of track that a codec is for, if it can be played: in small letters,
/// in WebM or in MP4.
pub(crate) fn kind_of(codec: &str, webm: bool) -> Option<usize> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    if codec == "opus" || webm && codec == "vorbis" && decodes_vorbis() {
        return Some(AUDIO);
    }
    if !webm && avc(codec) {
        return Some(VIDEO);
    }
    // By our own decoder, so everywhere.
    if webm && matches!(codec, "vp8" | "vp8.0") {
        return Some(VIDEO);
    }
    let known = match codec.split_once('.') {
        Some(("hvc1" | "hev1", rest)) if !webm => hevc(rest).then_some(Codec::Hevc),
        Some(("vp09", rest)) => vp9(rest).then_some(Codec::Vp9),
        Some(("av01", rest)) => av1(rest).then_some(Codec::Av1),
        _ => (webm && matches!(codec, "vp9" | "vp9.0")).then_some(Codec::Vp9),
    };
    known.filter(|&codec| decodes(codec)).map(|_| VIDEO)
}

// RFC 6381 profile_idc, constraint flags and level_idc. Extended with
// constraint_set1 also conforms to Main. Level 1b has two representations.
fn avc(codec: &str) -> bool {
    let Some(("avc1" | "avc3", digits)) = codec.split_once('.') else {
        return false;
    };
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(value) = u32::from_str_radix(digits, 16) else {
        return false;
    };
    let (profile, flags, level) = (value >> 16, (value >> 8) & 255, value & 255);
    let known = matches!(profile, 66 | 77 | 100) || profile == 88 && flags & 64 != 0;
    known
        && flags & 3 == 0
        && (matches!(level, 10..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52)
            || level == 9 && profile == 100)
}

// HEVC Main and Main 10, general profile space. Only claim 10-bit on
// Apple silicon. The output path is SDR.
fn hevc(rest: &str) -> bool {
    let mut fields = rest.split('.');
    let (Some(profile), Some(compat), Some(tier)) = (fields.next(), fields.next(), fields.next())
    else {
        return false;
    };
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    if !matches!(profile, "1" | "2") || compat.len() > 8 || !hex(compat) {
        return false;
    }
    let Some(level) = tier.strip_prefix(['l', 'h']) else {
        return false;
    };
    if !is_number(level) || level.starts_with('0') {
        return false;
    }
    let Ok(level) = level.parse::<u8>() else {
        return false;
    };
    let profile = if profile == "1" { 1 } else { 2 };
    lean_sys::video::hevc_profile(profile, tier.starts_with('h'), level)
        && fields
            .enumerate()
            .all(|(i, f)| i < 6 && f.len() == 2 && hex(f))
}

#[test]
fn mp4_profiles() {
    for name in ["avc1.42e01e", "avc3.640034", "avc3.58401f"] {
        assert!(avc(name));
    }
    for name in [
        "avc1.640019",
        "avc3.6400ff",
        "avc3.6e0028",
        "avc3.640328",
        "avc3.+20011",
    ] {
        assert!(!avc(name));
    }
    assert!(hevc("1.6.l93.b0"));
    for name in ["1.6.h93", "4.1.l93", "1.6.l255", "1.6.l93.zz"] {
        assert!(!hevc(name));
    }
}

/// Whether the numbers of colours are not of a film that needs a screen of more
/// brightness: PQ and HLG.
fn is_usual(curve: Option<&&str>) -> bool {
    !matches!(curve.copied(), Some("16" | "18"))
}

/// Profile, level, depth, and then maybe subsampling, primaries, curve, matrix
/// and range.
fn vp9(rest: &str) -> bool {
    let parts: Vec<&str> = rest.split('.').collect();
    let sound = parts.iter().all(|p| p.len() == 2 && is_number(p)) && parts.len() <= 8;
    let [profile, level, depth, ..] = parts[..] else {
        return false;
    };
    let level = matches!(
        level,
        "10" | "11"
            | "20"
            | "21"
            | "30"
            | "31"
            | "40"
            | "41"
            | "50"
            | "51"
            | "52"
            | "60"
            | "61"
            | "62"
    );
    // 4:2:0 only, with 8 or 10 bits.
    let format = matches!((profile, depth), ("00", "08") | ("02", "10"));
    let small = parts.get(3).is_none_or(|s| matches!(*s, "00" | "01"));
    sound && level && format && small && is_usual(parts.get(5))
}

/// Profile, level with tier, depth, and then maybe whether it is grey,
/// subsampling, primaries, curve, matrix and range.
fn av1(rest: &str) -> bool {
    let parts: Vec<&str> = rest.split('.').collect();
    let [profile, level, depth, ref more @ ..] = parts[..] else {
        return false;
    };
    let level = level
        .strip_suffix(['m', 'h'])
        .is_some_and(|n| n.len() == 2 && is_number(n) && n <= "23");
    let format = profile == "0" && matches!(depth, "08" | "10");
    let small = more
        .get(1)
        .is_none_or(|s| matches!(*s, "110" | "111" | "112"));
    let sound = more.len() <= 6 && more.iter().all(|p| is_number(p));
    sound && level && format && small && is_usual(more.get(3))
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// What `canPlayType` says of WebM and of sound in Ogg; `None` if it is something else.
pub(crate) fn webm(essence: &str, codecs: Option<&str>) -> Option<MediaSupport> {
    let film = match essence {
        "video/webm" => true,
        "audio/webm" | "audio/ogg" | "application/ogg" => false,
        _ => return None,
    };
    let good = |c: &str| kind_of(c.trim(), true).is_some_and(|kind| film || kind == AUDIO);
    Some(match codecs {
        _ if !cfg!(target_os = "macos") => MediaSupport::No,
        None => MediaSupport::Maybe,
        Some(list) if list.split(',').all(good) => MediaSupport::Probably,
        _ => MediaSupport::No,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for good in [
            "00.10.08",
            "00.51.08",
            "02.51.10.01.01.01.01.00",
            "00.41.08.00.02.02.02.00",
        ] {
            assert!(vp9(good), "{good}");
        }
        for bad in [
            "",
            "00",
            "00.10",
            "01.10.08",
            "00.10.10",
            "00.99.08",
            "0.10.8",
            "00.10.08.03",
            "02.51.10.01.09.16.09.00",
            "00.10.08.01.01.01.01.00.00",
        ] {
            assert!(!vp9(bad), "{bad}");
        }
        for good in ["0.04m.08", "0.13h.10", "0.08m.10.0.110.01.01.01.0"] {
            assert!(av1(good), "{good}");
        }
        for bad in [
            "",
            "0.04m",
            "1.04m.08",
            "0.04.08",
            "0.24m.08",
            "0.04m.12",
            "0.04m.08.0.000",
            "0.08m.10.0.110.09.16.09.0",
        ] {
            assert!(!av1(bad), "{bad}");
        }
    }

    #[test]
    fn the_answer_is_that_of_the_machine() {
        let mac = cfg!(target_os = "macos");
        let vp9 = decodes(Codec::Vp9);
        assert_eq!(kind_of("vp9", true).is_some(), vp9);
        assert_eq!(kind_of("vp09.00.10.08", false).is_some(), vp9);
        assert_eq!(
            kind_of("av01.0.04m.08", true).is_some(),
            decodes(Codec::Av1)
        );
        assert_eq!(kind_of("opus", false), mac.then_some(AUDIO));
        for bad in ["vp8", "vp8.0", "vp9", "vorbis", "hev1.1.6", ""] {
            assert_eq!(kind_of(bad, false), None, "{bad}");
        }
        assert_eq!(kind_of("vp8", true), mac.then_some(VIDEO));
        let no = Some(MediaSupport::No);
        assert_eq!(webm("audio/webm", Some("vp9")), no);
        assert_eq!(webm("audio/webm", Some("vp8")), no);
        assert_eq!(webm("audio/ogg", Some("vp8, opus")), no);
        assert_eq!(webm("video/webm", Some("vp8, opus")) != no, mac);
        assert_eq!(webm("video/webm", None) != no, mac);
        assert_eq!(webm("audio/webm", Some("opus")) != no, mac);
        assert_eq!(webm("video/mp4", None), None);
    }
}
