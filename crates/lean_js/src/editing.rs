//! What the user and `document.execCommand` do where a page can be edited. How that is done is
//! in `lean_dom::editing`; here it goes through the state of scripts, so that observers,
//! ranges and custom elements hear of it, and limits hold.
//!
//! Nothing in here fires an event: the prelude does for `execCommand`, and the embedder for
//! keys. Both have to look at the selection again after each event.

use crate::bindings::{add_native, node_arg, wrap, Args, Natives, Ret, Scope};
use crate::ffi;
use crate::host::FieldEdit;
use crate::policy;
use crate::runtime::JsRuntime;
use crate::scripts::settle;
use crate::state::{Shared, State};
use crate::strings::{js_str, to_text};
use lean_dom::{Boundary, Document, EditCommand, EditTree, Edited, EditingHost, NodeId, Seen};
use std::cell::Cell;

mod motion;

/// The document of a page, with the rules for what gets into it.
struct Page<'a> {
    shared: &'a Shared,
    state: &'a mut State,
}

impl EditTree for Page<'_> {
    fn doc(&self) -> &Document {
        &self.state.doc
    }

    fn insert(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool {
        self.state.insert(parent, child, before).is_ok()
    }

    fn detach(&mut self, node: NodeId) -> bool {
        self.state.detach(node);
        self.state.doc.parent(node).is_none()
    }

    fn replace(&mut self, node: NodeId, at: usize, count: usize, text: &str) -> bool {
        self.state.replace_data(node, at, count, text).is_ok()
    }

    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) -> bool {
        let name = self.state.doc.intern(name);
        match value {
            Some(value) => self.state.set_attribute(node, name, value).is_ok(),
            None => self.state.remove_attribute(node, name).is_ok(),
        }
    }

    fn element(&mut self, tag: &str) -> Option<NodeId> {
        self.state.may_create(1).then(|| self.state.doc.create_element(tag))
    }

    fn text(&mut self, text: &str) -> Option<NodeId> {
        self.state.may_create(1).then(|| self.state.doc.create_text(text))
    }

    fn copy(&mut self, node: NodeId) -> Option<NodeId> {
        if !self.state.may_create(1) {
            return None;
        }
        self.state.clone_node(node, false).ok()
    }

    fn parse(&mut self, context: NodeId, html: &str) -> Vec<NodeId> {
        let Some(counted) = self.state.may_parse(html) else { return Vec::new() };
        policy::parse_markup(self.shared, self.state, context, html, (false, false), counted)
    }
}

/// What is selected, from where it began to where the caret is.
fn selected(doc: &Document) -> Option<(Boundary, Boundary)> {
    doc.selection().map(|s| (s.anchor, s.focus))
}

/// Whether white space is shown as it is in an element.
fn keeps_space(shared: &Shared, host: NodeId) -> bool {
    let state = &mut *shared.state.borrow_mut();
    if !state.is_connected(host) {
        return false;
    }
    let view = state.view();
    let value = shared.host.borrow_mut().computed_style(&view, host, "white-space");
    value.is_some_and(|v| {
        let mut words = v.split_ascii_whitespace();
        words.any(|w| matches!(w, "pre" | "pre-wrap" | "break-spaces" | "preserve"))
    })
}

fn host_of(state: &State, node: NodeId) -> Option<EditingHost> {
    lean_dom::editing_host(&state.doc, node, state.editing.design)
}

/// Runs `f` where the selection is, and selects what that says. Reactions of custom elements
/// follow, so nothing may be borrowed.
fn change(
    scope: &mut v8::PinScope,
    f: impl FnOnce(&mut lean_dom::Editing, &mut Page<'_>, (Boundary, Boundary), bool) -> Option<Edited>,
) -> Option<Edited> {
    let shared = ffi::shared(scope);
    let host = {
        let state = shared.state.borrow();
        let at = selected(&state.doc)?;
        host_of(&state, at.1.node)?.node
    };
    let keeps = keeps_space(shared, host);
    let done = {
        let state = &mut *shared.state.borrow_mut();
        let at = selected(&state.doc)?;
        let mut editing = std::mem::take(&mut state.editing);
        let done = f(&mut editing, &mut Page { shared, state: &mut *state }, at, keeps);
        state.editing = editing;
        if let Some(done) = &done {
            if done.selected != at || done.changed {
                state.select_points(Some(done.selected));
            }
        } else if selected(&state.doc) != Some(at) {
            // What it had done has been taken back, but the selection went along with that.
            state.select_points(Some(at));
        }
        done
    };
    settle(scope);
    done
}

/// How many elements are asked for their style when something is copied.
const MOST_COPIED: usize = 20_000;

/// What is selected, as far as the user sees it: markup, or only the texts.
fn copied(shared: &Shared, plain: bool) -> String {
    let state = &mut *shared.state.borrow_mut();
    let Some((from, to)) = selected(&state.doc) else { return String::new() };
    let view = state.view();
    let left = Cell::new(MOST_COPIED);
    let seen = |node: NodeId| {
        let Some(rest) = left.get().checked_sub(1) else { return Seen::Nothing };
        left.set(rest);
        let is = |property: &str, values: &[&str]| {
            let value = shared.host.borrow_mut().computed_style(&view, node, property);
            value.is_some_and(|v| values.contains(&v.as_str()))
        };
        if is("display", &["none"]) {
            Seen::Nothing
        } else if is("visibility", &["hidden", "collapse"]) || is("user-select", &["none"]) {
            Seen::Below
        } else {
            Seen::All
        }
    };
    let copy = if plain { lean_dom::copy_text } else { lean_dom::copy_html };
    copy(view.document, from, to, &seen)
}

impl JsRuntime {
    /// Does something where the selection is, as the user does it: changes the document and
    /// selects what is to be selected then, without any event but what observers get.
    /// `None` if it did nothing.
    pub fn edit(&mut self, command: &EditCommand) -> Option<Edited> {
        self.with_scope(|scope| change(scope, |editing, state, at, keeps| editing.run(state, at, command, keeps)))
    }

    /// Does a command of `document.execCommand` by its name, without any event. Also returns
    /// the `inputType` for that.
    pub fn edit_by_name(&mut self, name: &str) -> Option<(Edited, &'static str)> {
        self.with_scope(|scope| {
            let mut kind = "";
            let done = change(scope, |editing, state, at, keeps| {
                let (done, input) = editing.exec(state, at, name, "", keeps)?;
                kind = input;
                Some(done)
            });
            done.map(|d| (d, kind))
        })
    }

    /// Takes back what was done last in an editing host, or does it again.
    pub fn edit_undo(&mut self, host: NodeId, redo: bool) -> Option<Edited> {
        self.with_scope(|scope| change(scope, |editing, state, _, _| editing.undo(state, host, redo)))
    }

    /// Whether there is something to take back.
    pub fn can_undo(&self, host: NodeId, redo: bool) -> bool {
        self.shared().state.borrow().editing.can_undo(host, redo)
    }

    /// What is typed next is a step of its own to undo.
    pub fn edit_pause(&self, host: NodeId) {
        self.shared().state.borrow_mut().editing.pause(host);
    }

    /// Where a node can be edited, also by `document.designMode`.
    pub fn editing_host(&self, node: NodeId) -> Option<EditingHost> {
        host_of(&self.shared().state.borrow(), node)
    }

    /// Whether `document.designMode` is `on`.
    pub fn is_design_mode(&self) -> bool {
        self.shared().state.borrow().editing.design
    }

    /// Selects like [`select`](Self::select), but without the event.
    pub fn select_quietly(&mut self, points: Option<(Boundary, Boundary)>) -> bool {
        self.shared().state.borrow_mut().select_points(points)
    }

    /// Fires `selectionchange`, after observers have heard of what was changed.
    pub fn selection_changed(&mut self) {
        if self.is_bare() {
            return;
        }
        self.with_scope(|scope| crate::event_loop::checkpoint(scope));
        let mut event = crate::TrustedEvent::new("selectionchange", crate::EventData::Plain);
        event.bubbles = false;
        self.dispatch(crate::EventTarget::Document, &event);
    }
}

/// `edit(what, ...)`: what the prelude has for editing.
///
/// - `0, name, value`: does a command, and returns the host, the `inputType` and whether
///   the document has changed;
/// - `1, name`: whether it can be done; `2, name`: whether it is on; `3, name`: its value, or an
///   element and the property whose computed value it is;
/// - `4, node`: whether that can be edited;
/// - `5`: whether `designMode` is on; `6, on`: sets that;
/// - `7, name`: whether there is such a command;
/// - `8`: selects all of the host, or of the document;
/// - `9`: the harmless markup of what is selected; `11`: the text of it. Only what is seen;
/// - `10, element, itself`: puts the caret at the start of the host that has the focus, if
///   nothing in it is selected. With `itself`, only if the element is the host;
/// - `12, field, kind, before, old, new`: tells the host what has changed in a text field, and
///   what is in front of that; `13, field, redo`: has the last change there taken back, or made
///   again. Whether the host does that.
fn edit(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let what = args.get(0).uint32_value(scope).unwrap_or(0);
    let text = |scope: &mut v8::PinScope, i: i32| to_text(scope, args.get(i)).unwrap_or_default();
    match what {
        0 => {
            let (name, value) = (text(scope, 1), text(scope, 2));
            let mut kind = "";
            let done = change(scope, |editing, state, at, keeps| {
                let (done, input) = editing.exec(state, at, &name, &value, keeps)?;
                kind = input;
                Some(done)
            });
            let Some(done) = done else { return };
            let host = {
                let state = &mut *shared.state.borrow_mut();
                let host = host_of(state, done.selected.1.node).map(|h| h.node);
                host.and_then(|h| wrap(scope, state, h))
            };
            let values = [
                match host {
                    Some(host) => host.into(),
                    None => v8::null(scope).into(),
                },
                js_str(scope, kind).into(),
                v8::Boolean::new(scope, done.changed).into(),
            ];
            rv.set(v8::Array::new_with_elements(scope, &values).into());
        }
        1 => {
            let name = text(scope, 1);
            let state = shared.state.borrow();
            rv.set_bool(state.editing.is_enabled(&state.doc, selected(&state.doc), &name));
        }
        2 | 3 => {
            let name = text(scope, 1);
            let host = {
                let state = shared.state.borrow();
                let at = selected(&state.doc);
                at.and_then(|at| host_of(&state, at.1.node))
            };
            let Some(host) = host else { return };
            let keeps = keeps_space(shared, host.node);
            let state = &mut *shared.state.borrow_mut();
            let Some(at) = selected(&state.doc) else { return };
            if what == 2 {
                return rv.set_bool(state.editing.state(&state.doc, at, &name, keeps));
            }
            match state.editing.value(&state.doc, at, &name, keeps) {
                Ok(value) => rv.set(js_str(scope, &value).into()),
                Err(Some((node, property))) => {
                    if let Some(element) = wrap(scope, state, node) {
                        let values = [element.into(), js_str(scope, property).into()];
                        rv.set(v8::Array::new_with_elements(scope, &values).into());
                    }
                }
                Err(None) => {}
            }
        }
        4 => {
            let Some(node) = node_arg(scope, args.get(1)) else { return };
            rv.set_bool(host_of(&shared.state.borrow(), node).is_some());
        }
        5 => rv.set_bool(shared.state.borrow().editing.design),
        6 => {
            let on = args.get(1).is_true();
            shared.state.borrow_mut().editing.design = on;
        }
        14 => rv.set_bool(motion::modify(shared, &text(scope, 1), &text(scope, 2), &text(scope, 3))),
        7 => rv.set_bool(lean_dom::is_editing_command(&text(scope, 1))),
        8 => {
            let host = {
                let state = shared.state.borrow();
                let at = selected(&state.doc);
                let host = at.and_then(|at| host_of(&state, at.1.node)).map(|h| h.node);
                let doc = &state.doc;
                let body = || doc.children(doc.document_element()?).find(|&n| doc.tag_name(n) == Some("body"));
                host.or_else(body)
            };
            let Some(host) = host else { return };
            let keeps = keeps_space(shared, host);
            let state = &mut *shared.state.borrow_mut();
            let all = lean_dom::all_of(&state.doc, host, keeps);
            rv.set_bool(state.select_points(Some(all)));
        }
        9 => {
            let html = lean_dom::clean_html(&copied(shared, false), &|a| Some(a.to_owned()));
            rv.set(js_str(scope, &html).into());
        }
        10 => {
            let Some(node) = node_arg(scope, args.get(1)) else { return };
            let itself = args.get(2).is_true();
            let host = {
                let state = shared.state.borrow();
                let now = selected(&state.doc).and_then(|at| host_of(&state, at.1.node)).map(|h| h.node);
                host_of(&state, node).map(|h| h.node).filter(|h| now != Some(*h) && (!itself || *h == node))
            };
            let Some(host) = host else { return };
            let keeps = keeps_space(shared, host);
            let state = &mut *shared.state.borrow_mut();
            let (start, _) = lean_dom::all_of(&state.doc, host, keeps);
            rv.set_bool(state.select_points(Some((start, start))));
        }
        11 => {
            let text = copied(shared, true);
            rv.set(js_str(scope, &text).into());
        }
        12 | 13 => {
            let Some(node) = node_arg(scope, args.get(1)) else { return };
            let edit = match what {
                12 => FieldEdit::Changed { kind: text(scope, 2), at: text(scope, 3).len(), old: text(scope, 4), new: text(scope, 5) },
                _ if args.get(2).is_true() => FieldEdit::Redo,
                _ => FieldEdit::Undo,
            };
            rv.set_bool(shared.host.borrow_mut().field_edited(node, edit));
        }
        _ => {}
    }
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "edit", edit);
}
