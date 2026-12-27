//! Files in forms.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use lean_js::{ChosenFile, DomView, FetchRequest, InputFile, JsConfig, JsHost, JsRuntime, LogLevel};

#[derive(Default)]
struct World {
    /// By control: what the user has chosen, or `None` if script came after.
    chosen: HashMap<lean_dom::NodeId, Option<Vec<ChosenFile>>>,
    contents: HashMap<u64, Vec<u8>>,
    set: Vec<Vec<InputFile>>,
    /// Start and length.
    reads: Vec<(u64, usize)>,
    fetches: Vec<FetchRequest>,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<World>>);

impl JsHost for Host {
    no_trusted_types!();
    fn chosen_files(&mut self, _: &DomView, input: lean_dom::NodeId) -> Option<Vec<ChosenFile>> {
        self.0.borrow().chosen.get(&input).cloned().unwrap_or(Some(Vec::new()))
    }
    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        let world = &mut *self.0.borrow_mut();
        world.reads.push((start, into.len()));
        let part = world.contents.get(&id).and_then(|c| c.get(start as usize..start as usize + into.len()));
        part.map(|part| into.copy_from_slice(part)).is_some()
    }
    fn files_set(&mut self, _: &DomView, input: lean_dom::NodeId, files: Vec<InputFile>) {
        let world = &mut *self.0.borrow_mut();
        world.set.push(files);
        world.chosen.insert(input, None);
    }
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        self.0.borrow_mut().fetches.push(request);
        Ok(())
    }
    fn log(&mut self, _: LogLevel, message: &str) {
        println!("{message}");
    }
}

fn file(id: u64, name: &str, size: usize) -> ChosenFile {
    ChosenFile {
        id,
        name: name.to_owned(),
        size: size as u64,
        mime: "text/plain".to_owned(),
        modified: 1234.0,
    }
}

const LONG: std::time::Duration = std::time::Duration::from_secs(10);
const FORM: &str = "<form id=f><input type=file id=u name=u multiple><input type=file id=v name=v><input id=t name=t value=x></form>";

fn page() -> (JsRuntime, Host) {
    let host = Host::default();
    let doc = lean_dom::parse_html(FORM.as_bytes(), None);
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://example.com/").unwrap();
    (js, host)
}

fn run(js: &mut JsRuntime, source: &str) -> String {
    match js.eval(source, "test.js") {
        Ok(v) => v.to_string(),
        Err(e) => format!("!{}", e.message),
    }
}

/// What an expression that waits comes to.
fn wait(js: &mut JsRuntime, source: &str) -> String {
    run(js, &format!("var out = '?'; (async () => {source})().then((v) => out = `${{v}}`, (e) => out = '!' + e.name); 0"));
    js.run_until_idle(LONG);
    run(js, "out")
}

fn choose(js: &mut JsRuntime, host: &Host, id: &str, files: Vec<ChosenFile>) {
    let input = js.with_view(|v| v.document.descendants(v.document.root()).find(|&n| v.document.attr_by_name(n, "id") == Some(id)).unwrap());
    host.0.borrow_mut().chosen.insert(input, Some(files));
}

#[test]
fn script_sees_what_was_chosen_and_no_path() {
    let (mut js, host) = page();
    assert_eq!(run(&mut js, "[u.value === '', u.files.length, u.files instanceof FileList, u.files === u.files, t.files].join()"), "true,0,true,true,");
    host.0.borrow_mut().contents.insert(7, b"hello files".to_vec());
    choose(&mut js, &host, "u", vec![file(7, "/home/someone/a.txt", 11), file(8, "gone.txt", 5)]);
    assert_eq!(run(&mut js, "u.value"), "C:\\fakepath\\a.txt");
    assert_eq!(
        run(&mut js, "var a = u.files[0]; [u.files.length, a instanceof File, a.name, a.size, a.type, a.lastModified, u.files.item(1).name, u.files.item(2), u.files === u.files, u.files[0] === a, v.files.length].join()"),
        "2,true,a.txt,11,text/plain,1234,gone.txt,,true,true,0"
    );
    assert_eq!(run(&mut js, "[JSON.stringify(u.files), Object.getOwnPropertyNames(a), u.outerHTML].join().includes('someone')"), "false");
    // Nothing is read before it is asked for.
    assert!(host.0.borrow().reads.is_empty());
    assert_eq!(wait(&mut js, "a.text()"), "hello files");
    assert_eq!(wait(&mut js, "a.slice(6).text()"), "files");
    assert_eq!(wait(&mut js, "a.slice(-5, -1).slice(1, 100).text()"), "ile");
    assert_eq!(wait(&mut js, "a.slice(9, 2).size"), "0");
    assert_eq!(wait(&mut js, "new File([a], 'b').text()"), "hello files");
    assert_eq!(wait(&mut js, "new Blob([a, '!', a.slice(0, 1)]).text()"), "hello files!h");
    assert_eq!(wait(&mut js, "structuredClone(a).text()"), "hello files");
    assert_eq!(wait(&mut js, "(await fetch(URL.createObjectURL(a))).text()"), "hello files");
    assert_eq!(wait(&mut js, "new Promise((done) => { const r = new FileReader(); r.onload = () => done(r.result); r.readAsDataURL(a) })"), "data:text/plain;base64,aGVsbG8gZmlsZXM=");
    // One that is no longer there.
    assert_eq!(wait(&mut js, "u.files[1].text()"), "!NotReadableError");
    assert_eq!(wait(&mut js, "u.files[1].stream().getReader().read()"), "!NotReadableError");
    assert_eq!(wait(&mut js, "new Promise((done) => { const r = new FileReader(); r.onload = () => done('load'); r.onerror = () => done(r.error.name + r.result); r.readAsText(u.files[1]) })"), "NotReadableErrornull");
    assert_eq!(wait(&mut js, "fetch(URL.createObjectURL(u.files[1]))"), "!TypeError");
    // Another choice.
    choose(&mut js, &host, "u", vec![file(9, "c.txt", 0)]);
    assert_eq!(run(&mut js, "[u.files[0].name, u.files.length, a.name].join()"), "c.txt,1,a.txt");
}

#[test]
fn large_files_come_in_parts() {
    let (mut js, host) = page();
    let size = 3_000_001;
    host.0.borrow_mut().contents.insert(1, (0..size).map(|i| (i % 251) as u8).collect());
    choose(&mut js, &host, "u", vec![file(1, "big", size)]);
    assert_eq!(wait(&mut js, "{ const b = await u.files[0].bytes(); return b.length + ' ' + b.every((x, i) => x === i % 251) }"), "3000001 true");
    assert!(host.0.borrow().reads.iter().all(|r| r.1 <= 1 << 20));
    host.0.borrow_mut().reads.clear();
    assert_eq!(wait(&mut js, "{ const r = u.files[0].stream().getReader(); return (await r.read()).value.length }"), "262144");
    assert_eq!(host.0.borrow().reads.len(), 1);
    assert_eq!(wait(&mut js, "{ let n = 0, ok = true; for await (const c of u.files[0].stream()) for (const x of c) ok &&= x === n++ % 251; return n + ' ' + ok }"), "3000001 true");
    // More than there may be is an error, and is not read.
    choose(&mut js, &host, "u", vec![file(2, "huge", 1 << 40)]);
    host.0.borrow_mut().reads.clear();
    assert_eq!(wait(&mut js, "u.files[0].arrayBuffer()"), "!RangeError");
    assert!(host.0.borrow().reads.is_empty());
}

#[test]
fn script_takes_files_back_and_puts_others_there() {
    let (mut js, host) = page();
    host.0.borrow_mut().contents.insert(7, b"mine".to_vec());
    choose(&mut js, &host, "u", vec![file(7, "a.txt", 4)]);
    let value = "u.value = '/etc/passwd'";
    assert_eq!(run(&mut js, &format!("try {{ {value} }} catch (e) {{ e.name + u.value }}")), "InvalidStateErrorC:\\fakepath\\a.txt");
    run(&mut js, "u.setAttribute('value', '/etc/passwd')");
    assert_eq!(run(&mut js, "u.value"), "C:\\fakepath\\a.txt");
    // To another control, and one that script has made.
    let made = "var d = new DataTransfer(); d.items.add(u.files[0]); d.items.add(new File(['abc'], '../x', { type: 'a/b' })); d.items.add(new File([u.files[0]], 'copy'));
        v.files = d.files; [v.files === d.files, v.files.length, v.value, d.types, d.items.length, d.items[1].kind, d.items[1].getAsFile().name].join()";
    assert_eq!(run(&mut js, made), "true,3,C:\\fakepath\\a.txt,Files,3,file,../x");
    js.with_view(|v| {
        let doc = v.document;
        let input = doc
            .descendants(doc.root())
            .find(|&n| doc.attr_by_name(n, "id") == Some("v"))
            .unwrap();
        assert_eq!(doc.typed_value(input), Some("3 files"));
    });
    let made = |name: &str, mime: &str, bytes: &[u8]| InputFile::Made { name: name.into(), mime: mime.into(), bytes: bytes.into() };
    assert_eq!(host.0.borrow_mut().set.pop().unwrap(), [InputFile::Chosen(7), made("../x", "a/b", b"abc"), made("copy", "", b"mine")]);
    run(&mut js, "var a = u.files[0]; u.value = ''");
    assert_eq!(host.0.borrow_mut().set.pop().unwrap(), []);
    assert_eq!(run(&mut js, "u.value + u.files.length"), "0");
    // Script may still read what it has.
    assert_eq!(wait(&mut js, "a.text()"), "mine");
    // What the user does then counts again.
    choose(&mut js, &host, "u", vec![file(7, "a.txt", 4)]);
    assert_eq!(run(&mut js, "u.files.length"), "1");
    run(&mut js, "f.reset()");
    assert_eq!(host.0.borrow_mut().set, [[], []]);
    assert_eq!(run(&mut js, "[u.files.length, v.files.length].join()"), "0,0");
    for (source, error) in [
        ("u.files = [new File([], 'x')]", "TypeError"),
        ("u.files = Object.setPrototypeOf([{ name: 'x' }], FileList.prototype)", "TypeError"),
        ("u.files = Object.setPrototypeOf([Object.create(File.prototype)], FileList.prototype)", "TypeError"),
        ("if (!Reflect.set(u.files, 0, 1)) throw new TypeError()", "TypeError"),
        ("u.files = null; throw { name: u.files.length }", "0"),
    ] {
        assert_eq!(run(&mut js, &format!("(() => {{ try {{ {source} }} catch (e) {{ return e.name }} }})()")), error, "{source}");
    }
    assert_eq!(host.0.borrow().set.len(), 2);
}

#[test]
fn files_go_into_what_is_sent() {
    let (mut js, host) = page();
    host.0.borrow_mut().contents.insert(7, b"what the user has".to_vec());
    assert_eq!(run(&mut js, "var e = new FormData(f).get('u'); [e instanceof File, e.name, e.size, e.type].join()"), "true,,0,application/octet-stream");
    choose(&mut js, &host, "u", vec![file(7, "a\"b.txt", 17), file(7, "2.txt", 17)]);
    assert_eq!(run(&mut js, "var d = new FormData(f); [d.getAll('u').map((x) => x.name), d.get('t'), d.get('u') === u.files[0]].join()"), "a\"b.txt,2.txt,x,true");
    run(&mut js, "fetch('/post', { method: 'POST', body: d }); fetch('/one', { method: 'POST', body: u.files[0] }); 0");
    js.run_until_idle(LONG);
    let world = host.0.borrow();
    let body = |i: usize| world.fetches[i].body.clone().unwrap();
    assert_eq!(body(0).matches("what the user has").count(), 2);
    assert!(body(0).contains("name=\"u\"; filename=\"a%22b.txt\"\r\nContent-Type: text/plain"), "{}", body(0));
    assert_eq!(body(1), "what the user has");
}

/// A host that knows no files.
#[test]
fn without_a_host_script_keeps_its_own() {
    let (mut js, _) = common::page(FORM);
    let source = "var d = new DataTransfer(); d.items.add(new File(['abc'], 'x')); u.files = d.files; var n = u.files.length; u.value = ''; [n, u.files.length, d.files.length].join()";
    assert_eq!(run(&mut js, source), "1,0,1");
    let source = "const l = d.items; l.add('text', 'text/plain'); const before = [l.length, d.types]; l.remove(1); const m = l.length; l.clear(); [before, m, l.length, d.files.length].join()";
    assert_eq!(run(&mut js, source), "2,text/plain,Files,1,0,0");
}
