//! CTAP 2.0 ClientPIN, protocol one. No PIN setup, retries or token cache.
use super::{
    cbor::{b, Value::*},
    ctap::{call, Device},
    sha, Result, DENIED,
};
use aes::cipher::{block_padding::NoPadding, BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use ring::{
    agreement::{self, ECDH_P256},
    hmac,
    rand::SystemRandom,
};
use zeroize::Zeroizing;

fn encrypt(secret: &[u8], block: &mut [u8]) -> Result<()> {
    let n = block.len();
    cbc::Encryptor::<aes::Aes256>::new_from_slices(secret, &[0; 16])
        .map_err(|_| DENIED)?
        .encrypt_padded::<NoPadding>(block, n)
        .map_err(|_| DENIED)?;
    Ok(())
}

pub(super) fn auth(device: &mut dyn Device, hash: &[u8]) -> Result<Vec<u8>> {
    let response = call(device, 6, vec![(I(1), I(1)), (I(2), I(2))], 1024)?;
    let peer = response.at(1)?;
    if peer.at(1)? != &I(2) || peer.at(3)? != &I(-25) || peer.at(-1)? != &I(1) {
        return Err(DENIED);
    }
    let mut point = vec![4];
    for k in [-2, -3] {
        let v = peer.at(k)?.bytes()?;
        if v.len() != 32 {
            return Err(DENIED);
        }
        point.extend_from_slice(v);
    }
    let private = agreement::EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())
        .map_err(|_| DENIED)?;
    let public = private.compute_public_key().map_err(|_| DENIED)?;
    let data = public.as_ref();
    if data.len() != 65 {
        return Err(DENIED);
    }
    let own = M(vec![
        (I(1), I(2)),
        (I(3), I(-25)),
        (I(-1), I(1)),
        (I(-2), b(&data[1..33])),
        (I(-3), b(&data[33..])),
    ]);
    let peer = agreement::UnparsedPublicKey::new(&ECDH_P256, point);
    let secret =
        Zeroizing::new(agreement::agree_ephemeral(private, &peer, sha).map_err(|_| DENIED)?);
    let mut encrypted = {
        let input = device.pin()?;
        let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
        let pin = Zeroizing::new(nfc.normalize_iter(input.chars()).collect::<String>());
        if pin.chars().count() < 4 || pin.len() > 63 || pin.contains('\0') {
            return Err(DENIED);
        }
        Zeroizing::new(sha(pin.as_bytes()))
    };
    encrypt(&secret, &mut encrypted[..16])?;
    let reply = call(
        device,
        6,
        vec![
            (I(1), I(1)),
            (I(2), I(5)),
            (I(3), own),
            (I(6), b(&encrypted[..16])),
        ],
        1024,
    )?;
    let mut token = Zeroizing::new(reply.at(2)?.bytes()?.to_owned());
    if !matches!(token.len(), 16 | 32) {
        return Err(DENIED);
    }
    cbc::Decryptor::<aes::Aes256>::new_from_slices(&secret, &[0; 16])
        .map_err(|_| DENIED)?
        .decrypt_padded::<NoPadding>(&mut token)
        .map_err(|_| DENIED)?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &token);
    Ok(hmac::sign(&key, hash).as_ref()[..16].to_owned())
}

#[test]
fn aes256_zero_iv_first_block_fips197_c3() {
    let mut block = [
        0, 17, 34, 51, 68, 85, 102, 119, 136, 153, 170, 187, 204, 221, 238, 255,
    ];
    encrypt(&(0..32).collect::<Vec<u8>>(), &mut block).unwrap();
    assert_eq!(
        block,
        [
            0x8e, 0xa2, 0xb7, 0xca, 0x51, 0x67, 0x45, 0xbf, 0xea, 0xfc, 0x49, 0x90, 0x4b, 0x49,
            0x60, 0x89
        ]
    );
}

#[cfg(test)]
mod tests {
    use super::super::cbor::Value;
    use super::*;

    struct Peer(Option<agreement::EphemeralPrivateKey>);

    impl Device for Peer {
        fn pin(&mut self) -> Result<Zeroizing<String>> {
            Ok(Zeroizing::new("123e\u{301}".into()))
        }

        fn exchange(&mut self, data: &[u8]) -> Result<Vec<u8>> {
            let mut out = vec![0];
            if self.0.is_none() {
                // CTAP 2.0 authenticatorClientPIN, getKeyAgreement.
                assert_eq!(data, &[0x06, 0xa2, 0x01, 0x01, 0x02, 0x02]);
                let key =
                    agreement::EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())
                        .unwrap();
                let public = key.compute_public_key().unwrap();
                let p = public.as_ref();
                self.0 = Some(key);
                let cose = M(vec![
                    (I(1), I(2)),
                    (I(3), I(-25)),
                    (I(-1), I(1)),
                    (I(-2), b(&p[1..33])),
                    (I(-3), b(&p[33..])),
                ]);
                M(vec![(I(1), cose)]).encode(&mut out);
            } else {
                assert_eq!(data[0], 6);
                let request = Value::read(&mut &data[1..])?;
                assert_eq!(request.at(2)?, &I(5));
                let public = request.at(3)?;
                let point = [&[4u8][..], public.at(-2)?.bytes()?, public.at(-3)?.bytes()?].concat();
                let peer = agreement::UnparsedPublicKey::new(&ECDH_P256, point);
                let secret =
                    agreement::agree_ephemeral(self.0.take().unwrap(), &peer, sha).unwrap();
                let mut pin = request.at(6)?.bytes()?.to_owned();
                cbc::Decryptor::<aes::Aes256>::new_from_slices(&secret, &[0; 16])
                    .unwrap()
                    .decrypt_padded::<NoPadding>(&mut pin)
                    .unwrap();
                assert_eq!(pin, sha("123é".as_bytes())[..16]);
                let mut token = [0x0b; 32];
                encrypt(&secret, &mut token)?;
                M(vec![(I(2), b(&token))]).encode(&mut out);
            }
            Ok(out)
        }
    }

    #[test]
    fn webauthn_pin_token_is_bound_to_client_data() {
        let hash = sha(b"client data");
        let result = auth(&mut Peer(None), &hash).unwrap();
        let key = hmac::Key::new(hmac::HMAC_SHA256, &[0x0b; 32]);
        assert_eq!(result, hmac::sign(&key, &hash).as_ref()[..16]);
    }
}
