//! `contenteditable` and `document.execCommand`: what observers, ranges and listeners hear of it.

mod common;

use lean_dom::{Boundary, EditCommand, EditStep, StaticRange};
use lean_js::{EventData, EventTarget, JsRuntime, Transfer, TrustedEvent};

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
}
