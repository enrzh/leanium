//! Files and folders by handles: what script asks for, and what it makes of the answers.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::check;
use lean_js::{JsConfig, JsHost, JsRuntime, LogLevel, MouseFields, PermissionAsk, PointerAction, PointerFields, PointerInput};

/// Notes the words of the page, and has the bytes of file 7.
#[derive(Clone, Default)]
struct Host(Rc<RefCell<Vec<(u32, String)>>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        println!("{message}");
    }
    fn ask_permission(&mut self, number: u32, ask: PermissionAsk) -> bool {
        let PermissionAsk::Files(words) = ask else { return false };
        self.0.borrow_mut().push((number, words));
        true
    }
    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        let part = b"content".get(start as usize..start as usize + into.len()).filter(|_| id == 7);
        part.map(|part| into.copy_from_slice(part)).is_some()
    }
}

struct Page(JsRuntime, Host);

impl Page {
    fn new() -> Page {
        let host = Host::default();
        let doc = lean_dom::parse_html(b"<button>x</button>", None);
        let mut js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://example.com/").unwrap();
        js.eval("said = []; tell = (p) => { p.then((v) => said.push(v), (e) => said.push(e.name)) }", "t.js").unwrap();
        Page(js, host)
    }

    fn click(&mut self) {
        let target = self.0.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("button")));
        for (action, buttons) in [(PointerAction::Down, 1), (PointerAction::Up, 0)] {
            self.0.pointer(&PointerInput { action, target, mouse: MouseFields { buttons, ..MouseFields::default() }, pointer: PointerFields::default() });
        }
    }

    fn run(&mut self, source: &str) {
        self.0.eval(source, "t.js").unwrap();
        self.0.run_until_idle(Duration::from_millis(50));
    }

    /// The page has asked for this, and gets the answer.
    fn answer(&mut self, words: &str, answer: &str) {
        assert!(!self.1 .0.borrow().is_empty(), "not asked for {words:?}");
        let (number, said) = self.1 .0.borrow_mut().remove(0);
        assert_eq!(said, words);
        self.0.permission_answered(number, Some(answer));
        self.0.run_until_idle(Duration::from_millis(50));
    }
}

#[test]
fn a_file_is_chosen_read_and_written() {
    let mut p = Page::new();
    p.run("tell(showOpenFilePicker())");
    check(&mut p.0, &[("said.join()", "NotAllowedError")]);
    p.click();
    p.run("said = []; tell(showOpenFilePicker({ multiple: true, types: [{ accept: { 'text/plain': ['.txt'] } }] }))");
    p.answer("open\n1", "+0 f a b.txt\n1 f c");
    check(&mut p.0, &[("[a, c] = said[0], a.kind + a.name + c.name + (a instanceof FileSystemFileHandle)", "filea b.txtctrue")]);
    p.run("said = []; tell(a.getFile().then(async (f) => `${f.name} ${f.size} ${f.type} ${f.lastModified} ${await f.text()}`))");
    p.answer("file\n0", "+7 7 1234\ntext/plain");
    check(&mut p.0, &[("said.join()", "a b.txt 7 text/plain 1234 content")]);
    p.run("said = []; tell((async () => { w = await a.createWritable(); await w.write('abc'); await w.write({ type: 'write', position: 9, data: new Uint8Array([1]) }); await w.truncate(5); await w.write(new Blob(['d'])); await w.close(); return w.locked })())");
    p.answer("may\n0", "+prompt");
    p.answer("allow\n0", "+granted");
    p.answer("start\n0\n0", "+3");
    p.answer("put\n3\n0\nYWJj", "+");
    p.answer("put\n3\n9\nAQ==", "+");
    p.answer("cut\n3\n5", "+");
    p.answer("put\n3\n5\nZA==", "+");
    p.answer("end\n3", "+");
    check(&mut p.0, &[("said.join()", "false")]);
    // His no, and nothing chosen.
    p.run("said = []; tell(a.createWritable())");
    p.answer("may\n0", "+prompt");
    p.answer("allow\n0", "+denied");
    p.click();
    p.run("tell(showSaveFilePicker({ suggestedName: 'x', types: [{ accept: { 'a/b': '.ab' } }] }))");
    p.answer("save\nx.ab", "-AbortError:nothing");
    check(&mut p.0, &[("said.join()", "NotAllowedError,AbortError")]);
}

#[test]
fn a_folder_is_walked() {
    let mut p = Page::new();
    p.click();
    p.run("tell(showDirectoryPicker())");
    p.answer("folder", "+0 d in");
    p.run("dir = said[0]; said = []; tell((async () => { const out = []; for await (const [name, h] of dir) out.push(name + h.kind); return out.join() })())");
    p.answer("list\n0\n", "+1 f a\n2 d b");
    p.answer("list\n0\nb", "+3 f c");
    p.answer("list\n0\nc", "+");
    check(&mut p.0, &[("said.join()", "afile,bdirectory,cfile")]);
    p.run("said = []; tell(dir.getFileHandle('../x')); tell(dir.getFileHandle('new', { create: true }).then(async (h) => (await dir.resolve(h)).join('|')))");
    p.answer("child\n0\nf0\nnew", "-NotFoundError:gone");
    p.answer("may\n0", "+granted");
    p.answer("child\n0\nf1\nnew", "+4 f new");
    p.answer("where\n0\n4", "+./new");
    p.run("tell(dir.removeEntry('b', { recursive: true }))");
    p.answer("may\n0", "+granted");
    p.answer("remove\n0\n1\nb", "+");
    check(&mut p.0, &[("said.join()", "TypeError,new,")]);
}

#[test]
fn nobody_else_makes_them() {
    let mut p = Page::new();
    p.run("for (const f of [FileSystemHandle, FileSystemFileHandle, FileSystemDirectoryHandle, FileSystemWritableFileStream]) try { new f({ swap: '1' }) } catch (e) { said.push(e.name) }
        try { structuredClone(Object.create(FileSystemFileHandle.prototype)).name } catch (e) { said.push(e.name) }");
    check(&mut p.0, &[("said.join()", "TypeError,TypeError,TypeError,TypeError,DataCloneError")]);
    assert!(p.1 .0.borrow().is_empty());
}
