//! AVIF through ImageIO.
#![cfg(target_os = "macos")]

use lean_sys::{decode_avif, reads_avif};

const RED_BLUE: &[u8] = include_bytes!("../../lean_paint/tests/data/red-blue.avif");
const HEIC: &[u8] = include_bytes!("../../lean_paint/tests/data/red-blue.heic");

#[test]
fn only_avif_of_the_allowed_size_is_drawn() {
    if !reads_avif() {
        return;
    }
    let all = decode_avif(RED_BLUE, 33, 17, 33 * 17).expect("decodes");
    assert_eq!(all.len(), 33 * 17 * 4);
    assert!(all[0] > 250 && all[2] < 5 && all[3] == 255, "{:?}", &all[..4]);
    // The system reads HEIC, too; it is not asked to.
    assert!(decode_avif(HEIC, 33, 17, 1 << 20).is_none());
    // More pixels in the file than the caller allows.
    assert!(decode_avif(RED_BLUE, 4, 4, 16).is_none());
    assert!(decode_avif(RED_BLUE, 0, 17, 1 << 20).is_none());
    assert!(decode_avif(&[], 4, 4, 1 << 20).is_none());
    assert!(decode_avif(b"no picture at all", 4, 4, 1 << 20).is_none());
}
