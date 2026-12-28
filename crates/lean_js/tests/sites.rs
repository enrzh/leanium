//! The smaller interfaces of `prelude_sites.js`.

mod common;

use std::time::Duration;

use common::{check, page, run, TestHost};
use lean_js::{JsConfig, JsRuntime};

/// What a script says at the end in `out`.
fn settled(js: &mut JsRuntime, source: &str) -> String {
    run(js, &format!("out = 'nothing'; (async () => {{ {source} }})().then((v) => {{ out = String(v) }}, (e) => {{ out = e.name }}); 0"));
    js.run_until_idle(Duration::from_secs(5));
    run(js, "out")
}

const PIPES: &str = "
    pump = async (stream, bytes, size = 1 << 20) => {
      const w = stream.writable.getWriter();
      const all = new Response(stream.readable).arrayBuffer();
      const done = (async () => { for (let i = 0; i < bytes.length; i += size) await w.write(bytes.slice(i, i + size)); await w.close(); })();
      const { 0: out } = await Promise.all([all, done]);
      return new Uint8Array(out);
    };
    text = '0123456789 abc,'.repeat(20000) + 'end'; bytes = new TextEncoder().encode(text); 0";

#[test]
fn streams_are_packed_and_unpacked() {
    let (mut js, _host) = page("");
    run(&mut js, PIPES);
    for format in ["gzip", "deflate", "deflate-raw"] {
        for size in [1 << 20, 777] {
            let source = format!(
                "const small = await pump(new CompressionStream('{format}'), bytes, {size});
                 const back = await pump(new DecompressionStream('{format}'), small, {size});
                 return [small.length < bytes.length / 20, new TextDecoder().decode(back) === text]"
            );
            assert_eq!(settled(&mut js, &source), "true,true", "{format} {size}");
        }
    }
    // Made by zlib, with codes of its own.
    let packed = "31,139,8,0,0,0,0,0,0,19,93,142,81,110,195,48,12,67,175,162,3,240,195,146,101,217,218,109,134,45,107,10,4,13,208,5,\
         232,142,63,234,183,63,166,109,145,212,219,183,227,56,101,127,63,33,159,114,156,143,219,246,148,107,251,187,228,117,191,118,249,58,191,183,\
         95,57,127,228,126,81,94,143,15,105,80,56,18,26,176,129,30,240,68,56,150,66,27,103,70,117,231,148,142,164,133,30,27,212,149,232,\
         230,244,51,77,159,59,117,57,134,37,198,12,4,125,65,157,124,79,254,47,206,147,190,140,234,101,80,27,27,84,89,165,213,169,198,114,\
         237,181,197,107,221,168,189,81,0,81,36,147,68,186,188,24,72,104,173,40,180,136,173,37,172,55,135,121,83,146,49,97,81,183,89,127,\
         171,166,73,95,175,68,103,127,65,147,188,179,175,251,210,127,106,81,231,236,59,1,0,0";
    let source = format!(
        "const all = new Uint8Array([{packed}]); const back = await pump(new DecompressionStream('gzip'), all, 5);
         return new TextDecoder().decode(back) === 'hello hello hello hello, a longer text with codes of its own: ' + Array.from({{ length: 60 }}, (_, i) => i * i).join()"
    );
    assert_eq!(settled(&mut js, &source), "true");
    let cut = "const small = await pump(new CompressionStream('gzip'), bytes); return pump(new DecompressionStream('gzip'), small.slice(0, -1))";
    assert_eq!(settled(&mut js, cut), "TypeError");
    let more = "const small = await pump(new CompressionStream('deflate'), bytes); return pump(new DecompressionStream('deflate'), new Uint8Array([...small, 0]))";
    assert_eq!(settled(&mut js, more), "TypeError");
    assert_eq!(settled(&mut js, "new CompressionStream('zip')"), "TypeError");
    assert_eq!(settled(&mut js, "return pump(new CompressionStream('gzip'), ['text'])"), "TypeError");
}

#[test]
fn cookies_by_their_store() {
    let (mut js, host) = page("");
    let source = "const heard = []; cookieStore.onchange = (e) => heard.push(e.changed.map((c) => c.name + c.value) + '-' + e.deleted.map((c) => c.name));
        await cookieStore.set('a', '1'); await cookieStore.set({ name: 'b', value: '2', sameSite: 'lax' });
        const one = (await cookieStore.get('a')).value + (await cookieStore.getAll()).length + document.cookie;
        await cookieStore.delete('a');
        const none = await cookieStore.get('a');
        await new Promise((f) => setTimeout(f, 0));
        return [one, none, ...heard].join('|')";
    assert_eq!(settled(&mut js, source), "12a=1; b=2||a1-|b2-|-a");
    for bad in ["cookieStore.set('a', 'x; Domain=y')", "cookieStore.set('a=b', 'c')", "cookieStore.get()"] {
        assert_eq!(settled(&mut js, &format!("await {bad}")), "TypeError", "{bad}");
    }
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn what_sites_ask_for_first() {
    let (mut js, host) = page("");
    assert_eq!(settled(&mut js, "const p = await navigator.permissions.query({ name: 'geolocation' }); return [p.state, p.name, p instanceof PermissionStatus]"), "prompt,geolocation,true");
    assert_eq!(settled(&mut js, "return navigator.permissions.query({ name: 'nonsense' })"), "TypeError");
    assert_eq!(settled(&mut js, "return document.hasStorageAccess()"), "true");
    assert_eq!(settled(&mut js, "return screen.orientation.lock('portrait')"), "NotSupportedError");
    check(
        &mut js,
        &[
            ("[HTMLScriptElement.supports('module'), HTMLScriptElement.supports('importmap'), HTMLScriptElement.supports('speculationrules')].join()", "true,true,false"),
            ("[locationbar.visible, toolbar instanceof BarProp, clientInformation === navigator].join()", "true,true,true"),
            ("q = DOMQuad.fromRect({ x: 1, y: 2, width: 3, height: 4 }); b = q.getBounds(); [q.p3.x, q.p3.y, b.x, b.width, b.bottom].join()", "4,6,1,3,6"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn matrices_turn_in_space() {
    let (mut js, host) = page("");
    check(
        &mut js,
        &[
            ("r = (m) => Array.from(m.toFloat64Array(), (v) => Math.round(v * 100) / 100 + 0).join(); r(new DOMMatrix('rotateX(90deg)'))", "1,0,0,0,0,0,1,0,0,-1,0,0,0,0,0,1"),
            ("r(new WebKitCSSMatrix('rotateY(0.25turn)'))", "0,0,-1,0,0,1,0,0,1,0,0,0,0,0,0,1"),
            ("r(new DOMMatrix().rotate(10, 20, 30)) === r(new DOMMatrix('rotateZ(30deg) rotateY(20deg) rotateX(10deg)'))", "true"),
            ("r(DOMMatrix.fromMatrix(new DOMMatrix('rotateX(30deg)').toJSON())) === r(new DOMMatrix('rotateX(30deg)'))", "true"),
            ("String(new DOMMatrix([1, 0, 0, 1, 5, 0]).preMultiplySelf(new DOMMatrix().scale(2)))", "matrix(2, 0, 0, 2, 10, 0)"),
            ("[new DOMMatrix().rotate(30).is2D, new DOMMatrix('perspective(100px)').m34, new DOMMatrix().rotateAxisAngleSelf(1, 0, 0, 5).is2D].join()", "true,-0.01,false"),
            ("try { new DOMMatrix('foo(1)') } catch (e) { e.name }", "SyntaxError"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn this_machine_is_as_good_as_https() {
    for (url, secure) in [
        ("http://localhost:8080/", "true"),
        ("http://app.localhost/", "true"),
        ("http://127.0.0.1:3000/x", "true"),
        ("http://[::1]/", "true"),
        ("http://localhost.example.com/", "false"),
        ("http://127.0.0.1.example.com/", "false"),
        ("http://example.com/", "false"),
        ("https://example.com/", "true"),
        ("https://abc.extension.invalid/", "true"),
    ] {
        let doc = lean_dom::parse_html(b"<!doctype html>", None);
        let mut js = JsRuntime::new(JsConfig::default(), Box::new(TestHost::default()), doc, url).unwrap();
        assert_eq!(run(&mut js, "isSecureContext"), secure, "{url}");
    }
}

#[test]
fn own_unforgeable_properties() {
    let (mut js, _) = page("");
    let result = run(&mut js, r#"
        const fixed = (o,k) => {
          const d = Object.getOwnPropertyDescriptor(o,k);
          return d && !d.configurable && d.enumerable && !Reflect.deleteProperty(o,k);
        };
        const keys = 'href protocol host hostname port pathname search hash origin assign replace reload ancestorOrigins toString'.split(' ');
        const copied = {...location};
        [keys.every(k => fixed(location,k) && Object.hasOwn(copied,k)), copied.pathname,
         [Symbol.toPrimitive,'valueOf'].every(k => {
           const d = Object.getOwnPropertyDescriptor(location,k);
           return d && !d.configurable && !d.enumerable && !d.writable;
         }), String(location) === location.href, location.valueOf() === location,
         ['window','document','location','top'].every(k => fixed(window,k)),
         fixed(document,'location'), fixed(new Event('x'),'isTrusted'),
         Reflect.set(location,'assign',null), Reflect.set(new Event('x'),'isTrusted',true)].join()
    "#);
    assert_eq!(result, "true,/a/b,true,true,true,true,true,true,false,false");
}

#[test]
fn webauthn_has_only_a_roaming_authenticator() {
    let (mut js, _) = page("");
    assert_eq!(settled(&mut js, "const c = navigator.credentials;
        return [c === navigator.credentials, c instanceof CredentialsContainer, typeof Credential,
                typeof PublicKeyCredential, (await c.get()) === null, (await c.preventSilentAccess()) === undefined]"),
        "true,true,function,function,true,true");
    assert_eq!(settled(&mut js, "return [await PublicKeyCredential.isConditionalMediationAvailable(), await PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable()]"), "false,false");
    assert_eq!(settled(&mut js, "return navigator.credentials.get({publicKey:{}})"), "TypeError");
    assert_eq!(settled(&mut js, "return PublicKeyCredential.parseRequestOptionsFromJSON({challenge:'+'})"), "EncodingError");
    for call in ["get({identity:{}})", "store({})"] {
        assert_eq!(settled(&mut js, &format!("return navigator.credentials.{call}")), "NotSupportedError");
    }
    js.replace_document(lean_dom::Document::new(), "http://example.com/").unwrap();
    assert_eq!(run(&mut js, "['credentials' in navigator, typeof Credential, typeof CredentialsContainer, typeof PublicKeyCredential].join()"), "false,undefined,undefined,undefined");
}

#[test]
fn reporting_parsing_and_fullscreen_names() {
    let (mut js, _) = page("<div></div>");
    let result = run(&mut js, r#"
        const observer = new ReportingObserver(() => {}, {types:['deprecation','intervention'], buffered:true});
        observer.observe(); observer.disconnect();
        const doc = Document.parseHTMLUnsafe('<p>a</p>');
        const e = doc.querySelector('p');
        e.setHTMLUnsafe('<b>b</b>');
        [observer.takeRecords().length, e.firstChild.localName, e.textContent, doc.location === null,
         document.webkitFullscreenEnabled === document.fullscreenEnabled,
         document.webkitFullscreenElement === null, document.webkitCurrentFullScreenElement === null,
         document.webkitIsFullScreen, typeof e.webkitRequestFullscreen, typeof e.webkitRequestFullScreen,
         typeof document.webkitExitFullscreen, typeof document.webkitCancelFullScreen].join()
    "#);
    assert_eq!(result, "0,b,b,true,true,true,true,false,function,function,function,function");
}
