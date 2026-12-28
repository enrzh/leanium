//! Interfaces that pages have asked for since the first versions: tasks with
//! priorities, navigation, trusted types, caches, view transitions, and what
//! follows from what the user does.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::*;
use lean_js::{
    EventData, EventTarget, JsConfig, JsError, JsHost, JsRuntime, KeyFields, LogLevel,
    MouseFields, PointerAction, PointerFields, PointerInput, TrustedEvent,
};

/// Runs a script and all that follows from it, then reads `out`.
fn after(js: &mut JsRuntime, source: &str) -> String {
    js.eval(&format!("var out = []; {source}"), "test").unwrap();
    wait(js);
    run(js, "out.join()")
}

/// Runs what is there, also timers that are not due yet.
fn wait(js: &mut JsRuntime) {
    for _ in 0..3 {
        js.run_until_idle(Duration::from_secs(5));
        js.run_timers_at(js.now() + 200.0, Duration::from_secs(5));
    }
    js.run_until_idle(Duration::from_secs(5));
}

#[test]
fn tasks_have_priorities() {
    let (mut js, _) = page("");
    let order = after(
        &mut js,
        "const s = scheduler, say = (x) => () => { out.push(x); return x; };
         s.postTask(say('b'), { priority: 'background' }); s.postTask(say('v1')); s.postTask(say('v2'));
         s.postTask(say('u'), { priority: 'user-blocking' }).then((x) => out.push('then ' + x));",
    );
    assert_eq!(order, "u,then u,v1,v2,b");
    let order = after(
        &mut js,
        "s.postTask(async () => { out.push(1); await s.yield(); out.push(2); }); s.postTask(say(3));",
    );
    assert_eq!(order, "1,2,3");
    let order = after(
        &mut js,
        "const c = new TaskController({ priority: 'background' });
         c.signal.onprioritychange = (e) => out.push(e.previousPriority, c.signal.priority, e.isTrusted);
         s.postTask(say('c'), { signal: c.signal }); s.postTask(say('v')); c.setPriority('user-blocking');
         const d = new AbortController(); s.postTask(say('no'), { signal: d.signal }).catch((e) => out.push(e.name)); d.abort();
         s.postTask(() => { throw 5 }).catch((e) => out.push(e)); s.postTask(say('late'), { delay: 5 });",
    );
    assert_eq!(order, "background,user-blocking,true,AbortError,c,v,5,late");
    check(&mut js, &[
        ("c.signal instanceof AbortSignal && c.signal instanceof TaskSignal", "true"),
        ("try { new TaskSignal() } catch (e) { e.name }", "TypeError"),
    ]);
}

#[derive(Default)]
struct Heard {
    pushed: Vec<(String, bool, Vec<u8>)>,
    went: Vec<String>,
    delta: i32,
    places: Vec<String>,
}

struct History(Rc<RefCell<Heard>>);

impl JsHost for History {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        println!("{message}");
    }
    fn uncaught(&mut self, error: &JsError) {
        panic!("{error:?}");
    }
    fn push_history(&mut self, url: &str, replace: bool, state: &[u8]) {
        self.0.borrow_mut().pushed.push((url.into(), replace, state.into()));
    }
    fn push_fragment(&mut self, url: &str, replace: bool, state: &[u8]) {
        self.0.borrow_mut().places.push(format!("{} {replace}", &url[17..]));
        self.push_history(url, replace, state);
    }
    fn fragment_directive(&mut self, directive: &str) {
        self.0.borrow_mut().places.push(format!(":~:{directive}"));
    }
    fn history_go(&mut self, delta: i32) -> bool {
        self.0.borrow_mut().delta = delta;
        true
    }
    fn navigate(&mut self, request: &lean_js::NavigationRequest) -> bool {
        self.0.borrow_mut().went.push(request.url.to_string());
        true
    }
}

#[test]
fn navigation() {
    let heard = Rc::new(RefCell::new(Heard::default()));
    let doc = lean_dom::parse_html(b"<a id=a href=/l>", None);
    let host = Box::new(History(heard.clone()));
    let mut js = JsRuntime::new(JsConfig::default(), host, doc, "https://a.example/x").unwrap();
    let out = after(
        &mut js,
        "const n = navigation; n.onnavigate = (e) => { out.push(e.navigationType, e.destination.url.slice(17), e.hashChange, e.canIntercept, e.userInitiated); };
         n.oncurrententrychange = (e) => out.push('from ' + e.from.url.slice(17));
         history.pushState({ a: 1 }, '', '/y'); location.hash = 'z';",
    );
    assert_eq!(out, "push,/y,false,true,false,from /x,push,/y#z,true,true,false,from /y");
    check(&mut js, &[
        ("n.entries().map((e) => e.url.slice(17)).join() + n.currentEntry.index + n.canGoBack + n.canGoForward", "/x,/y,/y#z2truefalse"),
        ("n.currentEntry === n.entries()[2] && n.currentEntry.key !== n.entries()[1].key", "true"),
        ("n.updateCurrentEntry({ state: [7] }); n.currentEntry.getState()[0]", "7"),
        ("history.state", "null"),
    ]);
    // Back, as the user or the page asks for it.
    let out = after(&mut js, "n.back().finished.then((e) => out.push('done ' + e.url.slice(17)));");
    assert_eq!((out.as_str(), heard.borrow().delta), ("", -1));
    let (url, _, state) = heard.borrow().pushed[0].clone();
    js.restore_history(&url, Some(&state));
    js.run_until_idle(Duration::from_secs(5));
    check(&mut js, &[
        ("out.join()", "traverse,/y,false,true,false,from /y#z,done /y"),
        ("history.state.a + '' + n.currentEntry.index + n.canGoForward", "11true"),
    ]);
    js.restore_history("https://a.example/x", None);
    check(&mut js, &[("n.currentEntry.index + location.pathname", "0/x")]);

    // The page takes a link of the user, then refuses one.
    js.eval("out = []; n.onnavigate = (e) => { out.push(e.userInitiated, e.sourceElement === a); e.intercept({ handler: async () => { out.push(location.pathname) } }); }; n.onnavigatesuccess = () => out.push('yes')", "a").unwrap();
    let link = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("a")));
    assert!(!js.navigate_event("https://a.example/l", false, link));
    js.run_until_idle(Duration::from_secs(5));
    check(&mut js, &[("out.join() + n.entries().length", "true,true,from /x,/l,yes2")]);
    assert_eq!(heard.borrow().pushed.last().unwrap().0, "https://a.example/l");
    js.eval("n.onnavigate = (e) => e.preventDefault(); out = []; n.navigate('/q').finished.catch((e) => out.push(e.name))", "a").unwrap();
    assert!(!js.navigate_event("https://a.example/l", false, None));
    check(&mut js, &[("out.join() + location.pathname", "AbortError/l")]);
    // To another place, nobody but the host has a say.
    js.eval("n.onnavigate = (e) => { try { e.intercept() } catch (x) { out.push(x.name) } }; location = 'https://b.example/'", "a").unwrap();
    check(&mut js, &[("out.join()", "AbortError,SecurityError")]);
    assert_eq!(heard.borrow().went, ["https://b.example/"]);
}

#[test]
fn places_in_a_document() {
    let heard = Rc::new(RefCell::new(Heard::default()));
    let doc = lean_dom::parse_html(b"<a id=a href=#u>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(History(heard.clone())), doc, "https://a.example/x").unwrap();
    let out = after(
        &mut js,
        "onpopstate = (e) => out.push('pop' + e.state + location.hash); onhashchange = (e) => out.push('hash' + e.newURL.slice(19));
         navigation.navigate('#x'); out.push('then'); location.hash = 'y'; location.replace('#z'); history.pushState(1, '', '#w');",
    );
    assert_eq!(out, "popnull#x,then,popnull#y,popnull#z,hash#x,hash#y,hash#z");
    assert_eq!(heard.borrow().places, ["/x#x false", "/x#y false", "/x#z true"]);
    assert_eq!(heard.borrow().pushed.len(), 4);
    // The user follows a link.
    js.eval("out = []; navigation.onnavigate = (e) => out.push([e.hashChange, e.destination.sameDocument, e.userInitiated, e.sourceElement === a, e.navigationType])", "a").unwrap();
    let link = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("a")));
    assert!(js.go_to_fragment("https://a.example/x#u", false, link));
    js.run_until_idle(Duration::from_secs(5));
    check(&mut js, &[("out.join()", "true,true,true,true,push,popnull#u,hash#u"), ("navigation.currentEntry.url.slice(17)", "/x#u")]);
    // The page takes it, or wants none of it.
    js.eval("out = []; navigation.onnavigate = (e) => e.intercept()", "a").unwrap();
    assert!(!js.go_to_fragment("https://a.example/x#v", false, None));
    js.run_until_idle(Duration::from_secs(5));
    check(&mut js, &[("out.join() + location.hash", "#v")]);
    js.eval("navigation.onnavigate = (e) => e.preventDefault()", "a").unwrap();
    assert!(!js.go_to_fragment("https://a.example/x#t", false, None));
    check(&mut js, &[("out.join() + location.hash", "#v")]);
    assert_eq!(heard.borrow().places.len(), 4);
}

/// What a fragment tells the browser alone is not for script.
#[test]
fn directives_in_fragments() {
    const PAGE: &str = "https://a.example/x?:~:q";
    for bare in [false, true] {
        let heard = Rc::new(RefCell::new(Heard::default()));
        let host = Box::new(History(heard.clone()));
        let mut js = JsRuntime::new(JsConfig::default(), host, lean_dom::parse_html(b"<p>", None), PAGE).unwrap();
        if !bare {
            js.eval("all = []; see = (u) => all.push(String(u).split('x?:~:q').pop()); navigation.onnavigate = (e) => see(e.destination.url); onhashchange = (e) => { see(e.oldURL); see(e.newURL) }; navigation.oncurrententrychange = () => see(navigation.currentEntry.url); onpopstate = () => { see(location); see(location.hash); see(document.URL); see(document.documentURI); see(document.baseURI) }; 0", "a").unwrap();
            for (way, places) in [
                ("location.hash = '#:~:text=se%20cret'", ":~:text=se%20cret; /x?:~:q# false"),
                ("location.hash = '#:~:text=secret'", ":~:text=secret; /x?:~:q# true"),
                ("location = '#a:~:text=secret'", ":~:text=secret; /x?:~:q#a false"),
                ("location.replace('#b:~:')", ":~:; /x?:~:q#b true"),
                ("location.hash = '#c'", "/x?:~:q#c false"),
                ("history.pushState(null, '', '#d:~:secret')", ""),
                ("navigation.navigate('#e:~:secret')", ":~:secret; /x?:~:q#e false"),
            ] {
                js.eval(way, "a").unwrap();
                js.run_until_idle(Duration::from_secs(5));
                assert_eq!(std::mem::take(&mut heard.borrow_mut().places).join("; "), places, "{way}");
            }
        }
        assert!(js.go_to_fragment(&format!("{PAGE}#z:~:text=secret"), false, None));
        assert_eq!(heard.borrow().places.join("; "), ":~:text=secret; /x?:~:q#z false");
        assert!(heard.borrow().pushed.iter().all(|p| !p.0.contains('#') || !p.0.split_once('#').unwrap().1.contains(":~:")));
        js.eval("location.href = '/other#:~:text=there'", "a").unwrap();
        assert_eq!(heard.borrow().went, ["https://a.example/other#:~:text=there"]);
        if !bare {
            js.run_until_idle(Duration::from_secs(5));
            let said = run(&mut js, "for (const e of navigation.entries()) see(e.url); all.join(' ')");
            assert!(!said.contains(":~:") && !said.contains("secret") && !said.contains("there") && said.contains("#e"), "{said}");
        }
    }
}

#[test]
fn trusted_types() {
    let (mut js, _) = page("<p id=p>");
    check(&mut js, &[
        ("var t = trustedTypes.createPolicy('x', { createHTML: (s, y) => s + y, createScript: (s) => s }); p.innerHTML = t.createHTML('<b>', 'c'); p.innerHTML", "<b>c</b>"),
        ("eval(t.createScript('1 + 2'))", "3"),
        ("var o = { toString: () => '1 + 2' }; eval(o) === o", "true"),
        ("trustedTypes.isHTML(t.createHTML('a', '')) + ',' + trustedTypes.isHTML(Object.create(TrustedHTML.prototype))", "true,false"),
        ("try { t.createScriptURL('a') } catch (e) { e.name }", "TypeError"),
        ("try { new TrustedHTML('a') } catch (e) { e.name }", "TypeError"),
        ("trustedTypes.getAttributeType('script', 'src') + trustedTypes.getPropertyType('div', 'innerHTML')", "TrustedScriptURLTrustedHTML"),
    ]);
}

#[test]
fn caches_keep_responses() {
    let (mut js, _) = page("");
    let out = after(
        &mut js,
        "(async () => {
            const c = await caches.open('v1');
            await c.put('/a?x', new Response('one', { status: 201, statusText: 'Made', headers: { 'x-y': 'z' } }));
            await c.put('/a?x', new Response('two', { headers: { 'x-y': 'z', vary: 'x-q' } }));
            await c.put(new Request('/b', { headers: { 'x-q': '1' } }), new Response(null));
            const r = await caches.match('/a?x');
            out.push(await r.text(), r.status, r.headers.get('x-y'), (await c.keys()).length);
            out.push(await c.match('/a'), (await c.match('/a', { ignoreSearch: true })).status);
            out.push(await c.match(new Request('/a?x', { headers: { 'x-q': '1' } })), await caches.keys(), await caches.has('v2'));
            out.push((await indexedDB.databases()).length, await c.delete('/b'), await c.delete('/b'));
            await c.put('ftp://a/', new Response('')).catch((e) => out.push(e.name));
            out.push(await caches.delete('v1'), await caches.delete('v1'), await caches.match('/a?x'));
         })().catch((e) => out.push(e.stack))",
    );
    assert_eq!(out, "two,200,z,2,,200,,v1,false,0,true,false,TypeError,true,false,");
}

/// A page that has put getters where promises are asked gets none from inside, nor what is
/// in the hidden database.
#[test]
fn caches_give_a_page_nothing_from_inside() {
    let (mut js, _) = page("");
    let setup = "var c, asked = 0, inner = 0;
        const Native = Promise, kept = Object.getOwnPropertyDescriptor(Native.prototype, 'constructor');
        const watch = () => {
            Object.defineProperty(Native.prototype, 'constructor', { get() { asked++; return Native }, configurable: true });
            Object.defineProperty(Object.prototype, 'then', {
                get() { if (Object.hasOwn(this, 'veil') || this instanceof IDBDatabase || this instanceof IDBTransaction) inner++; },
                set(value) { Object.defineProperty(this, 'then', { value, writable: true, enumerable: true, configurable: true }) },
                configurable: true,
            });
        };
        const end = () => { Object.defineProperty(Native.prototype, 'constructor', kept); delete Object.prototype.then };
        watch(); Promise.reject(0).then(() => {}, () => {}); ({ veil: 1 }).then; out.push(asked > 0, inner); asked = inner = 0; caches.has('v1')";
    assert_eq!(after(&mut js, setup), "true,1");
    let made = "end(); out.push(asked, inner); caches.open('v1').then((made) => { c = made; asked = inner = 0; watch(); c.put('/a', new Response(null)); c.put('/b', new Response(null)) })";
    assert_eq!(after(&mut js, made), "0,0");
    after(&mut js, "caches.match('/a'); c.match('/a'); c.matchAll(); c.keys(); caches.keys(); caches.open('v2'); 0");
    after(&mut js, "c.delete('/a'); 0");
    let rest = "end(); out.push(asked, inner); c.keys().then((all) => { out.push(all.length); return caches.delete('v1') }).then((is) => out.push(is))";
    assert_eq!(after(&mut js, rest), "0,0,1,true");
}

#[test]
fn view_transition_promises_and_wait() {
    let (mut js, _) = page("<p id=p>");
    let out = after(
        &mut js,
        "
        let release;
        const t = document.startViewTransition(() => { out.push('update'); return 42 });
        out.push(document.activeViewTransition === t, t.ready !== t.finished);
        t.updateCallbackDone.then(x => out.push(x === undefined));
        t.ready.then(() => {
            out.push('ready');
            t.waitUntil(new Promise(r => release = r));
        });
        t.finished.then(() => out.push('end', document.activeViewTransition === null));
    ",
    );
    assert_eq!(out, "true,true,update,true,ready");
    js.eval("release()", "test").unwrap();
    wait(&mut js);
    assert_eq!(run(&mut js, "out.slice(-2).join()"), "end,true");
}

#[test]
fn view_transition_skip_and_failure() {
    let (mut js, _) = page("");
    let out = after(
        &mut js,
        "
        const t = document.startViewTransition(() => out.push('update'));
        t.ready.catch(e => out.push(e.name));
        t.finished.then(() => out.push('end'));
        t.skipTransition();
        t.skipTransition();
    ",
    );
    assert_eq!(out, "AbortError,update,end");
    let out = after(
        &mut js,
        "
        const bad = document.startViewTransition(() => { throw 7 });
        for (const p of [bad.ready, bad.finished, bad.updateCallbackDone])
            p.catch(e => out.push(e));
    ",
    );
    assert_eq!(out, "7,7,7");
}

#[test]
fn view_transition_replacement_keeps_the_first_update() {
    let (mut js, _) = page("");
    let out = after(
        &mut js,
        "
        const first = document.startViewTransition(() => out.push('first'));
        first.ready.catch(e => out.push(e.name));
        document.startViewTransition(() => out.push('second')).finished.then(() => out.push('end'));
    ",
    );
    assert_eq!(out, "AbortError,first,second,end");
}

#[test]
fn fonts_are_ready_after_loading() {
    let (mut js, _) = page("");
    js.eval("var out = []; const f = document.fonts; f.ready.then((x) => out.push('ready', x === f)); for (const t of ['loading', 'loadingdone']) f.addEventListener(t, (e) => out.push(e.type))", "a").unwrap();
    js.set_fonts_loading(true);
    js.fire_load();
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("out.join() + f.status", "loadingloading")]);
    js.set_fonts_loading(false);
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("out.join() + f.status", "loading,ready,true,loadingdoneloaded")]);
    // Pages without any wait for the load only.
    let (mut js, _) = page("");
    js.eval("var out = []; document.fonts.ready.then(() => out.push(document.readyState))", "a").unwrap();
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("out.length", "0")]);
    js.fire_load();
    check(&mut js, &[("out.join()", "complete")]);
}

#[test]
fn scrolling_ends() {
    let (mut js, _) = page("<p id=p>");
    js.eval("var out = []; p.addEventListener('scrollend', (e) => out.push(e.type + e.bubbles)); document.onscrollend = (e) => out.push('all ' + e.bubbles)", "a").unwrap();
    assert_ne!(js.listening("scroll"), lean_js::Listening::No);
    let p = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("p")).unwrap());
    let root = js.with_document(|d| d.root());
    js.dispatch_event(p, "scroll", false);
    js.dispatch_event(p, "scroll", false);
    js.dispatch_event(root, "scroll", true);
    wait(&mut js);
    check(&mut js, &[("out.join()", "scrollendfalse,all true")]);
}

#[test]
fn what_the_user_does() {
    let (mut js, _) = page("<div id=d><button id=b>x</button><input id=i></div>");
    let find = |js: &JsRuntime, tag: &str| {
        js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some(tag)).unwrap())
    };
    let (button, input) = (find(&js, "button"), find(&js, "input"));
    let point = |js: &mut JsRuntime, action, buttons| {
        js.pointer(&PointerInput {
            action,
            target: Some(button),
            mouse: MouseFields { buttons, ..MouseFields::default() },
            pointer: PointerFields::default(),
        });
    };
    let all = "[...document.querySelectorAll('div:hover, :hover > button, :active, :focus-visible')].map((e) => e.id).join()";
    let active = "(() => { const a = navigator.userActivation; return a.hasBeenActive + ',' + a.isActive })()";
    check(&mut js, &[(all, ""), (active, "false,false"), ("b.focus(); b.matches(':focus-visible')", "true"), ("b.blur()", "undefined")]);
    point(&mut js, PointerAction::Move, 0);
    check(&mut js, &[(all, "d,b"), ("b.matches(':active')", "false"), (active, "false,false")]);
    point(&mut js, PointerAction::Down, 1);
    check(&mut js, &[("b.matches(':active') + ',' + d.matches(':active') + i.matches(':hover')", "true,truefalse"), (active, "true,true")]);
    assert!(js.is_user_activated());
    js.focus(Some(button));
    check(&mut js, &[("b.matches(':focus') + ',' + b.matches(':focus-visible')", "true,false")]);
    js.focus(Some(input));
    check(&mut js, &[("i.matches(':focus-visible')", "true")]);
    point(&mut js, PointerAction::Up, 0);
    point(&mut js, PointerAction::Leave, 0);
    let key = KeyFields { key: "Tab".into(), ..KeyFields::default() };
    js.dispatch(EventTarget::Document, &TrustedEvent::new("keydown", EventData::Key(key)));
    js.focus(Some(button));
    check(&mut js, &[(all, "b"), ("b.matches(':active')", "false")]);
    js.set_pointed(Some(input), None);
    check(&mut js, &[(all, "d,b"), ("i.matches(':hover')", "true"), ("i.remove(); d.matches(':hover')", "false")]);
}

#[test]
fn controls_by_name() {
    let (mut js, _) = page(
        "<form id=f><input name=a value=1><input type=radio name=r value=x><input type=radio name=r value=y checked>
         <input name=action><img name=pic></form><input form=f name=out>",
    );
    check(&mut js, &[
        ("f.a.value + ('a' in f) + ('zz' in f) + f.zz", "1truefalseundefined"),
        ("f.r.length + f.r.value + (f.r instanceof RadioNodeList) + f.elements.r.value", "2ytruey"),
        ("f.r.value = 'x'; f.r.value + f.r[0].checked", "xtrue"),
        ("[f.r[0].defaultChecked, f.r[1].defaultChecked].join()", "false,true"),
        ("f.reset(); f.r.value", "y"),
        ("f.pic.localName", "img"),
        // What a form has by itself stays.
        ("typeof f.action", "string"),
        ("f.elements.action.name + f.elements.length + f.elements.out.name", "action5out"),
        ("Object.keys(f).length", "0"),
        ("f.own = 3; f.own + '' + (f.a = 4, f.a)", "34"),
        ("f.elements.namedItem('a').value + f.elements.namedItem('q')", "1null"),
    ]);
}

#[test]
fn forms_are_still_nodes() {
    // V8 has another kind of object for what has properties by name.
    let (mut js, _) = page("<div id=d><form id=f><p id=p></form></div>");
    js.eval("var F = f", "a").unwrap();
    check(&mut js, &[
        ("d.contains(F) + ',' + F.contains(p) + ',' + (p.parentNode === F) + ',' + F.matches('div > form')", "true,true,true,true"),
        ("d.insertBefore(F, null) === F && d.lastChild === F && d.removeChild(F) === F", "true"),
        ("d.append(F, 'x'); d.replaceChild(document.createElement('i'), F) === F", "true"),
        ("document.importNode(F, true).isEqualNode(F) + ',' + F.compareDocumentPosition(F.firstChild)", "true,20"),
        ("F.setAttribute('a', 1); F.getAttribute('a') + F.id + F.className + F.tagName", "1fFORM"),
        ("(() => { let hit; F.addEventListener('x', (e) => { hit = e.target === F && e.currentTarget === F }); F.dispatchEvent(new Event('x')); return hit })()", "true"),
        ("(() => { const o = new MutationObserver(() => {}); o.observe(F, { childList: true }); F.append('y'); return o.takeRecords()[0].target === F })()", "true"),
        ("document.querySelector.call(F, 'p')", "!Uncaught TypeError: Illegal invocation"),
        ("new WeakMap([[F, 1]]).get(F) + '' + Object.prototype.toString.call(F)", "1[object HTMLFormElement]"),
        ("try { structuredClone(F) } catch (e) { e.name }", "DataCloneError"),
    ]);
    js.collect_garbage();
    check(&mut js, &[("F.own = 1; F.elements.length + '' + F.own", "01")]);
}

#[test]
fn xpath() {
    let (mut js, _) = page(concat!(
        "<div id=a class='x y'><p>one<p title=t>two<b>!</b></div>",
        "<ul id=u><li>1<li>2<li>3<li>4</ul><!--c-->"
    ));
    js.eval(
        "var X = (e, node = document) => { const r = document.evaluate(e, node); \
         return r.resultType === 4 ? (() => { const out = []; for (let n; n = r.iterateNext();) out.push(n.nodeType === 1 ? n.localName + (n.id && '#' + n.id) : n.nodeType === 2 ? '@' + n.name : n.data); return out.join() })() \
         : r.resultType === 1 ? r.numberValue : r.resultType === 2 ? r.stringValue : r.booleanValue }",
        "a",
    )
    .unwrap();
    check(&mut js, &[
        ("X('//p')", "p,p"),
        ("X('/html/body/div[@id=\"a\"]/p[2]/text()')", "two"),
        ("X('//li[position() > 1 and position() != last()]')", "li,li"),
        ("X('//li[last()]/preceding-sibling::li[1]/text()')", "3"),
        ("X('sum(//li) * 2 - 1 div 2')", "19.5"),
        ("X('//li[. = 2 or . = \"4\"]/text() | //comment()')", "2,4,c"),
        ("X('count(//*[contains(concat(\" \", normalize-space(@class), \" \"), \" x \")])')", "1"),
        ("X('//b/ancestor::*')", "html,body,div#a,p"),
        ("X('//@title')", "@title"),
        ("X('(//li)[3]/following::node()')", "li,4,c"),
        ("X('string(//p[@title])') + X('substring(\"12345\", 1.5, 2.6)') + X('translate(\"bar\", \"abc\", \"AB\")')", "two!234BAr"),
        ("X('-(3 mod 2) < 0') + ',' + X('//nothing = 1') + ',' + X('not(//p)')", "true,false,false"),
        ("X('.//b', a)", "b"),
        ("document.evaluate('//li', document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE).snapshotItem(1).textContent", "2"),
        ("document.evaluate('id(\"u\")', document, null, 9, null).singleNodeValue === u", "true"),
        ("try { X('//p[') } catch (e) { e.name }", "SyntaxError"),
        ("try { X('('.repeat(1e4)) } catch (e) { e.name }", "SyntaxError"),
        ("try { X('a:b') } catch (e) { e.name }", "NamespaceError"),
        ("(() => { const d = new DOMParser().parseFromString('<r xmlns:q=\"u:u\"><q:a>5</q:a></r>', 'text/xml'); return d.evaluate('/r/q:a', d, d.documentElement, 2).stringValue })()", "5"),
    ]);
}

#[test]
fn nodes_know_their_document() {
    let (mut js, _) = page("<p id=p>");
    js.eval("var d = document.implementation.createHTMLDocument('t'), e = d.createElement('i')", "a").unwrap();
    check(&mut js, &[
        ("e.ownerDocument === d && d.createTextNode('x').ownerDocument === d", "true"),
        ("e.cloneNode().ownerDocument === d && document.importNode(e).ownerDocument === document", "true"),
        ("d.implementation.createDocumentType('a', '', '').ownerDocument === d", "true"),
        ("p.append(e); const here = e.ownerDocument === document; e.remove(); here && e.ownerDocument === document", "true"),
        ("d.body.append(e); e.remove(); e.ownerDocument === d", "true"),
        ("document.adoptNode(e).ownerDocument === document && d.adoptNode(e).ownerDocument === d", "true"),
        ("p.className = 'a b'; p.classList[0] + p.classList[1] + p.classList[2]", "abundefined"),
        ("try { document.body = document.createElement('p') } catch (e) { e.name }", "HierarchyRequestError"),
        ("const o = document.body, n = document.createElement('body'); document.body = n; const r = document.body === n; document.body = o; r + ',' + (d.body = document.createElement('frameset'), d.body.localName)", "true,frameset"),
        ("document.createElementNS(undefined, 'a').namespaceURI + ',' + document.createElementNS('u:', 'f:o:o').localName", "null,o:o"),
        ("['f:o:o', '0:a', 'a:0', ':a', 'a b'].map((n) => { try { document.createElementNS(null, n); return 1 } catch (e) { return e.name[0] } }).join('')", "NNIII"),
        ("['a:0', 'X', 'a b', ''].map((n) => { try { const a = document.createAttribute(n); return a.localName + a.prefix } catch (e) { return e.name[0] } }).join()", "a:0null,xnull,I,I"),
        ("const x = document.implementation.createDocument(null, 'r'); Object.getPrototypeOf(x) === XMLDocument.prototype && x.querySelector('r') === x.documentElement && x.childNodes.length", "1"),
        ("try { document.body.append(d) } catch (e) { e.name }", "HierarchyRequestError"),
        ("const c = document.createElement('u'); c.innerHTML = '<a class=k t=\"/*\"><b s=v></b></a>'; ['/* x */ a.k/**/[t]', '[s=v/**/i]', 'a /* , */ b', 'a[t=\"/*\"]', 'a /* open'].map((q) => c.querySelectorAll(q).length).join()", "1,1,1,1,1"),
        ("const w = document.createTextNode('abc'), g = document.createRange(); g.setStart(w, 2); w.textContent = 'abc'; g.startOffset", "0"),
        ("const o1 = new MutationObserver(() => {}), q1 = document.createElement('p'); q1.textContent = 'z'; o1.observe(q1, { childList: true }); q1.textContent = 'z'; o1.takeRecords().length", "1"),
        ("try { p.isSameNode() } catch (e) { e.name }", "TypeError"),
    ]);
    // A document that is gone is nobody's.
    js.eval("var left = document.implementation.createHTMLDocument('').createElement('u'); d = null", "a").unwrap();
    js.collect_garbage();
    check(&mut js, &[("['HTMLDocument'].includes(left.ownerDocument.constructor.name)", "true")]);
}

#[test]
fn elements_by_name_on_the_document() {
    let (mut js, _) = page("<form name=f></form><img name=i id=j><img id=k><iframe name=w></iframe><form name=twice></form><form name=twice></form><form name=title></form>");
    check(&mut js, &[
        ("document.f === document.forms[0] && document.i === document.j && 'f' in document", "true"),
        ("document.k + ',' + ('k' in document) + ',' + document.twice.length", "undefined,false,2"),
        ("document.w === document.querySelector('iframe').contentWindow", "true"),
        ("typeof document.title", "string"),
        ("document.forms[0].name = 'g'; `${document.f} ${document.g === document.forms[0]}`", "undefined true"),
        ("document.forms[0].remove(); `${document.g}`", "undefined"),
        ("document.i = 5; document.i", "5"),
        ("document.documentMode + ''", "undefined"),
        ("document.body.innerHTML = '<div onclick=\"globalThis.hit = twice.name\"></div><form name=twice>'; document.body.firstChild.click(); hit", "twice"),
    ]);
}
