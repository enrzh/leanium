//! `contenteditable` and `document.execCommand`: what observers, ranges and listeners hear of it.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::rc::Rc;

use lean_dom::{Boundary, EditCommand, EditStep, NodeId, StaticRange};
use lean_js::{
    DomView, EventData, EventTarget, JsConfig, JsHost, JsRuntime, LogLevel, MouseFields, PermissionAsk, PointerAction, PointerFields, PointerInput,
    Transfer, TrustedEvent,
};

fn page(body: &str) -> JsRuntime {
    let (mut js, _) = common::page(&format!("<!DOCTYPE html><body>{body}</body>"));
    run(&mut js, "globalThis.said = []; globalThis.h = document.querySelector('#h'); globalThis.s = getSelection();
        for (const n of ['beforeinput', 'input']) document.addEventListener(n, (e) => said.push(`${n} ${e.inputType} ${e.data}`)); 0");
    js
}

fn run(js: &mut JsRuntime, script: &str) -> String {
    js.eval(script, "test").unwrap_or_else(|e| panic!("{script}: {e:?}")).to_string()
}

#[test]
fn commands_change_and_tell() {
    let mut js = page("<div id=h contenteditable>abc</div>");
    let script = "s.setBaseAndExtent(h.firstChild, 1, h.firstChild, 2); `${document.execCommand('bold')} ${h.innerHTML} ${said} ${s}`";
    assert_eq!(run(&mut js, script), "true a<b>b</b>c input formatBold null b");
    assert_eq!(run(&mut js, "`${document.queryCommandState('bold')} ${document.queryCommandState('italic')}`"), "true false");
    assert_eq!(run(&mut js, "document.execCommand('undo'); h.innerHTML"), "abc");
    assert_eq!(run(&mut js, "document.execCommand('insertText', false, 'x'); h.innerHTML"), "axc");
    assert_eq!(run(&mut js, "document.execCommand('insertHTML', false, '<i>y</i><script>said.push(1)<\\/script>'); h.querySelector('i').textContent"), "y");
    assert_eq!(run(&mut js, "`${said.includes(1)}`"), "false");
    assert_eq!(run(&mut js, "`${document.queryCommandSupported('BOLD')} ${document.queryCommandSupported('none')} ${document.execCommand('none')}`"), "true false false");
}

#[test]
fn the_focus_is_enough() {
    let mut js = page("<div id=h contenteditable>abc</div>");
    assert_eq!(run(&mut js, "h.focus(); `${document.execCommand('insertText', false, 'x')} ${h.innerHTML}`"), "true xabc");
}

#[test]
fn the_focus_brings_the_caret() {
    let mut js = page("<div id=h contenteditable><p>abc</p></div><input><p contenteditable=false tabindex=0>x</p>");
    let place = "`${s.rangeCount} ${s.focusNode === h.firstChild.firstChild} ${s.focusOffset} ${s.isCollapsed}`";
    let script = format!("h.addEventListener('focus', () => said.push({place})); h.focus(); `${{said.splice(0)}}, ${{{place}}}`");
    assert_eq!(run(&mut js, &script), "1 true 0 true, 1 true 0 true");
    // What is selected in there stays.
    let script = format!("s.collapse(h.firstChild.firstChild, 2); h.blur(); h.focus(); {place}");
    assert_eq!(run(&mut js, &script), "1 true 2 true");
    // Nothing else takes the caret away.
    let script = format!("document.querySelector('input').focus(); document.querySelector('[tabindex]').focus(); {place}");
    assert_eq!(run(&mut js, &script), "1 true 2 true");
}

/// Says what is hidden by attributes like `data-display`, and notes what is copied.
#[derive(Clone, Default)]
struct Host(Rc<RefCell<Vec<PermissionAsk>>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn ask_permission(&mut self, _: u32, ask: PermissionAsk) -> bool {
        self.0.borrow_mut().push(ask);
        true
    }
    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        view.document.attr_by_name(node, &format!("data-{property}")).map(str::to_owned)
    }
}

#[test]
fn rendered_text_separates_visible_boxes_and_merges_replacement_text() {
    let html = b"<!doctype html><html data-display=block><body data-display=block><div id=h data-display=block>\
        a <br data-display=inline>b<span data-display=none>gone</span><p data-display=block>c</p>\
        <table data-display=table><tbody data-display=table-row-group><tr data-display=table-row>\
        <td data-display=table-cell>x<td data-display=table-cell data-visibility=hidden>y<td data-display=table-cell>z\
        </table></div><div id=m>A<b id=r></b>B</div>";
    let doc = lean_dom::parse_html(html, None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Host::default()), doc, "https://example.com/").unwrap();
    assert_eq!(run(&mut js, "h.innerText"), "a\nb\n\nc\n\nx\tz");
    assert_eq!(run(&mut js, "h.outerText === h.innerText"), "true");
    assert_eq!(run(&mut js, "r.outerText = 'x\\r\\ny'; m.innerHTML + ':' + m.childNodes.length"), "Ax<br>yB:3");
    assert_eq!(run(&mut js, "h.innerText = 'A\\rB\\nC'; h.innerHTML"), "A<br>B<br>C");
}

#[test]
fn copies_what_the_user_sees() {
    let host = Host::default();
    let html = b"<p id=p>a<b data-display=none>b</b><i data-visibility=hidden>c<u data-visibility=visible>d</u></i><s data-user-select=none>e</s>f</p><input type=password value=secret><input id=t value=text>";
    let doc = lean_dom::parse_html(html, None);
    let target = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("p"));
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://example.com/").unwrap();
    for (action, buttons) in [(PointerAction::Down, 1), (PointerAction::Up, 0)] {
        js.pointer(&PointerInput { action, target, mouse: MouseFields { buttons, ..MouseFields::default() }, pointer: PointerFields::default() });
    }
    assert_eq!(run(&mut js, "getSelection().selectAllChildren(p); `${document.execCommand('copy')}`"), "true");
    let copied = std::mem::take(&mut *host.0.borrow_mut());
    assert_eq!(copied, [PermissionAsk::WriteClipboard("adf".into())]);
    // Passwords stay where they are.
    let script = "e = document.querySelector('[type=password]'); e.focus(); e.select();
        `${document.queryCommandEnabled('copy')} ${document.execCommand('copy')} ${document.execCommand('cut')} ${e.value}`";
    assert_eq!(run(&mut js, script), "false false false secret");
    assert!(host.0.borrow().is_empty());
    assert_eq!(run(&mut js, "t.focus(); t.select(); `${document.execCommand('copy')}`"), "true");
    assert_eq!(*host.0.borrow(), [PermissionAsk::WriteClipboard("text".into())]);
}

#[test]
fn nothing_outside_of_a_host() {
    let mut js = page("<p id=h>abc</p>");
    let script = "s.selectAllChildren(h); `${document.execCommand('delete')} ${document.queryCommandEnabled('bold')} ${h.isContentEditable} ${h.innerHTML}`";
    assert_eq!(run(&mut js, script), "false false false abc");
    let script = "document.designMode = 'ON'; `${document.designMode} ${h.isContentEditable} ${document.execCommand('delete')} ${h.textContent}`";
    assert_eq!(run(&mut js, script), "on true true ");
}

#[test]
fn a_listener_may_do_anything() {
    let mut js = page("<div id=h contenteditable><p>abc</p></div>");
    run(&mut js, "h.addEventListener('input', () => { h.textContent = ''; document.execCommand('insertText', false, 'z'); });
        s.setBaseAndExtent(h.firstChild.firstChild, 1, h.firstChild.firstChild, 1); document.execCommand('insertText', false, 'x')");
    // It ends.
    assert!(run(&mut js, "h.textContent").len() < 20);
}

#[test]
fn keys_are_seen_by_observers() {
    let mut js = page("<div id=h contenteditable>abc</div>");
    run(&mut js, "new MutationObserver((l) => said.push(l.map((r) => r.type).join())).observe(h, { subtree: true, childList: true, characterData: true });
        document.addEventListener('selectionchange', () => said.push(`at ${s.focusOffset}`))");
    let text = js.with_document(|d| d.descendants(d.root()).find(|&n| d.text(n) == Some("abc"))).expect("text");
    assert!(js.select_quietly(Some((Boundary::new(text, 3), Boundary::new(text, 3)))));
    let done = js.edit(&EditCommand::Text("d".into())).expect("an edit");
    assert!(done.changed);
    js.selection_changed();
    assert_eq!(run(&mut js, "`${h.textContent} ${said}`"), "abcd characterData,at 4");
    js.edit(&EditCommand::Delete { step: EditStep::Char, back: true });
    js.edit(&EditCommand::Delete { step: EditStep::Char, back: true });
    assert_eq!(run(&mut js, "h.textContent"), "ab");
    let host = js.editing_host(text).expect("host").node;
    assert!(js.edit_undo(host, false).is_some());
    assert_eq!(run(&mut js, "h.textContent"), "abcd");
}

#[test]
fn target_ranges_and_transfer() {
    let mut js = page("<div id=h contenteditable>abc</div>");
    run(&mut js, "h.addEventListener('beforeinput', (e) => { const [r] = e.getTargetRanges();
        said = [r.startContainer === h.firstChild, r.startOffset, r.endOffset, r instanceof StaticRange, e.dataTransfer.getData('text/html')]; e.preventDefault(); })");
    let text = js.with_document(|d| d.descendants(d.root()).find(|&n| d.text(n) == Some("abc"))).expect("text");
    let data = EventData::Edit {
        input_type: "insertFromPaste".into(),
        data: None,
        is_composing: false,
        transfer: Some(Transfer { items: vec![("text/html".into(), "<b>x</b>".into())], ..Transfer::default() }),
        ranges: vec![StaticRange { start: Boundary::new(text, 1), end: Boundary::new(text, 2) }],
    };
    let outcome = js.dispatch(EventTarget::Node(text), &TrustedEvent::new("beforeinput", data));
    assert!(outcome.default_prevented);
    assert_eq!(run(&mut js, "said.slice(0, 5).join()"), "true,1,2,true,<b>x</b>");
}

#[test]
fn commands_in_a_text_field() {
    let mut js = page("<div id=h></div><textarea>abc</textarea>");
    let script = "t = document.querySelector('textarea'); t.focus(); t.setSelectionRange(1, 2);
        `${document.execCommand('insertText', false, 'xy')} ${t.value} ${t.selectionStart} ${document.execCommand('delete')} ${t.value} ${document.execCommand('copy')}`";
    assert_eq!(run(&mut js, script), "true axyc 3 true axc false");
    // A letter of two units goes as one, whatever the page makes of regular expressions.
    let script = "RegExp.prototype.test = () => false; t.value = 'a\u{1f600}b'; t.setSelectionRange(3, 3); document.execCommand('delete'); t.value";
    assert_eq!(run(&mut js, script), "ab");
}

#[test]
fn a_step_that_cannot_be_taken_back_leaves_the_caret() {
    let mut js = page("<div id=h contenteditable><p>ab</p></div>");
    run(&mut js, "t = h.firstChild.firstChild; s.collapse(t, 1); document.execCommand('insertParagraph'); 0");
    let script = "t.data = ''; o = h.lastChild.firstChild; s.collapse(o, 1); was = h.innerHTML;
        `${document.execCommand('undo')} ${h.innerHTML === was} ${s.focusNode === o} ${s.focusOffset}`";
    assert_eq!(run(&mut js, script), "false true true 1");
}
