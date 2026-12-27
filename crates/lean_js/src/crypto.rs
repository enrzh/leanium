//! What `crypto.subtle` computes. Checks of algorithms, keys and their usages
//! are in `prelude_more.js`; here everything is bytes.

use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt};
use aes_gcm::aes::{Aes128, Aes192, Aes256};
use aes_gcm::AesGcm;
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::bindings::{throw_dom, Args, Ret, Scope, Natives};
use crate::web::byte_array;

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    macro_rules! add {
        ($($name:literal: $f:expr,)*) => {$(crate::bindings::add_native(s, natives, $name, $f);)*};
    }
    add! {
        "digest": js_digest,
        "hmac": js_hmac,
        "aesGcm": js_aes_gcm,
        "aes": js_aes,
        "pbkdf2": js_pbkdf2,
        "ecdsaVerify": js_ecdsa_verify,
    }
}

/// `hash` counts from SHA-1, SHA-256, SHA-384 to SHA-512.
fn digest(hash: u32, data: &[u8]) -> Option<Vec<u8>> {
    Some(match hash {
        0 => Sha1::digest(data).to_vec(),
        1 => Sha256::digest(data).to_vec(),
        2 => Sha384::digest(data).to_vec(),
        3 => Sha512::digest(data).to_vec(),
        _ => return None,
    })
}

fn hmac(hash: u32, key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    macro_rules! with {
        ($hash:ty) => {{
            let mut mac = <Hmac<$hash> as hmac::KeyInit>::new_from_slice(key).ok()?;
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }};
    }
    Some(match hash {
        0 => with!(Sha1),
        1 => with!(Sha256),
        2 => with!(Sha384),
        3 => with!(Sha512),
        _ => return None,
    })
}

/// AES-GCM with a tag of 16 bytes and an initialisation vector of 12 or 16.
/// `None` if the sizes do not fit or a message is not authentic.
fn aes_gcm(encrypt: bool, key: &[u8], iv: &[u8], msg: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    macro_rules! with {
        ($aes:ty, $nonce:ty) => {{
            let cipher = AesGcm::<$aes, $nonce>::new_from_slice(key).ok()?;
            let nonce = iv.try_into().ok()?;
            if encrypt {
                cipher.encrypt(nonce, Payload { msg, aad }).ok()
            } else {
                cipher.decrypt(nonce, Payload { msg, aad }).ok()
            }
        }};
    }
    match (key.len(), iv.len()) {
        (16, 12) => with!(Aes128, U12),
        (24, 12) => with!(Aes192, U12),
        (32, 12) => with!(Aes256, U12),
        (16, 16) => with!(Aes128, U16),
        (24, 16) => with!(Aes192, U16),
        (32, 16) => with!(Aes256, U16),
        _ => None,
    }
}

/// AES-CBC with PKCS#7 padding (`count` 0), or AES-CTR whose counter is the last `count` bits of
/// `iv`. `None` if the sizes or the padding do not fit, or a counter would come twice.
fn aes(encrypt: bool, key: &[u8], iv: &[u8], count: u32, data: &[u8]) -> Option<Vec<u8>> {
    macro_rules! with {
        ($aes:ty) => {{
            let cipher = <$aes>::new_from_slice(key).ok()?;
            let forth = |b: &mut [u8; 16]| cipher.encrypt_block(b.into());
            let back = |b: &mut [u8; 16]| cipher.decrypt_block(b.into());
            if count == 0 { cbc(encrypt, forth, back, iv, data) } else { ctr(forth, iv, count, data) }
        }};
    }
    match key.len() {
        16 => with!(Aes128),
        24 => with!(Aes192),
        32 => with!(Aes256),
        _ => None,
    }
}

fn cbc(encrypt: bool, forth: impl Fn(&mut [u8; 16]), back: impl Fn(&mut [u8; 16]), iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let mut last: [u8; 16] = iv.try_into().ok()?;
    let mut out = data.to_vec();
    if encrypt {
        let more = 16 - data.len() % 16;
        out.resize(data.len() + more, more as u8);
        for block in out.as_chunks_mut::<16>().0 {
            block.iter_mut().zip(last).for_each(|(b, l)| *b ^= l);
            forth(block);
            last = *block;
        }
        return Some(out);
    }
    if out.is_empty() || !out.len().is_multiple_of(16) {
        return None;
    }
    for block in out.as_chunks_mut::<16>().0 {
        let next = *block;
        back(block);
        block.iter_mut().zip(last).for_each(|(b, l)| *b ^= l);
        last = next;
    }
    let more = usize::from(*out.last()?);
    let end = out.len().checked_sub(more).filter(|_| (1..=16).contains(&more))?;
    if out.get(end..)?.iter().any(|b| usize::from(*b) != more) {
        return None;
    }
    out.truncate(end);
    Some(out)
}

fn ctr(forth: impl Fn(&mut [u8; 16]), iv: &[u8], count: u32, data: &[u8]) -> Option<Vec<u8>> {
    let start = u128::from_be_bytes(iv.try_into().ok()?);
    let mask = u128::MAX.checked_shr(128_u32.checked_sub(count)?)?;
    if data.len().div_ceil(16) as u128 > mask.saturating_add(1) {
        return None;
    }
    let mut out = data.to_vec();
    for (i, block) in out.chunks_mut(16).enumerate() {
        let mut key = (start & !mask | start.wrapping_add(i as u128) & mask).to_be_bytes();
        forth(&mut key);
        block.iter_mut().zip(key).for_each(|(b, k)| *b ^= k);
    }
    Some(out)
}

/// More rounds than this, over all blocks, are refused: nothing interrupts them.
const MOST_ROUNDS: u64 = 20_000_000;

/// PBKDF2 with HMAC (RFC 8018).
fn pbkdf2(hash: u32, password: &[u8], salt: &[u8], rounds: u32, len: usize) -> Option<Vec<u8>> {
    macro_rules! with {
        ($hash:ty) => {{
            let mac = <Hmac<$hash> as hmac::KeyInit>::new_from_slice(password).ok()?;
            let size = <$hash>::output_size();
            if rounds == 0 || (len.div_ceil(size) as u64).saturating_mul(rounds.into()) > MOST_ROUNDS {
                return None;
            }
            let mut out = Vec::new();
            for i in 1..=u32::try_from(len.div_ceil(size)).ok()? {
                let mut last = mac.clone().chain_update(salt).chain_update(i.to_be_bytes()).finalize().into_bytes();
                let mut all = last.clone();
                for _ in 1..rounds {
                    last = mac.clone().chain_update(&last).finalize().into_bytes();
                    all.iter_mut().zip(&last).for_each(|(a, b)| *a ^= b);
                }
                out.extend_from_slice(&all);
            }
            out.truncate(len);
            out
        }};
    }
    Some(match hash {
        0 => with!(Sha1),
        1 => with!(Sha256),
        2 => with!(Sha384),
        3 => with!(Sha512),
        _ => return None,
    })
}

/// Checks a signature `r || s` on P-256 (`curve` 0) or P-384 (1). `None` if
/// `point`, the public key in uncompressed form, is not on the curve.
fn ecdsa_verify(curve: u32, hash: u32, point: &[u8], sig: &[u8], data: &[u8]) -> Option<bool> {
    let hashed = digest(hash, data)?;
    macro_rules! with {
        ($curve:ident) => {{
            let key = $curve::ecdsa::VerifyingKey::from_sec1_bytes(point).ok()?;
            $curve::ecdsa::Signature::from_slice(sig)
                .is_ok_and(|sig| key.verify_prehash(&hashed, &sig).is_ok())
        }};
    }
    match curve {
        0 => Some(with!(p256)),
        1 => Some(with!(p384)),
        _ => None,
    }
}

// ----- for the prelude -----

fn number(scope: &mut v8::PinScope, args: &Args, i: i32) -> u32 {
    args.get(i).uint32_value(scope).unwrap_or(u32::MAX)
}

/// The bytes of a `Uint8Array`; the prelude passes nothing else.
fn bytes(args: &Args, i: i32) -> Vec<u8> {
    let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(args.get(i)) else {
        return Vec::new();
    };
    let mut bytes = vec![0; view.byte_length()];
    let copied = view.copy_contents(&mut bytes);
    bytes.truncate(copied);
    bytes
}

/// Returns the bytes, or `null` if there are none.
fn answer(scope: Scope, result: Option<Vec<u8>>, mut rv: Ret) {
    match result.map(|bytes| byte_array(scope, bytes)) {
        Some(Some(array)) => rv.set(array.into()),
        Some(None) => throw_dom(scope, "OperationError", "out of memory"),
        None => rv.set_null(),
    }
}

/// `digest(hash, data)`
fn js_digest(scope: Scope, args: Args, rv: Ret) {
    let result = digest(number(scope, &args, 0), &bytes(&args, 1));
    answer(scope, result, rv);
}

/// `hmac(hash, key, data)`
fn js_hmac(scope: Scope, args: Args, rv: Ret) {
    let result = hmac(number(scope, &args, 0), &bytes(&args, 1), &bytes(&args, 2));
    answer(scope, result, rv);
}

/// `aes(encrypt, key, iv, count, data)`
fn js_aes(scope: Scope, args: Args, rv: Ret) {
    let [key, iv, data] = [1, 2, 4].map(|i| bytes(&args, i));
    let result = aes(args.get(0).is_true(), &key, &iv, number(scope, &args, 3), &data);
    answer(scope, result, rv);
}

/// `pbkdf2(hash, password, salt, rounds, length)`
fn js_pbkdf2(scope: Scope, args: Args, rv: Ret) {
    let [hash, rounds, len] = [0, 3, 4].map(|i| number(scope, &args, i));
    let result = pbkdf2(hash, &bytes(&args, 1), &bytes(&args, 2), rounds, len as usize);
    answer(scope, result, rv);
}

/// `aesGcm(encrypt, key, iv, data, aad)`
fn js_aes_gcm(scope: Scope, args: Args, rv: Ret) {
    let [key, iv, data, aad] = [1, 2, 3, 4].map(|i| bytes(&args, i));
    let result = aes_gcm(args.get(0).is_true(), &key, &iv, &data, &aad);
    answer(scope, result, rv);
}

/// `ecdsaVerify(curve, hash, point, signature, data)`: `null` for a bad key.
fn js_ecdsa_verify(scope: Scope, args: Args, mut rv: Ret) {
    let (curve, hash) = (number(scope, &args, 0), number(scope, &args, 1));
    let [point, sig, data] = [2, 3, 4].map(|i| bytes(&args, i));
    match ecdsa_verify(curve, hash, &point, &sig, &data) {
        Some(valid) => rv.set_bool(valid),
        None => rv.set_null(),
    }
}
