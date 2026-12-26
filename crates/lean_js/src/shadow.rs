//! Shadow trees for script: natives on top of those of `lean_dom`.

use std::rc::Rc;

use lean_dom::{HtmlOptions, NodeId, ShadowRootInit, ShadowRootMode, SlotAssignment};

use crate::bindings::{
    check, list_length, node_arg, return_node, throw_dom, wrap, Args, Ret, Scope, Natives};
use crate::event_loop;
use crate::fastmap::FastMap;
use crate::ffi;
use crate::mutation::ShadowChange;
use crate::node::each;
use crate::scripts::settle;
use crate::state::State;
use crate::strings::{js_name, js_str, to_text};

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    macro_rules! add {
        ($($name:literal: $f:expr,)*) => {$(crate::bindings::add_native(s, natives, $name, $f);)*};
    }
    add! {
        "attachShadow": attach_shadow,
        "shadowRoot": shadow_root,
        "rootInfo": root_info,
        "assigned": assigned,
        "assignSlot": assign_slot,
        "assignedSlot": assigned_slot,
        "getHTML": get_html,
        "retarget": retarget,
        "composedEvent": composed_event,
        "composedPath": composed_path,
        "shadowHosts": shadow_hosts,
        "customElements": custom_elements,
        "stylesShadows": styles_shadows,
        "adoptSheets": adopt_sheets,
        "linkSheet": crate::link_sheets::link_sheet,
        "setLinkSheet": crate::link_sheets::set_link_sheet,
        "scriptFont": crate::script_fonts::script_font,
        "fontsFor": crate::script_fonts::fonts_for,
    }
}

fn flag(scope: &v8::PinScope, args: &Args, i: i32) -> bool {
    args.get(i).boolean_value(scope)
}

fn node_or_null<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: &mut State,
    node: Option<NodeId>,
) -> v8::Local<'s, v8::Value> {
    match node.and_then(|n| wrap(scope, state, n)) {
        Some(object) => object.into(),
        None => v8::null(scope).into(),
    }
}

/// An array of wrappers.
fn node_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: &mut State,
    nodes: &[NodeId],
) -> v8::Local<'s, v8::Array> {
    let list: Vec<v8::Local<v8::Value>> = nodes
        .iter()
        .filter_map(|&n| Some(wrap(scope, state, n)?.into()))
        .collect();
    v8::Array::new_with_elements(scope, &list)
}

/// `attachShadow(host, closed, delegatesFocus, manual, clonable, serializable)`
fn attach_shadow(scope: Scope, args: Args, mut rv: Ret) {
    let Some(host) = node_arg(scope, args.get(0)) else {
        return;
    };
    let init = ShadowRootInit {
        mode: match flag(scope, &args, 1) {
            true => ShadowRootMode::Closed,
            false => ShadowRootMode::Open,
        },
        delegates_focus: flag(scope, &args, 2),
        slot_assignment: match flag(scope, &args, 3) {
            true => SlotAssignment::Manual,
            false => SlotAssignment::Named,
        },
        clonable: flag(scope, &args, 4),
        serializable: flag(scope, &args, 5),
    };
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let result = state.attach_shadow(host, init);
        if let Ok(root) = result {
            return_node(scope, &mut rv, state, Some(root));
        }
        result
    };
    if result.is_err() {
        let why = "the element cannot have a shadow root, or has one already";
        throw_dom(scope, "NotSupportedError", why);
    }
    settle(scope);
}

/// `shadowRoot(host, closed)`: closed ones only if asked for.
fn shadow_root(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let Some(host) = node_arg(scope, args.get(0)) else {
        return;
    };
    let closed = flag(scope, &args, 1);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let doc = &state.doc;
    let root = doc.shadow_root(host).filter(|&root| {
        let info = doc.shadow_root_info(root);
        closed || info.is_some_and(|i| i.init.mode == ShadowRootMode::Open)
    });
    return_node(scope, &mut rv, state, root);
}

/// `rootInfo(root)`: `[host, closed, delegatesFocus, manual, clonable,
/// serializable]`.
fn root_info(scope: Scope, args: Args, mut rv: Ret) {
    let Some(root) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let Some(info) = state.doc.shadow_root_info(root) else {
        return;
    };
    let Some(host) = wrap(scope, state, info.host) else {
        return;
    };
    let init = info.init;
    let mut values: Vec<v8::Local<v8::Value>> = vec![host.into()];
    let flags = [
        init.mode == ShadowRootMode::Closed,
        init.delegates_focus,
        init.slot_assignment == SlotAssignment::Manual,
        init.clonable,
        init.serializable,
    ];
    values.extend(flags.map(|on| v8::Local::<v8::Value>::from(v8::Boolean::new(scope, on))));
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `assigned(slot, flatten)`
fn assigned(scope: Scope, args: Args, mut rv: Ret) {
    let Some(slot) = node_arg(scope, args.get(0)) else {
        return;
    };
    let flatten = flag(scope, &args, 1);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    state.doc.update_slots();
    let nodes = if flatten {
        state.doc.flattened_assigned_nodes(slot)
    } else {
        state.doc.assigned_nodes(slot).into_owned()
    };
    rv.set(node_array(scope, state, &nodes).into());
}

/// What is in an array. Reading it may run script, so nodes are looked up
/// afterwards.
fn items<'s>(scope: &mut v8::PinScope<'s, '_>, list: v8::Local<v8::Array>) -> Vec<v8::Local<'s, v8::Value>> {
    (0..list_length(list)).filter_map(|i| list.get_index(scope, i)).collect()
}

/// `assignSlot(slot, nodes)`
fn assign_slot(scope: Scope, args: Args, _rv: Ret) {
    let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(1)) else {
        return;
    };
    let list = items(scope, list);
    let Some(slot) = node_arg(scope, args.get(0)) else {
        return;
    };
    let nodes: Vec<NodeId> = list.iter().filter_map(|&v| node_arg(scope, v)).collect();
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        // The host asks again; what is different, it hears from the slots.
        state.version += 1;
        state.doc.assign_slot_nodes(slot, &nodes)
    };
    check(scope, result);
}

/// `assignedSlot(node)`, unless that is in a closed tree.
fn assigned_slot(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let slot = state.doc.open_assigned_slot(node);
    return_node(scope, &mut rv, state, slot);
}

/// `getHTML(node, serializable, roots)`
fn get_html(scope: Scope, args: Args, mut rv: Ret) {
    let mut roots = Vec::new();
    if let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(2)) {
        let list = items(scope, list);
        roots.extend(list.iter().filter_map(|&v| node_arg(scope, v)));
    }
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let options = HtmlOptions {
        serializable_shadow_roots: flag(scope, &args, 1),
        shadow_roots: &roots,
    };
    let state = ffi::shared(scope).state.borrow();
    let node = state.doc.template_contents(node).unwrap_or(node);
    rv.set(js_str(scope, &state.doc.get_html(node, &options)).into());
}

/// `retarget(node, against)`
fn retarget(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(node), Some(against)) = (node_arg(scope, args.get(0)), node_arg(scope, args.get(1)))
    else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let seen = state.doc.retarget(node, against);
    return_node(scope, &mut rv, state, Some(seen));
}

/// `composedEvent(target, on, composed, related)`: the path of an event in a
/// document with shadow roots, as far as somebody may listen: `null` if it is
/// not dispatched, an array of nodes if none of them is in or around a shadow
/// tree, else `[nodes, targets, related, at target, clear targets]`, the first
/// four as arrays of the same length.
fn composed_event(scope: Scope, args: Args, mut rv: Ret) {
    let Some(target) = node_arg(scope, args.get(0)) else {
        return;
    };
    let related = node_arg(scope, args.get(3));
    let composed = flag(scope, &args, 2);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let handler = v8::Local::<v8::String>::try_from(args.get(1))
        .ok()
        .and_then(|name| {
            let State { doc, strings, .. } = &mut *state;
            strings.atom(scope, doc, name, false, false)
        });
    let path = state.doc.event_path(target, composed, related);
    let Some(first) = path.entries.first() else {
        return rv.set_null();
    };
    let plain = first.related_target == related
        && path.entries[1..].iter().all(|e| e.target.is_none())
        && !state.doc.is_shadow_root(target)
        && path
            .entries
            .last()
            .is_some_and(|e| !state.doc.is_shadow_root(e.node));
    let mut columns: [Vec<v8::Local<v8::Value>>; 4] = Default::default();
    let null: v8::Local<v8::Value> = v8::null(scope).into();
    // Rarely more than a few different ones, so they are kept.
    let mut last_target = (None, null);
    let mut last_related = (None, null);
    for entry in &path.entries {
        if entry.target.is_some() {
            last_target = (entry.target, null);
        }
        let known = state.wrappers.get(entry.node).is_some()
            || handler.is_some_and(|h| state.doc.attr(entry.node, h).is_some());
        if !known {
            continue;
        }
        let Some(node) = wrap(scope, state, entry.node) else {
            continue;
        };
        columns[0].push(node.into());
        if plain {
            continue;
        }
        if last_target.1.is_null() {
            last_target.1 = node_or_null(scope, state, last_target.0);
        }
        if last_related.0 != entry.related_target {
            let related = entry.related_target;
            last_related = (related, node_or_null(scope, state, related));
        }
        columns[1].push(last_target.1);
        columns[2].push(last_related.1);
        columns[3].push(v8::Boolean::new(scope, entry.target.is_some()).into());
    }
    let lists = columns.map(|list| v8::Array::new_with_elements(scope, &list));
    if plain {
        return rv.set(lists[0].into());
    }
    let mut parts: Vec<v8::Local<v8::Value>> = lists.map(Into::into).into();
    parts.push(v8::Boolean::new(scope, path.clear_targets).into());
    rv.set(v8::Array::new_with_elements(scope, &parts).into());
}

/// `composedPath(target, composed, related, current)`: what the listener at
/// `current` gets, without the window. `undefined` if that is not on the path
/// (any more).
fn composed_path(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(target), Some(current)) =
        (node_arg(scope, args.get(0)), node_arg(scope, args.get(3)))
    else {
        return;
    };
    let related = node_arg(scope, args.get(2));
    let composed = flag(scope, &args, 1);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let path = state.doc.event_path(target, composed, related);
    let Some(at) = path.entries.iter().position(|e| e.node == current) else {
        return;
    };
    let nodes = path.composed_path(at);
    rv.set(node_array(scope, state, &nodes).into());
}

/// `shadowHosts()`: the elements of the document itself whose shadow root has
/// something in it.
fn shadow_hosts(scope: Scope, _args: Args, mut rv: Ret) {
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let doc = &state.doc;
    let mut hosts = Vec::new();
    if doc.has_shadow_roots() {
        let filled = |&n: &NodeId| {
            let root = doc.shadow_root(n);
            root.is_some_and(|root| doc.first_child(root).is_some())
        };
        hosts.extend(doc.descendants(doc.root()).filter(filled));
    }
    rv.set(node_array(scope, state, &hosts).into());
}

/// `customElements(root, name)`: the elements with the name of a custom
/// element, or with this one, in and below a node, shadow trees included.
fn custom_elements(scope: Scope, args: Args, mut rv: Ret) {
    let Some(root) = node_arg(scope, args.get(0)) else {
        return;
    };
    let name = match args.get(1) {
        name if name.is_string() => to_text(scope, name),
        _ => None,
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    // One that the document does not know is the name of nothing.
    let name = name.map(|name| state.doc.peek_atom(&name));
    let mut found = Vec::new();
    let (doc, custom) = (&state.doc, &state.index.custom);
    each(doc, root, false, |n, _| {
        let hit = doc.tag(n).is_some_and(|tag| match name {
            Some(name) => Some(tag) == name,
            None => custom.contains(&tag),
        });
        if hit && doc.is_html_element(n) {
            found.push(n);
        }
    });
    rv.set(node_array(scope, state, &found).into());
}

/// `stylesShadows()`: whether the host renders shadow trees.
fn styles_shadows(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_bool(ffi::shared(scope).host.borrow_mut().styles_shadow_trees());
}

/// `adoptSheets(root, ids, texts)`: the sheets of a shadow root. Without a
/// root, the sheets have new texts.
fn adopt_sheets(scope: Scope, args: Args, _rv: Ret) {
    let shared_by_root = !args.get(0).is_null_or_undefined();
    let lists = (
        v8::Local::<v8::Array>::try_from(args.get(1)),
        v8::Local::<v8::Array>::try_from(args.get(2)),
    );
    let (Ok(ids), Ok(texts)) = lists else { return };
    let mut list = Vec::new();
    for i in 0..list_length(ids) {
        let (Some(id), Some(text)) = (ids.get_index(scope, i), texts.get_index(scope, i)) else {
            return;
        };
        let id = id.uint32_value(scope).unwrap_or(0);
        let Some(text) = to_text(scope, text) else { return };
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let sheets = &mut state.sheets;
        // Most roots adopt what others have already.
        if !shared_by_root || !sheets.texts.contains_key(&id) {
            let news = sheets.set_text(id, &text, shared_by_root);
            if news && !shared_by_root {
                state.record_shadow(ShadowChange::SheetText { sheet: id });
            }
        }
        list.push(id);
    }
    let root = node_arg(scope, args.get(0));
    if let Some(root) = root {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        state.sheets.adopt(root, list);
        state.record_shadow(ShadowChange::Adopted { root });
    }
}

/// `adoptedStyleSheets` of shadow roots, for a host that styles them.
#[derive(Default)]
pub(crate) struct AdoptedSheets {
    /// The text of each sheet and how many roots have it.
    texts: FastMap<u32, (Rc<str>, usize)>,
    roots: FastMap<NodeId, Vec<u32>>,
    pub version: u64,
}

impl AdoptedSheets {
    /// Returns whether anybody has the sheet.
    fn set_text(&mut self, id: u32, text: &str, new: bool) -> bool {
        match self.texts.get_mut(&id) {
            Some(sheet) => sheet.0 = text.into(),
            None if new => {
                self.texts.insert(id, (text.into(), 0));
            }
            // Nobody has it any more.
            None => return false,
        }
        self.version += 1;
        true
    }

    fn adopt(&mut self, root: NodeId, ids: Vec<u32>) {
        for id in &ids {
            if let Some(sheet) = self.texts.get_mut(id) {
                sheet.1 += 1;
            }
        }
        let old = if ids.is_empty() {
            self.roots.remove(&root)
        } else {
            self.roots.insert(root, ids)
        };
        for id in old.unwrap_or_default() {
            if let Some(sheet) = self.texts.get_mut(&id) {
                sheet.1 -= 1;
                if sheet.1 == 0 {
                    self.texts.remove(&id);
                }
            }
        }
        self.version += 1;
    }

    /// Called for each node that is freed.
    #[inline]
    pub fn forget(&mut self, node: NodeId) {
        if !self.roots.is_empty() && self.roots.contains_key(&node) {
            self.adopt(node, Vec::new());
        }
    }

    pub fn of(&self, root: NodeId) -> impl Iterator<Item = (u32, &str)> {
        let ids = self.roots.get(&root).into_iter().flatten();
        ids.filter_map(|&id| Some((id, &*self.texts.get(&id)?.0)))
    }
}

/// `getRootNode(options)`
pub(crate) fn get_root_node(scope: Scope, args: Args, mut rv: Ret) {
    let composed = v8::Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|options| {
            let key = js_name(scope, "composed");
            options.get(scope, key.into())
        })
        .is_some_and(|value| value.boolean_value(scope));
    let Some(node) = crate::bindings::still(scope, args.this().into()) else { return };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let root = if composed {
        state.doc.composed_root_node(node)
    } else {
        state.doc.root_node(node)
    };
    return_node(scope, &mut rv, state, Some(root));
}

impl State {
    /// `attachShadow`, with what the document's index has to know.
    pub fn attach_shadow(
        &mut self,
        host: NodeId,
        init: ShadowRootInit,
    ) -> Result<NodeId, lean_dom::DomError> {
        self.is_connected(host);
        if let Some(root) = self.doc.shadow_root(host) {
            // A declarative one, which script may take over once. `lean_dom`
            // would leave its content behind, so it is emptied here; not if it
            // is no such root.
            let info = self.doc.shadow_root_info(root);
            if info.is_some_and(|i| i.declarative && i.init.mode == init.mode) {
                self.clear_children(root);
            }
        }
        let root = self.doc.attach_shadow(host, init)?;
        self.record_shadow(ShadowChange::Attached { host, root });
        if self.is_connected(host) && !self.is_connected(root) {
            let policed = self.policy.on;
            let State {
                doc,
                index,
                wrappers,
                ..
            } = self;
            index.connect(doc, wrappers, root, true, policed);
        }
        Ok(root)
    }
}

/// Fires `slotchange` at the slots whose nodes have changed. Returns whether
/// there were any.
pub(crate) fn signal_slots(scope: &mut v8::PinScope, batch: &event_loop::Batch) -> bool {
    let shared = ffi::shared(scope);
    let (slots, fire) = {
        let state = &mut *shared.state.borrow_mut();
        if !state.doc.has_shadow_roots() {
            return false;
        }
        state.note_slots();
        let slots = std::mem::take(&mut state.slot_signals);
        (slots, state.hooks.fire.clone())
    };
    let (false, Some(fire)) = (slots.is_empty(), fire) else {
        return false;
    };
    let mut slots = slots.into_iter();
    while let Some(slot) = slots.next() {
        v8::scope!(let scope, scope);
        let element = {
            let state = &mut *shared.state.borrow_mut();
            if !state.doc.is_alive(slot) {
                continue;
            }
            wrap(scope, state, slot)
        };
        // Completes the interface of a wrapper made just now.
        crate::html::complete(scope);
        let Some(element) = element else { continue };
        let args = [
            element.into(),
            js_name(scope, "slotchange").into(),
            v8::Boolean::new(scope, true).into(),
            v8::Boolean::new(scope, false).into(),
        ];
        event_loop::call(scope, &fire, &args);
        if batch.is_cut(scope) {
            let state = &mut *shared.state.borrow_mut();
            let left: Vec<_> = slots.filter(|&s| state.doc.is_alive(s)).collect();
            state.slot_signals.splice(0..0, left);
            break;
        }
    }
    true
}
