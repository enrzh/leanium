//! AES-128 in the mode CBC, by the library of the system, for the pieces of
//! streams (RFC 8216, 4.3.2.4). It is not checked whether they were changed on
//! the way: nothing in them says so.

/// The bytes of `data` in clear, without the padding at the end; `None` if it is
/// not whole blocks, or the padding is not that of PKCS #7.
#[cfg(target_os = "macos")]
pub fn open_cbc(key: &[u8; 16], start: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    use std::ffi::c_void;

    extern "C" {
        fn CCCrypt(
            operation: u32,
            algorithm: u32,
            options: u32,
            key: *const c_void,
            key_length: usize,
            start: *const c_void,
            data: *const c_void,
            data_length: usize,
            out: *mut c_void,
            out_room: usize,
            out_length: *mut usize,
        ) -> i32;
    }

    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(data.len()).ok()?;
    out.resize(data.len(), 0u8);
    let mut made = 0;
    // SAFETY: all lengths are those of the slices; the function writes no more
    // than `out_room` bytes. 1 is decryption, 0 is AES; without options there is no
    // padding for it to look at.
    let status = unsafe {
        CCCrypt(
            1,
            0,
            0,
            key.as_ptr().cast(),
            key.len(),
            start.as_ptr().cast(),
            data.as_ptr().cast(),
            data.len(),
            out.as_mut_ptr().cast(),
            out.len(),
            &mut made,
        )
    };
    if status != 0 || made != data.len() {
        return None;
    }
    let more = usize::from(*out.last()?);
    let end = out.len().checked_sub(more)?;
    let good = (1..=16).contains(&more) && out.get(end..)?.iter().all(|b| usize::from(*b) == more);
    out.truncate(end);
    good.then_some(out)
}

/// Nothing on this system.
#[cfg(not(target_os = "macos"))]
pub fn open_cbc(_key: &[u8; 16], _start: &[u8; 16], _data: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// Made with `openssl enc -aes-128-cbc`.
    #[test]
    fn a_text_of_openssl() {
        let key: [u8; 16] = std::array::from_fn(|i| i as u8);
        let start: [u8; 16] = std::array::from_fn(|i| 16 + i as u8);
        let data: [u8; 32] = [
            0xc1, 0x2d, 0x8d, 0xb0, 0x2f, 0x4c, 0x65, 0xfe, 0x05, 0xea, 0xc0, 0xae,
            0xb5, 0x1c, 0xc7, 0xad, 0x09, 0x4c, 0x01, 0xe0, 0x2e, 0xbc, 0xd2, 0xb8,
            0x5e, 0x76, 0x3d, 0x35, 0xd9, 0x05, 0xae, 0xc2,
        ];
        assert_eq!(open_cbc(&key, &start, &data).as_deref(), Some(&b"twenty bytes of text"[..]));
        assert_eq!(open_cbc(&key, &start, &data[..16]), None, "no padding");
        assert_eq!(open_cbc(&key, &start, &data[..17]), None);
        assert_eq!(open_cbc(&key, &start, &[]), None);
    }
}
