//! Modules that are no scripts: `import x from 'y' with { type: 'json' }`.

#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::{check, page, run};
use lean_js::{ContentCheck, ContentKind, JsConfig, JsHost, JsRuntime, LogLevel, ModuleSource, ModuleType};

const LONG: Duration = Duration::from_secs(5);

/// Answers all requests: what an URL stands for and its `Content-Type`.
fn answer(js: &mut JsRuntime, files: &[(&str, &str, &str)]) -> Vec<(String, ModuleType)> {
    let mut asked = Vec::new();
    loop {
        js.run_until_idle(LONG);
        let new = js.take_module_requests();
        if new.is_empty() {
            return asked;
        }
        for module in new {
            let name = module.url.rsplit('/').next().unwrap().to_owned();
            let file = files.iter().find(|f| f.0 == name);
            let source = file.map(|&(_, mime, text)| ModuleSource {
                url: module.url.clone(),
                mime: mime.to_owned(),
                text: text.to_owned(),
            });
            asked.push((name, module.kind));
            js.complete_module(&module, source.ok_or_else(|| "404".to_owned()));
        }
    }
}

/// What `import(..)` with these arguments leads to.
fn import(args: &str, files: &[(&str, &str, &str)]) -> String {
    let (mut js, _) = page("<body>");
    run(&mut js, &format!("ran = 0; said = 'nothing'; import({args}).then((m) => {{ said = Object.keys(m).join() + ' ' + JSON.stringify(m.default) }}, (e) => {{ said = e.name }}); 0"));
    answer(&mut js, files);
    check(&mut js, &[("ran", "0")]);
    run(&mut js, "said")
}

const JSON: &str = "{ with: { type: 'json' } }";
const EVIL: &str = "ran = 1; export default 1";

#[test]
fn json_is_data() {
    let get = |mime, text| import(&format!("'/x', {JSON}"), &[("x", mime, text)]);
    for (mime, text, want) in [
        ("application/json", "{ \"a\": [1, null] }", "default {\"a\":[1,null]}"),
        ("text/json; charset=x", "\u{feff}\"s\"", "default \"s\""),
        ("Application/LD+JSON", "null", "default null"),
        // Script stays text that is no JSON.
        ("application/json", EVIL, "SyntaxError"),
        ("application/json", "", "SyntaxError"),
        // And JSON has to say that it is.
        ("text/javascript", "1", "TypeError"),
        ("", "1", "TypeError"),
        ("text/plain", "1", "TypeError"),
        ("application/json+x", "1", "TypeError"),
        ("+json", "1", "TypeError"),
        ("x/+json", "1", "default 1"),
        ("text/html, application/json", "1", "TypeError"),
    ] {
        assert_eq!(get(mime, text), want, "{mime}: {text}");
    }
    assert_eq!(import(&format!("'/none', {JSON}"), &[]), "TypeError");
}

#[test]
fn what_is_not_known_is_refused() {
    for (options, want) in [
        ("{ with: { type: 'javascript' } }", "TypeError"),
        ("{ with: { type: 'JSON' } }", "TypeError"),
        ("{ with: { type: '' } }", "TypeError"),
        ("{ with: { type: 'json', x: 'y' } }", "TypeError"),
        ("{ with: { x: 'y' } }", "TypeError"),
        ("{ with: { type: 1 } }", "TypeError"),
        ("{ with: 1 }", "TypeError"),
        ("1", "TypeError"),
        ("{ with: { get type() { throw new RangeError() } } }", "RangeError"),
    ] {
        let (mut js, _) = page("<body>");
        run(&mut js, &format!("import('/x', {options}).catch((e) => said = e.name); 0"));
        js.run_until_idle(LONG);
        assert_eq!(run(&mut js, "said"), want, "{options}");
        assert!(js.take_module_requests().is_empty(), "{options}");
    }
    for options in ["{}", "undefined", "{ with: {} }", "{ with: undefined }"] {
        assert_eq!(import(&format!("'/x', {options}"), &[("x", "", "export default 7")]), "default 7", "{options}");
    }
}

/// One URL is another module with each type.
#[test]
fn types_are_kept_apart() {
    let (mut js, _) = page("<body>");
    let files = [("x", "text/json", "{\"0\":1}"), ("m", "", "import a from '/x' with { type: 'json' }; import b from './x' with { type: 'json' }; export default [a === b, a]")];
    run(&mut js, &format!("all = []; put = (m) => all.push(m.default); import('/x', {JSON}).then(put); import('/x', {JSON}).then(put); import('/x').catch((e) => all.push(e.name)); 0"));
    let mut asked = answer(&mut js, &files);
    asked.sort_by_key(|a| a.1 == ModuleType::Json);
    assert_eq!(asked, [("x".to_owned(), ModuleType::JavaScript), ("x".to_owned(), ModuleType::Json)]);
    run(&mut js, "x = all.find((a) => typeof a === 'object'); import('/m').then(put); 0");
    assert_eq!(answer(&mut js, &files), [("m".to_owned(), ModuleType::JavaScript)]);
    check(&mut js, &[("all.length", "4"), ("all.filter((a) => a === x).length", "2"), ("all[3][0] && all[3][1] === x", "true")]);
}

#[test]
fn static_imports() {
    let (mut js, _) = page("<script id=s type=module></script>");
    let node = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("script"))).unwrap();
    let mut go = |source: &str, files: &[(&str, &str, &str)]| {
        run(&mut js, "out = ran = undefined; 0");
        let script = js.add_module_script(node, "https://example.com/", Some(source));
        let asked = answer(&mut js, files).len();
        assert!(js.is_module_ready(&script), "{source}");
        let error = js.run_module(&script).err().map_or(String::new(), |e| e.message);
        assert_eq!(run(&mut js, "String(ran)"), "undefined", "{source}");
        (run(&mut js, "JSON.stringify(out)"), asked, error)
    };
    assert_eq!(go("import a from '/a' with { type: 'json' }; out = a.b", &[("a", "text/json", "{\"b\":2}")]).0, "2");
    let (_, asked, error) = go("import '/b' with { type: 'x' }", &[]);
    assert!(asked == 0 && error.contains("'x' is not a type"), "{error}");
    let (_, asked, error) = go("import '/b' with { some: 'x' }", &[]);
    assert!(asked == 0 && error.contains("'some' is not supported"), "{error}");
    let (_, _, error) = go("import '/c' with { type: 'json' }", &[("c", "text/json", EVIL)]);
    assert!(error.contains("SyntaxError"), "{error}");
    let (_, _, error) = go("import { a } from '/d' with { type: 'json' }", &[("d", "text/json", "{\"a\":1}")]);
    assert!(error.contains("SyntaxError"), "{error}");
}

#[test]
fn style_sheets() {
    let (mut js, _) = page("<body>");
    run(&mut js, "for (const name of ['replaceSync', 'insertRule']) CSSStyleSheet.prototype[name] = () => { throw 1 }; import('/x', { with: { type: 'css' } }).then((m) => { s = m.default }); 0");
    assert_eq!(answer(&mut js, &[("x", "text/css", "b { color: red } i { top: 0 }")]), [("x".to_owned(), ModuleType::Css)]);
    check(&mut js, &[
        ("s instanceof CSSStyleSheet && s.cssRules.length", "2"),
        ("document.adoptedStyleSheets = [s]; document.adoptedStyleSheets[0] === s", "true"),
    ]);
    assert_eq!(import("'/x', { with: { type: 'css' } }", &[("x", "text/plain", "b {}")]), "TypeError");
}

/// The policy hears what kind it is.
#[test]
fn the_policy_is_asked() {
    struct Host(Rc<RefCell<Vec<ContentKind>>>);
    impl JsHost for Host {
        no_trusted_types!();
        fn log(&mut self, _: LogLevel, _: &str) {}
        fn has_content_policy(&mut self) -> bool {
            true
        }
        fn allows(&mut self, check: &ContentCheck) -> bool {
            self.0.borrow_mut().push(check.kind);
            check.kind != ContentKind::JsonUrl
        }
    }
    let seen = Rc::<RefCell<Vec<ContentKind>>>::default();
    let doc = lean_dom::parse_html(b"<body>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Host(seen.clone())), doc, "https://example.com/").unwrap();
    run(&mut js, &format!("import('/a', {JSON}).catch((e) => said = e.name); import('/a', {{ with: {{ type: 'css' }} }}); import('/a'); 0"));
    js.run_until_idle(LONG);
    assert_eq!(*seen.borrow(), [ContentKind::JsonUrl, ContentKind::StyleUrl, ContentKind::ModuleUrl]);
    assert_eq!(run(&mut js, "said"), "TypeError");
    let kinds: Vec<_> = js.take_module_requests().iter().map(|m| m.kind).collect();
    assert_eq!(kinds, [ModuleType::Css, ModuleType::JavaScript]);
}
