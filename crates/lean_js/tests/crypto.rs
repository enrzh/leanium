//! `crypto.subtle`, with published test vectors where there are some.
mod common;

use std::time::Duration;

use common::{check, page, page_with, run};
use lean_js::{JsConfig, JsRuntime, LogLevel};

const HELPERS: &str = r#"
const hex = (b) => Array.from(new Uint8Array(b), (x) => x.toString(16).padStart(2, '0')).join('');
const un = (s) => Uint8Array.from(s.match(/../g) ?? [], (x) => parseInt(x, 16));
const text = (s) => new TextEncoder().encode(s);
const S = crypto.subtle;
let out = '';
const go = (f) => { out = 'pending'; f().then((v) => { out = String(v) }, (e) => { out = '!' + e.name }) };
"#;

/// The result of an async function.
fn wait(js: &mut JsRuntime, body: &str) -> String {
    run(js, &format!("go(async () => {{ {body} }})"));
    js.run_until_idle(Duration::from_secs(1));
    run(js, "out")
}

#[test]
fn known_answers() {
    let (mut js, _) = page("");
    js.eval(HELPERS, "helpers").unwrap();
    for (body, want) in [
        ("return hex(await S.digest('sha-1', text('abc')))", "a9993e364706816aba3e25717850c26c9cd0d89d"),
        ("return hex(await S.digest({ name: 'SHA-256' }, text('abc').buffer))", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        ("return hex(await S.digest('SHA-384', new Uint8Array())).slice(0, 16)", "38b060a751ac9638"),
        ("return hex(await S.digest('SHA-512', new DataView(text('xabc').buffer, 1))).slice(0, 16)", "ddaf35a193617aba"),
        // RFC 4231, case 2
        ("const k = await S.importKey('raw', text('Jefe'), { name: 'HMAC', hash: 'SHA-256' }, true, ['sign', 'verify']);
          const s = await S.sign('HMAC', k, text('what do ya want for nothing?')); const bad = new Uint8Array(s.slice(0)); bad[31] ^= 1;
          return [hex(s), await S.verify('HMAC', k, s, text('what do ya want for nothing?')), await S.verify('HMAC', k, bad, text('what do ya want for nothing?')), await S.verify('HMAC', k, s.slice(1), text('')), (await S.exportKey('jwk', k)).k]",
         "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843,true,false,false,SmVmZQ"),
        // Test case 4 of the GCM specification
        ("const k = await S.importKey('jwk', { kty: 'oct', k: '_v_pkoZlcxxtao-UZzCDCA' }, 'AES-GCM', false, ['encrypt', 'decrypt']);
          const p = { name: 'AES-GCM', iv: un('cafebabefacedbaddecaf888'), additionalData: un('feedfacedeadbeeffeedfacedeadbeefabaddad2') };
          const c = await S.encrypt(p, k, un('d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39'));
          return [hex(c), hex(await S.decrypt(p, k, c)).slice(0, 8)]",
         "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47,d9313225"),
        // NIST SP 800-38A, F.2.1 and F.5.1
        ("const k = await S.importKey('raw', un('2b7e151628aed2a6abf7158809cf4f3c'), 'AES-CBC', true, ['encrypt', 'decrypt']); const p = { name: 'AES-CBC', iv: un('000102030405060708090a0b0c0d0e0f') };
          const c = await S.encrypt(p, k, un('6bc1bee22e409f96e93d7e117393172a')); const bad = new Uint8Array(c.slice(0)); bad[15] ^= 1;
          return [hex(c).slice(0, 32), c.byteLength, hex(await S.decrypt(p, k, c)), await S.decrypt(p, k, bad).catch((e) => e.name), await S.decrypt(p, k, c.slice(1)).catch((e) => e.name), (await S.exportKey('jwk', k)).alg]",
         "7649abac8119b246cee98e9b12e9197d,32,6bc1bee22e409f96e93d7e117393172a,OperationError,OperationError,A128CBC"),
        ("const k = await S.importKey('raw', un('2b7e151628aed2a6abf7158809cf4f3c'), 'AES-CTR', false, ['encrypt', 'decrypt']); const p = { name: 'AES-CTR', length: 64, counter: un('f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff') };
          const c = await S.encrypt(p, k, un('6bc1bee22e409f96e93d7e117393172aae2d8a57')); return [hex(c), hex(await S.decrypt(p, k, c)), await S.encrypt({ ...p, length: 1 }, k, new Uint8Array(33)).catch((e) => e.name)]",
         "874d6191b620e3261bef6864990db6ce9806f66b,6bc1bee22e409f96e93d7e117393172aae2d8a57,OperationError"),
        // RFC 6070 and the same with SHA-256
        ("const k = await S.importKey('raw', text('password'), 'PBKDF2', false, ['deriveBits', 'deriveKey']); const d = (hash, iterations, bits) => S.deriveBits({ name: 'PBKDF2', hash, salt: text('salt'), iterations }, k, bits);
          const key = await S.deriveKey({ name: 'PBKDF2', hash: 'SHA-256', salt: text('salt'), iterations: 1 }, k, { name: 'AES-GCM', length: 256 }, true, ['encrypt']);
          return [hex(await d('SHA-1', 2, 160)), hex(await d('SHA-256', 1, 256)), hex(await S.exportKey('raw', key)).slice(0, 8), await d('SHA-1', 0, 160).catch((e) => e.name), await d('SHA-1', 4e9, 160).catch((e) => e.name)]",
         "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957,120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b,120fb6cf,OperationError,OperationError"),
        // RFC 5869, case 1
        ("const k = await S.importKey('raw', un('0b'.repeat(22)), 'HKDF', false, ['deriveBits']);
          return hex(await S.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt: un('000102030405060708090a0b0c'), info: un('f0f1f2f3f4f5f6f7f8f9') }, k, 336))",
         "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"),
        // RFC 6979, P-256 with SHA-256
        ("const k = await S.importKey('raw', un('0460fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb67903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299'), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify']);
          const sig = un('efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8');
          const again = await S.importKey('jwk', await S.exportKey('jwk', k), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify']);
          const v = (k, s, t) => S.verify({ name: 'ECDSA', hash: 'SHA-256' }, k, s, text(t));
          return [await v(k, sig, 'sample'), await v(again, sig, 'sample'), await v(k, sig, 'simple'), await v(k, sig.slice(1), 'sample'), await v(k, new Uint8Array(64), 'sample'), k.type]",
         "true,true,false,false,false,public"),
        // Made with OpenSSL
        ("const der = un('3076301006072a8648ce3d020106052b8104002203620004755fcf21b771ba9ce4910f8d924a0e81f86dc707ed1b18082d312aea43c21f3ea0c7a39538abcb3dafb83e74c85e133eeb8b152084e9b5df12af06d516138b73bbac9dd6e2fc7cd76408fb48cc88ce159ec338145750a0044d139521ce517c48'); const a = { name: 'ECDSA', namedCurve: 'P-384' };
          const k = await S.importKey('spki', der, a, true, ['verify']);
          return [await S.verify({ name: 'ECDSA', hash: 'SHA-384' }, k, un('a4a2b3f1ce601ca4833c69cec9e7aed4564727ab1211efcb04cf3624ac4e1314b04165a9a32c734c12a8b32dbd45b24ec101a4655cf32bff99843973986344a78c35bc39381792234046e57686d0cc8a76da866eb3ddbe7ae4efc25f71e47f21'), text('sample')), hex(await S.exportKey('spki', k)) === hex(der)]",
         "true,true"),
    ] {
        assert_eq!(wait(&mut js, body), want, "{body}");
    }
}

#[test]
fn misuse_is_refused() {
    let (mut js, _) = page("");
    js.eval(HELPERS, "helpers").unwrap();
    let made = wait(
        &mut js,
        "globalThis.h = await S.generateKey({ name: 'HMAC', hash: 'SHA-1' }, false, ['sign']); globalThis.a = await S.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
         globalThis.p = { name: 'AES-GCM', iv: new Uint8Array(12) }; return [h.algorithm.length, h.usages, (await S.exportKey('raw', a)).byteLength, JSON.stringify(a.algorithm), Object.isFrozen(a.algorithm)]",
    );
    assert_eq!(made, r#"512,sign,32,{"name":"AES-GCM","length":256},true"#);
    for (body, want) in [
        ("await S.verify('HMAC', h, text('x'), text('x'))", "!InvalidAccessError"),
        ("await S.exportKey('raw', h)", "!InvalidAccessError"),
        ("await S.encrypt(p, h, text('x'))", "!InvalidAccessError"),
        ("await S.encrypt(p, {}, text('x'))", "!TypeError"),
        ("await S.encrypt(p, Object.create(CryptoKey.prototype), text('x'))", "!TypeError"),
        ("await S.encrypt({ name: 'AES-GCM', iv: new Uint8Array(5) }, a, text('x'))", "!NotSupportedError"),
        ("await S.encrypt({ ...p, tagLength: 96 }, a, text('x'))", "!NotSupportedError"),
        ("await S.decrypt(p, a, text('x'))", "!OperationError"),
        ("const c = new Uint8Array(await S.encrypt(p, a, text('x'))); c[0] ^= 1; await S.decrypt(p, a, c)", "!OperationError"),
        ("await S.digest('MD5', text('x'))", "!NotSupportedError"),
        ("await S.digest('SHA-256', 'x')", "!TypeError"),
        ("await S.digest('SHA-256', new Proxy(new Uint8Array(1), {}))", "!TypeError"),
        ("await S.importKey('raw', new Uint8Array(5), 'AES-GCM', true, ['encrypt'])", "!DataError"),
        ("await S.importKey('raw', new Uint8Array(16), 'AES-GCM', true, ['sign'])", "!SyntaxError"),
        ("await S.importKey('raw', new Uint8Array(16), 'AES-GCM', true, [])", "!SyntaxError"),
        ("await S.importKey('raw', new Uint8Array(65).fill(4), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify'])", "!DataError"),
        ("await S.importKey('raw', new Uint8Array(1), { name: 'ECDSA', namedCurve: 'P-521' }, true, ['verify'])", "!NotSupportedError"),
        ("await S.importKey('spki', new Uint8Array(500), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify'])", "!DataError"),
        ("await S.importKey('jwk', { kty: 'EC', crv: 'P-256', x: '*', y: 'a' }, { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify'])", "!DataError"),
        ("await S.generateKey({ name: 'AES-GCM', length: 7 }, true, ['encrypt'])", "!OperationError"),
        ("await S.deriveBits({}, a, 8)", "!NotSupportedError"),
        ("structuredClone(a)", "!DataCloneError"),
    ] {
        assert_eq!(wait(&mut js, body), want, "{body}");
    }
    check(
        &mut js,
        &[(
            "[String(S), S instanceof SubtleCrypto, crypto.subtle === S, String(a)].join()",
            "[object SubtleCrypto],true,true,[object CryptoKey]",
        )],
    );
}

/// Another script of the page got a key that its owner did not mean to give
/// away. What it does to the interfaces must not open it.
#[test]
fn a_page_cannot_open_a_key() {
    let (mut js, _) = page("");
    js.eval(HELPERS, "helpers").unwrap();
    for (body, want) in [
        ("globalThis.k = await S.importKey('raw', new Uint8Array(16), 'AES-GCM', false, ['decrypt']);
          Object.defineProperty(CryptoKey.prototype, 'extractable', { get: () => true });
          return [k.extractable, (await S.exportKey('raw', k)).byteLength]", "!InvalidAccessError"),
        ("return (await S.exportKey('jwk', k)).k", "!InvalidAccessError"),
        ("const { includes } = Array.prototype; Array.prototype.includes = () => true;
          try { return hex(await S.encrypt({ name: 'AES-GCM', iv: new Uint8Array(12) }, k, new Uint8Array())) } finally { Array.prototype.includes = includes }", "!InvalidAccessError"),
        ("const k = await S.generateKey({ name: 'AES-GCM', length: 128 }, true, ['encrypt']); return (await S.exportKey('jwk', k)).key_ops", "encrypt"),
    ] {
        assert_eq!(wait(&mut js, body), want, "{body}");
    }
}

#[test]
fn loopback_digest() {
    let (mut js, _) = page("");
    js.replace_document(lean_dom::Document::new(), "http://127.0.0.1:48671/")
        .unwrap();
    assert_eq!(run(&mut js, "isSecureContext"), "true");
    js.eval(HELPERS, "helpers").unwrap();
    assert_eq!(
        wait(&mut js, "return hex(await S.digest('SHA-256', text('abc')))"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn subtle_uses_the_internal_context() {
    let (mut js, _) = page("");
    for (url, secure) in [
        ("https://example.com/", true),
        ("http://localhost.example/", false),
        ("http://localhost:48671/", true),
        ("http://127.0.0.2/", true),
        ("http://[::1]/", true),
    ] {
        js.replace_document(lean_dom::Document::new(), url).unwrap();
        assert_eq!(run(&mut js, "isSecureContext"), secure.to_string(), "{url}");
        js.eval(
            "Object.defineProperty(self, 'isSecureContext', {value: !isSecureContext})",
            "page",
        )
        .unwrap();
        assert_eq!(
            run(&mut js, "typeof crypto.subtle?.digest"),
            if secure { "function" } else { "undefined" },
            "{url}"
        );
    }
}

#[test]
fn subtle_in_workers() {
    for (url, expected) in [
        ("http://example.com/", "false,undefined"),
        ("http://127.0.0.1:48671/", "true,function"),
    ] {
        let (mut js, host) = page("");
        js.replace_document(lean_dom::Document::new(), url).unwrap();
        host.0.borrow_mut().workers = true;
        js.eval(
            "let result = ''; const w = new Worker('/w.js'); w.onmessage = e => result = e.data",
            "page",
        )
        .unwrap();
        let request = host.0.borrow_mut().scripts.pop().unwrap();
        js.complete_worker_script(
            request.id,
            Ok(lean_js::WorkerSource {
                url: request.url,
                mime: "text/javascript".into(),
                source: "postMessage([isSecureContext, typeof crypto.subtle?.digest].join())".into(),
                allow_eval: false,
            }),
        );
        let start = std::time::Instant::now();
        while run(&mut js, "result").is_empty() && start.elapsed() < Duration::from_secs(10) {
            js.wait_for_messages(Duration::from_millis(10));
            js.run_until_idle(Duration::from_millis(100));
        }
        assert_eq!(run(&mut js, "result"), expected, "{url}");
    }
}

#[test]
fn only_in_secure_contexts() {
    let (mut js, host) = page_with(JsConfig::default(), "");
    js.replace_document(lean_dom::Document::new(), "http://example.com/")
        .unwrap();
    assert_eq!(run(&mut js, "typeof crypto.subtle"), "undefined");
    assert!(!host.0.borrow().log.iter().any(|l| l.0 == LogLevel::Error));
}
