//! What needs a word of the user, or that he has just done something: the clipboard, and
//! notifications.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::check;
use lean_js::{
    FrameId, FrameInit, JsConfig, JsHost, JsRuntime, LogLevel, MouseFields, Permission, PermissionAsk, PointerAction, PointerFields, PointerInput,
};

/// Passes on what a page asks for.
#[derive(Clone)]
struct Host(Permission, Rc<RefCell<Vec<(u32, PermissionAsk)>>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn notifications(&mut self) -> Permission {
        self.0
    }
    fn ask_permission(&mut self, number: u32, ask: PermissionAsk) -> bool {
        self.1.borrow_mut().push((number, ask));
        true
    }
}

fn runtime(now: Permission) -> (JsRuntime, Host) {
    let host = Host(now, Rc::default());
    let doc = lean_dom::parse_html(b"<button id=b>x</button><iframe></iframe>", None);
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://example.com/").unwrap();
    (js, host)
}

fn node(js: &JsRuntime, tag: &str) -> lean_dom::NodeId {
    js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some(tag)).unwrap())
}

fn click(js: &mut JsRuntime) {
    let target = Some(node(js, "button"));
    for (action, buttons) in [(PointerAction::Down, 1), (PointerAction::Up, 0)] {
        js.pointer(&PointerInput { action, target, mouse: MouseFields { buttons, ..MouseFields::default() }, pointer: PointerFields::default() });
    }
}

fn eval(js: &mut JsRuntime, source: &str) {
    js.eval(source, "t.js").unwrap();
    js.run_until_idle(Duration::from_millis(50));
}

const READ: &str = "said = []; read = () => { navigator.clipboard.readText().then((t) => said.push(t), (e) => said.push(e.name)) }; read()";

#[test]
fn the_clipboard_is_read_once_for_each_click() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(&mut js, READ);
    check(&mut js, &[("said.join()", "NotAllowedError")]);
    assert!(host.1.borrow().is_empty());
    click(&mut js);
    eval(&mut js, "read(); read()");
    let asked = std::mem::take(&mut *host.1.borrow_mut());
    assert!(matches!(asked[..], [(_, PermissionAsk::ReadClipboard)]));
    check(&mut js, &[("said.join()", "NotAllowedError,NotAllowedError")]);
    js.permission_answered(asked[0].0, Some("text"));
    // A second answer, and one that nobody waits for.
    js.permission_answered(asked[0].0, Some("more"));
    js.permission_answered(99, None);
    check(&mut js, &[("said.join()", "NotAllowedError,NotAllowedError,text")]);
    click(&mut js);
    eval(&mut js, "read()");
    let number = host.1.borrow()[0].0;
    js.permission_answered(number, None);
    check(&mut js, &[("said.at(-1)", "NotAllowedError")]);
}

#[test]
fn text_is_put_on_the_clipboard_after_a_click() {
    let (mut js, host) = runtime(Permission::Denied);
    let write = "said = []; c = navigator.clipboard; say = (p) => p.then((v) => said.push(`${v}`), (e) => said.push(e.name)); say(c.writeText('early'))";
    eval(&mut js, write);
    check(&mut js, &[("said.join()", "NotAllowedError")]);
    assert!(host.1.borrow().is_empty());
    click(&mut js);
    eval(
        &mut js,
        "said = []; say(c.writeText('a')); say(c.write([new ClipboardItem({ 'text/plain': Promise.resolve('b') })]));
         say(c.write([new ClipboardItem({ 'text/xml': 'c' })])); say(c.writeText())",
    );
    let asked = std::mem::take(&mut *host.1.borrow_mut());
    let texts: Vec<_> = asked.iter().map(|(_, what)| what.clone()).collect();
    assert_eq!(texts, ["a", "b"].map(|t| PermissionAsk::WriteClipboard(t.into())));
    check(&mut js, &[("said.sort().join()", "NotAllowedError,TypeError")]);
    js.permission_answered(asked[0].0, Some(""));
    js.permission_answered(asked[1].0, None);
    check(&mut js, &[("said.slice(2).join()", "undefined,NotAllowedError")]);
    // The click is good for something else yet.
    eval(&mut js, READ);
    assert!(matches!(host.1.borrow()[..], [(_, PermissionAsk::ReadClipboard)]));
}

#[test]
fn an_element_holds_the_pointer() {
    let (mut js, host) = runtime(Permission::Denied);
    let begin = "said = []; b = document.getElementById('b'); hold = () => b.requestPointerLock().then(() => said.push('held'), (e) => said.push(e.name));
        for (const t of ['change', 'error']) document[`onpointerlock${t}`] = () => said.push(t + (document.pointerLockElement?.id ?? '')); hold()";
    eval(&mut js, begin);
    check(&mut js, &[("said.sort().join()", "NotAllowedError,error")]);
    assert!(host.1.borrow().is_empty());
    click(&mut js);
    eval(&mut js, "said = []; hold()");
    let (number, what) = host.1.borrow_mut().remove(0);
    assert_eq!(what, PermissionAsk::Pointer(Some(node(&js, "button"))));
    check(&mut js, &[("said.join() + document.pointerLockElement", "null")]);
    js.permission_answered(number, Some(lean_js::POINTER_HELD));
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("said.sort().join()", "changeb,held"), ("document.pointerLockElement === b", "true")]);
    // The user has enough of it.
    js.permission_answered(number, None);
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("said.at(-1)", "change"), ("document.pointerLockElement", "null")]);
    // Script has, and the click still counts for something else.
    click(&mut js);
    eval(&mut js, "said = []; hold()");
    let number = host.1.borrow_mut().remove(0).0;
    js.permission_answered(number, Some(lean_js::POINTER_HELD));
    eval(&mut js, "document.exitPointerLock(); document.exitPointerLock()");
    assert_eq!(std::mem::take(&mut *host.1.borrow_mut()), [(number, PermissionAsk::Pointer(None))]);
    js.permission_answered(number, None);
    check(&mut js, &[("said.sort().join()", "change,change,held"), ("document.pointerLockElement", "null")]);
    eval(&mut js, "said = []; document.createElement('p').requestPointerLock().catch((e) => said.push(e.name)); b.requestPointerLock({ unadjustedMovement: true }).catch((e) => said.push(e.name))");
    check(&mut js, &[("said.filter((s) => s !== 'error').join()", "WrongDocumentError,NotSupportedError")]);
}

#[test]
fn something_is_handed_to_another_program() {
    let (mut js, host) = runtime(Permission::Denied);
    let begin = "said = []; share = (d) => navigator.share(d).then(() => said.push('done'), (e) => said.push(e.name)); share({ title: 'a' }); share({}); share({ url: 'mailto:x' })";
    eval(&mut js, begin);
    check(&mut js, &[
        ("said.sort().join()", "InvalidStateError,InvalidStateError,NotAllowedError"),
        ("[{}, undefined, { url: '/x' }, { text: '' }, { url: 'file:///x' }, { files: [1] }].map((d) => navigator.canShare(d)).join()", "false,false,true,true,false,false"),
    ]);
    for (answer, name) in [(Some("+"), "done"), (Some("-"), "AbortError"), (None, "NotAllowedError")] {
        click(&mut js);
        eval(&mut js, "said = []; share({ title: 'a\\nb', text: 'c\\nd', url: 'x?y' })");
        let (number, what) = host.1.borrow_mut().remove(0);
        assert_eq!(what, PermissionAsk::Share("a b\nhttps://example.com/x?y\nc\nd".into()));
        js.permission_answered(number, answer);
        check(&mut js, &[("said.join()", name)]);
    }
}

#[test]
fn a_frame_asks_for_the_screen_and_the_place() {
    let (mut js, host) = runtime(Permission::Granted);
    let doc = lean_dom::parse_html(b"<p>x", None);
    let init = FrameInit::new(Box::new(host.clone()), doc, "https://example.com/inner");
    let at = node(&js, "iframe");
    let id = js.create_frame(FrameId::MAIN, at, init).unwrap();
    click(&mut js);
    js.in_frame(id, |js| {
        js.eval(READ, "t.js").unwrap();
        js.eval("n = new Notification('x'); n.onshow = n.onerror = (e) => said.push(e.type)", "t.js").unwrap();
    })
    .unwrap();
    js.run_until_idle(Duration::from_millis(50));
    js.in_frame(id, |js| check(js, &[("said.sort().join()", "NotAllowedError,error"), ("Notification.permission", "denied")])).unwrap();
    assert!(host.1.borrow().is_empty());
    js.in_frame(id, |js| {
        js.eval("said = []; navigator.wakeLock.request().then((l) => said.push(l.type));
            navigator.geolocation.getCurrentPosition((p) => said.push(p.coords.latitude))", "t.js").unwrap();
    })
    .unwrap();
    js.run_until_idle(Duration::from_millis(50));
    let asked = std::mem::take(&mut *host.1.borrow_mut());
    let [(_, PermissionAsk::StayAwake(true)), (place, PermissionAsk::Place)] = asked[..] else { panic!("{asked:?}") };
    js.in_frame(id, |js| js.permission_answered(place, Some("1.5 -2.5 10 - - - - 1000"))).unwrap();
    js.run_until_idle(Duration::from_millis(50));
    js.in_frame(id, |js| check(js, &[("said.join()", "screen,1.5")])).unwrap();
    js.in_frame(id, |js| {
        js.eval("navigator.credentials.get({publicKey:{challenge:new Uint8Array([1])}}).catch(e=>said.push(e.name))", "t.js").unwrap();
    }).unwrap();
    let (number, ask) = host.1.borrow_mut().remove(0);
    assert!(matches!(ask, PermissionAsk::SecurityKey { create: false, options: Some(_), .. }));
    js.in_frame(id, |js| js.permission_answered(number, None)).unwrap();
    js.run_until_idle(Duration::from_millis(50));
    js.in_frame(id, |js| check(js, &[("said.at(-1)", "NotAllowedError")])).unwrap();
}

#[test]
fn notifications_go_by_the_answer() {
    let (mut js, host) = runtime(Permission::Ask);
    let ask = "said = []; Notification.requestPermission((p) => said.push(p)).then((p) => said.push(p))";
    let show = "n = new Notification('title', { body: 'text' }); n.onshow = n.onerror = (e) => said.push(e.type)";
    eval(&mut js, ask);
    check(&mut js, &[("said.join()", "default,default"), ("Notification.permission", "default")]);
    eval(&mut js, show);
    check(&mut js, &[("said.at(-1)", "error")]);
    assert!(host.1.borrow().is_empty());
    click(&mut js);
    eval(&mut js, ask);
    let number = host.1.borrow_mut().remove(0).0;
    js.permission_answered(number, Some("granted"));
    check(&mut js, &[("said.join()", "granted,granted"), ("Notification.permission", "granted")]);
    eval(&mut js, show);
    let (number, what) = host.1.borrow_mut().remove(0);
    assert_eq!(what, PermissionAsk::Notify { title: "title".into(), body: "text".into() });
    js.permission_answered(number, Some(""));
    check(&mut js, &[("said.at(-1)", "show")]);
}

#[test]
fn what_needs_no_click() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(&mut js, "said = []; navigator.wakeLock.request().then((l) => { lock = l; l.onrelease = () => said.push(`over ${l.released}`); said.push(l.released) });
        place = (o) => navigator.geolocation.getCurrentPosition((p) => said.push(`${p.coords.longitude} ${p.coords.altitude} ${p.timestamp}`), (e) => said.push(e.code), o); place()");
    let asked = std::mem::take(&mut *host.1.borrow_mut());
    let [(first, PermissionAsk::StayAwake(true)), (second, PermissionAsk::Place)] = asked[..] else { panic!("{asked:?}") };
    js.permission_answered(second, Some("1.5 -2.5 10 - - - - 1000"));
    js.permission_answered(first, None);
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("said.join()", "false,-2.5 null 1000,over true")]);
    eval(&mut js, "said = []; place(); place(); place({ timeout: 0 })");
    let numbers: Vec<u32> = host.1.borrow().iter().map(|a| a.0).collect();
    js.permission_answered(numbers[0], None);
    js.permission_answered(numbers[1], Some(""));
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("said.sort().join()", "1,2,3")]);
}

#[test]
fn a_film_for_the_small_window() {
    let (mut js, host) = runtime(Permission::Denied);
    click(&mut js);
    eval(&mut js, "said = []; v = document.createElement('video'); v.requestPictureInPicture().catch((e) => said.push(e.name)); document.exitPictureInPicture().catch((e) => said.push(e.name))");
    js.run_until_idle(Duration::from_millis(50));
    // Nothing is loaded, so nobody is asked.
    check(&mut js, &[
        ("said.join()", "InvalidStateError,InvalidStateError"),
        ("document.pictureInPictureElement", "null"),
        ("document.pictureInPictureEnabled", "true"),
        ("v.disablePictureInPicture = true, v.hasAttribute('disablepictureinpicture')", "true"),
        ("v.onenterpictureinpicture", "null"),
    ]);
    assert!(host.1.borrow().is_empty());
}

#[test]
fn rich_clipboard_uses_one_activation_and_one_grant() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(
        &mut js,
        "c = navigator.clipboard; result = ''; read = () => c.read().then(async ([item]) => {
        result = [item.types.join(), await (await item.getType('text/html')).text(),
                  (await (await item.getType('image/png')).bytes()).join()].join('|');
    }, e => result = e.name); read()",
    );
    check(&mut js, &[
        ("result", "NotAllowedError"),
        ("['text/plain','text/html','image/png','image/jpeg'].map(ClipboardItem.supports).join()", "true,true,true,false"),
    ]);
    assert!(host.1.borrow().is_empty());
    click(&mut js);
    eval(&mut js, "result = ''; c.write([new ClipboardItem({
        'text/plain': Promise.resolve('Hi'), 'text/html': Promise.resolve(new Blob(['<b>Hi</b>'], {type:'text/html'})),
        'image/png': Promise.resolve(new Blob([new Uint8Array([0,255])], {type:'image/png'}))
    })]).then(() => result = 'written', e => result = e.name)");
    let (id, ask) = host.1.borrow_mut().remove(0);
    let data = "SGk=\nPGI+SGk8L2I+\nAP8=";
    assert_eq!(ask, PermissionAsk::WriteRich(data.into()));
    js.permission_answered(id, Some(""));
    check(&mut js, &[("result", "written")]);
    eval(&mut js, "read(); read()");
    let (id, ask) = host.1.borrow_mut().remove(0);
    assert_eq!(ask, PermissionAsk::ReadRich);
    assert!(host.1.borrow().is_empty());
    check(&mut js, &[("result", "NotAllowedError")]);
    js.permission_answered(id, Some(data));
    eval(&mut js, "0");
    check(
        &mut js,
        &[("result", "text/plain,text/html,image/png|<b>Hi</b>|0,255")],
    );
}

#[test]
fn notification_failure_after_site_permission_reports_only_error() {
    let (mut js, host) = runtime(Permission::Granted);
    eval(
        &mut js,
        "said=[]; n=new Notification('x'); n.onshow=n.onerror=e=>said.push(e.type)",
    );
    let id = host.1.borrow()[0].0;
    check(&mut js, &[("said.length", "0")]);
    js.permission_answered(id, None);
    js.permission_answered(id, Some("\x01notice"));
    check(&mut js, &[("said.join()", "error")]);
}

#[test]
fn closing_a_pending_notification_suppresses_late_delivery() {
    let (mut js, host) = runtime(Permission::Granted);
    eval(
        &mut js,
        "said=[]; n=new Notification('x'); n.onshow=n.onerror=e=>said.push(e.type); n.close()",
    );
    let id = host.1.borrow()[0].0;
    assert_eq!(host.1.borrow()[1], (id, PermissionAsk::CloseNotice));
    js.permission_answered(id, Some("\x01notice"));
    check(&mut js, &[("said.length", "0")]);
}

#[test]
fn notification_clicks_reach_only_the_open_notification_once() {
    let (mut js, host) = runtime(Permission::Granted);
    eval(&mut js, "said = []; a = new Notification('a'); b = new Notification('b'); a.onclick = b.onclick = e => said.push(e.target.title)");
    let a = host.1.borrow()[0].0;
    let b = host.1.borrow()[1].0;
    for id in [a, b] {
        js.permission_answered(id, Some("\x01notice"));
    }
    eval(&mut js, "a.close(); a.close()");
    assert_eq!(host.1.borrow()[2..], [(a, PermissionAsk::CloseNotice)]);
    for id in [a, b, b] {
        js.permission_answered(id, Some("\x01click"));
    }
    check(&mut js, &[("said.join()", "b")]);
}

#[test]
fn webauthn_without_activation_response_and_abort() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(&mut js, "p = PublicKeyCredential.parseRequestOptionsFromJSON({challenge:'AP8',allowCredentials:[{type:'public-key',id:'AQ'}]});
        ask = (signal) => navigator.credentials.get({publicKey:p,signal}).then(v=>out=v,e=>out=e.name); ask()");
    eval(&mut js, "leaks=[]; for (const C of [PublicKeyCredential,AuthenticatorAssertionResponse]) {
        Object.setPrototypeOf(C,new Proxy(Object.getPrototypeOf(C),{construct(t,args,n){leaks.push(args[0]);return Reflect.construct(t,args,n)}})) }");
    let (number, what) = host.1.borrow_mut().remove(0);
    assert!(matches!(what, PermissionAsk::SecurityKey { create: false, options: Some(s), .. } if s.contains("AP8") && !s.contains("origin")));
    js.permission_answered(number, Some(r#"{"id":"AQ","signature":"Ag","client":"Aw","auth":"BA","user":null}"#));
    check(&mut js, &[("[out instanceof Credential,out instanceof PublicKeyCredential,out.response instanceof AuthenticatorAssertionResponse,out.toJSON().response.signature,out.response.userHandle===null].join()", "true,true,true,Ag,true")]);
    check(&mut js, &[("leaks.length===2 && leaks.every(k=>{try{new CredentialsContainer(k);return false}catch{return true}})", "true")]);
    eval(&mut js, "controller = new AbortController(); controller.signal.addEventListener('abort',e=>e.stopImmediatePropagation()); ask(controller.signal); controller.abort()");
    check(&mut js, &[("out", "AbortError")]);
    let asked = host.1.borrow();
    assert!(matches!(&asked[..], [(a, PermissionAsk::SecurityKey { options: Some(_), .. }), (b, PermissionAsk::SecurityKey { options: None, .. })] if a == b));
}

#[test]
fn webauthn_creation_json_and_timeout() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(&mut js, r#"pk = PublicKeyCredential.parseCreationOptionsFromJSON({
        challenge:'AP8',rp:{name:'Example'},user:{id:'AQ',name:'user',displayName:'User'},
        pubKeyCredParams:[{type:'future',alg:1},{type:'public-key',alg:-7}],extensions:{credProps:true},
        authenticatorSelection:{residentKey:'future',userVerification:'future',authenticatorAttachment:'future'},
        excludeCredentials:[{type:'public-key',id:'Ag'}]});
        navigator.credentials.create({publicKey:pk}).then(v=>out=v,e=>out=e.name)"#);
    let (number, what) = host.1.borrow_mut().remove(0);
    assert!(matches!(what, PermissionAsk::SecurityKey { create: true, options: Some(s), .. } if s.contains(r#""ids":["Ag"]"#) && s.contains(r#""algorithms":[-7]"#) && s.contains(r#""uv":"preferred""#) && s.contains(r#""rk":"discouraged""#)));
    js.permission_answered(number, Some(r#"{"id":"AQ","auth":"Ag","object":"Aw","client":"BA","rk":true,"alg":-7}"#));
    check(&mut js, &[("[out.response instanceof AuthenticatorAttestationResponse,out.response.getTransports(),out.getClientExtensionResults().credProps.rk,JSON.parse(JSON.stringify(out)).response.attestationObject].join()", "true,usb,true,Aw")]);
    eval(&mut js, "pk.extensions={credentialProtectionPolicy:'userVerificationRequired',enforceCredentialProtectionPolicy:true};
        navigator.credentials.create({publicKey:pk}).catch(e=>out=e.name)");
    check(&mut js, &[("out", "NotSupportedError")]);
    assert!(host.1.borrow().is_empty());
    eval(&mut js, "navigator.credentials.get({publicKey:{challenge:pk.challenge,timeout:1}}).catch(e=>out=e.name)");
    js.run_timers_at(js.now() + 100.0, Duration::from_millis(50));
    check(&mut js, &[("out", "NotAllowedError")]);
    assert!(matches!(host.1.borrow().last(), Some((_, PermissionAsk::SecurityKey { options: None, .. }))));
}

#[test]
fn webauthn_credential_id_boundary() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(&mut js, "ask = n => navigator.credentials.get({publicKey:{challenge:new Uint8Array([1]),
        allowCredentials:[{type:'public-key',id:new Uint8Array(n)}]}}).catch(e=>out=e.name); ask(1024)");
    check(&mut js, &[("out", "TypeError")]);
    assert!(host.1.borrow().is_empty());
    eval(&mut js, "ask(1023)");
    let (number, ask) = host.1.borrow_mut().remove(0);
    assert!(matches!(ask, PermissionAsk::SecurityKey { options: Some(_), .. }));
    js.permission_answered(number, None);
}

#[test]
fn webauthn_passkey_platform_selection_and_native_response() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(&mut js, r#"pk = PublicKeyCredential.parseCreationOptionsFromJSON({
        challenge:'AP8',rp:{name:'Example'},user:{id:'AQ',name:'user',displayName:'User'},
        pubKeyCredParams:[{type:'public-key',alg:-7}],
        authenticatorSelection:{authenticatorAttachment:'platform',userVerification:'required'},
        excludeCredentials:[{type:'public-key',id:'Ag'}]});
        navigator.credentials.create({publicKey:pk}).then(v=>out=v,e=>out=e.name)"#);
    let (number, what) = host.1.borrow_mut().pop().expect("platform request reaches browser");
    assert!(matches!(what, PermissionAsk::SecurityKey { create: true, options: Some(s), .. }
        if s.contains(r#""attachment":"platform""#) && s.contains(r#""ids":["Ag"]"#) && s.contains(r#""uv":"required""#)));
    js.permission_answered(number, Some(r#"{"id":"AQ","auth":"Ag","object":"Aw","client":"BA","alg":-7,"attachment":"platform","transports":["internal","hybrid"]}"#));
    check(&mut js, &[("[out.authenticatorAttachment,out.response.getTransports(),out.toJSON().authenticatorAttachment,out.toJSON().response.transports].join()", "platform,internal,hybrid,platform,internal,hybrid")]);
    eval(&mut js, "navigator.credentials.get({publicKey:{challenge:pk.challenge}}).then(v=>out=v)");
    let (number, _) = host.1.borrow_mut().pop().unwrap();
    js.permission_answered(number, Some(r#"{"id":"AQ","auth":"Ag","signature":"Aw","client":"BA","attachment":"platform"}"#));
    check(&mut js, &[("out.authenticatorAttachment", "platform")]);
}

#[test]
fn webauthn_passkey_capabilities_and_cancel_are_separate() {
    let (mut js, host) = runtime(Permission::Denied);
    eval(&mut js, "PublicKeyCredential.getClientCapabilities().then(c=>out=[c.hybridTransport,c.passkeyPlatformAuthenticator,c.userVerifyingPlatformAuthenticator].join())");
    let (id, what) = host.1.borrow_mut().pop().unwrap();
    assert!(matches!(what, PermissionAsk::SecurityKey { create: false, options: Some(s), .. } if s == "passkey-capabilities"));
    js.permission_answered(id, Some("authorized"));
    check(&mut js, &[("out", "true,true,false")]);
    eval(&mut js, "PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable().then(v=>out=v)");
    let (id, _) = host.1.borrow_mut().pop().unwrap();
    js.permission_answered(id, None);
    check(&mut js, &[("out", "false")]);
    eval(&mut js, "navigator.credentials.get({publicKey:{challenge:new Uint8Array([1]),allowCredentials:[{type:'public-key',id:new Uint8Array([2]),transports:['internal']}]}}).catch(e=>out=e.name)");
    let (id, what) = host.1.borrow_mut().pop().unwrap();
    assert!(matches!(what, PermissionAsk::SecurityKey { options: Some(s), .. } if s.contains(r#""hybrid":false"#)));
    js.permission_answered(id, Some("NotAllowedError"));
    check(&mut js, &[("out", "NotAllowedError")]);
    assert!(host.1.borrow().is_empty());
}
