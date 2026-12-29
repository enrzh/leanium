//! Native helpers behind the prelude's web APIs: markup insertion, URLs,
//! encodings, layout questions and mutation records.

use lean_dom::{Atom, DomError, NodeId, NodeKind, ParseLimits, XmlError};
use url::Url;

use crate::bindings::{
    check, list_length, node_arg, return_node, this, throw_dom, wrap, Args, Ret, Scope, Natives};
use crate::ffi;
use crate::host::WriteOutcome;
use crate::limits::{throw_too_many_names, throw_too_many_nodes};
use crate::mutation::ShadowChange;
use crate::observer::{Change, OldValue};
use crate::parsing::MAX_WRITE_DEPTH;
use crate::policy;
use crate::scripts::{run_written, settle};
use crate::state::{Shared, State};
use crate::strings::{js_name, js_str, to_js_string, to_text, with_str};

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    macro_rules! add {
        ($($name:literal: $f:expr,)*) => {$(crate::bindings::add_native(s, natives, $name, $f);)*};
    }
    add! {
        "setMarkup": set_markup,
        "insertMarkup": insert_markup,
        "fragment": markup_fragment,
        "parseDocument": parse_document,
        "documentOf": document_of,
        "madeBy": made_by,
        "doctype": create_doctype,
        "doctypePart": doctype_part,
        "write": document_write,
        "templateContent": template_content,
        "position": compare_position,
        "url": parse_url,
        "urlSet": set_url_part,
        "resolve": resolve_url,
        "setUrl": set_document_url,
        "atob": atob,
        "btoa": btoa,
        "encode": encode_utf8,
        "encodingOf": encoding_of,
        "decode": decode_text,
        "decoder": new_decoder,
        "decodePart": decode_part,
        "random": random_bytes,
        "rect": layout_rect,
        "skipped": skipped,
        "computed": computed_style,
        "viewTransition": view_transition,
        "media": match_media,
        "imageSize": image_size,
        "imageSource": image_source,
        "cssNames": css_names,
        "observe": observe,
        "disconnect": disconnect,
        "records": records,
        "waiting": waiting,
        "defineElement": define_element,
    }
}

// ----- markup -----

/// What became of a change made with markup.
enum Outcome {
    Done(Result<(), DomError>),
    /// Nothing was parsed, see [`JsLimits`](crate::JsLimits).
    TooManyNodes,
    /// It was XML, and not well-formed.
    Malformed(XmlError),
}

/// Why nothing was parsed.
pub(crate) enum NotParsed {
    TooManyNodes,
    Malformed(XmlError),
}

impl From<NotParsed> for Outcome {
    fn from(e: NotParsed) -> Outcome {
        match e {
            NotParsed::TooManyNodes => Outcome::TooManyNodes,
            NotParsed::Malformed(error) => Outcome::Malformed(error),
        }
    }
}

/// Throws for a change that failed, and runs what one that did not set off.
fn finish(scope: &mut v8::PinScope, outcome: Outcome) {
    match outcome {
        Outcome::Done(result) => {
            check(scope, result);
        }
        Outcome::TooManyNodes => throw_too_many_nodes(scope),
        Outcome::Malformed(error) => throw_dom(scope, "SyntaxError", &error.to_string()),
    }
    settle(scope);
}

/// Parses markup by the rules for the content of `node`; for the document and
/// for fragments, those of a `body`; in XML documents, those of XML. With `shadows`, templates in it may
/// declare shadow roots.
pub(crate) fn parse(
    shared: &Shared,
    state: &mut State,
    node: NodeId,
    html: &str,
    (scripts, shadows): (bool, bool),
) -> Result<Vec<NodeId>, NotParsed> {
    let counted = state.may_parse(html).ok_or(NotParsed::TooManyNodes)?;
    if state.is_xml(node) {
        return parse_xml(shared, state, node, html, scripts, counted);
    }
    let doc = &state.doc;
    let known = if doc.is_element(node) {
        Some(node)
    } else if let Some(host) = doc.shadow_host(node) {
        Some(host)
    } else {
        doc.document_element()
            .and_then(|e| doc.last_element_child(e))
    };
    let context = known.unwrap_or_else(|| state.doc.create_element("body"));
    let nodes = policy::parse_markup(shared, state, context, html, (scripts, shadows), counted);
    if known.is_none() {
        // Cannot fail: it was made above and has no parent.
        let _ = state.doc.remove(context);
    }
    Ok(nodes)
}

fn parse_xml(
    shared: &Shared,
    state: &mut State,
    node: NodeId,
    xml: &str,
    scripts: bool,
    counted: usize,
) -> Result<Vec<NodeId>, NotParsed> {
    let known = state.doc.is_element(node);
    let context = if known {
        node
    } else {
        state.doc.create_element("body")
    };
    let limits = xml_limits(state);
    let before = state.doc.node_count();
    let nodes = state.doc.parse_xml_fragment(context, xml, &limits);
    let made = state.doc.node_count().saturating_sub(before);
    state.created = state.created.saturating_add(made.saturating_sub(counted));
    if !known {
        // Cannot fail: it was made above and has no parent.
        let _ = state.doc.remove(context);
    }
    let nodes = nodes.map_err(NotParsed::Malformed)?;
    if !scripts {
        state.never_run(&nodes);
    }
    policy::strip_styles(shared, state, &nodes);
    Ok(nodes)
}

/// Entities can make many nodes of little markup.
fn xml_limits(state: &State) -> ParseLimits {
    ParseLimits {
        max_nodes: state.limits.nodes_per_task,
        ..ParseLimits::default()
    }
}

/// `parseDocument(text, type, url)`: a fragment with what is in a document, for
/// `DOMParser`, with the URL of this one if there is no `url`; `undefined` if there is no such type.
fn parse_document(scope: Scope, args: Args, mut rv: Ret) {
    let Some(text) = to_text(scope, args.get(0)) else {
        return;
    };
    let Some(mime) = to_text(scope, args.get(1)) else {
        return;
    };
    let url = args.get(2).is_string().then(|| args.get(2).to_rust_string_lossy(scope));
    let title = args.get(3).is_string().then(|| args.get(3).to_rust_string_lossy(scope));
    let shared = ffi::shared(scope);
    {
        let state = &mut *shared.state.borrow_mut();
        if let Some(counted) = state.may_parse(&text) {
            let limits = xml_limits(state);
            let Some(mut parsed) = lean_dom::parse_document_limited(&text, &mime, &limits) else {
                return;
            };
            if let Some(title) = title {
                // As text: markup made of it could be anything.
                let of = parsed.descendants(parsed.root()).find(|&n| parsed.tag(n) == Some(lean_dom::atoms::TITLE));
                let text = parsed.create_text(&title);
                let _ = of.map(|of| parsed.append_child(of, text));
            }
            let made = parsed.node_count();
            state.created = state.created.saturating_add(made.saturating_sub(counted));
            let fragment = state.doc.import_node(&parsed, parsed.root(), true);
            state.never_run(&[fragment]);
            policy::strip_styles(shared, state, &[fragment]);
            let url = url.unwrap_or_else(|| state.url.to_string());
            state.inert.insert(fragment, crate::state::Inert::new(&mime, &url));
            return return_node(scope, &mut rv, state, Some(fragment));
        }
    }
    throw_too_many_nodes(scope);
}

/// `documentOf(doctype, type)`: a fragment that counts as an XML document, with
/// a copy of a doctype if there is one.
fn document_of(scope: Scope, args: Args, mut rv: Ret) {
    let doctype = node_arg(scope, args.get(0));
    let mime = args.get(1).to_rust_string_lossy(scope);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    // Only documents may have a doctype, so it comes in as part of one.
    let mut made = lean_dom::Document::new();
    if let Some(doctype) = doctype.and_then(|n| state.doc.doctype(n)) {
        let doctype = made.create_doctype(doctype.clone());
        let _ = made.append_child(made.root(), doctype);
    }
    let fragment = state.doc.import_node(&made, made.root(), true);
    state.inert.insert(fragment, crate::state::Inert::new(&mime, "about:blank"));
    return_node(scope, &mut rv, state, Some(fragment));
}

/// `madeBy(document, node)`: says which document a detached node belongs to,
/// which may be the one of the window. Returns the node.
fn made_by(scope: Scope, args: Args, mut rv: Ret) {
    rv.set(args.get(1));
    let (Some(document), Some(node)) = (node_arg(scope, args.get(0)), node_arg(scope, args.get(1))) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    if state.doc.parent(node).is_some() || state.inert.contains_key(&node) {
        return;
    }
    let was = state.is_windowless(node);
    state.loose.remove(&node);
    if state.inert.contains_key(&document) {
        state.made.insert(node, document);
        return;
    }
    state.made.remove(&node);
    if was {
        // Now they load.
        let mut pictures = Vec::new();
        crate::node::each(&state.doc, node, false, |n, _| {
            if state.doc.tag(n) == Some(lean_dom::atoms::IMG) {
                pictures.push(n);
            }
        });
        for element in pictures {
            state.record(crate::mutation::MutationRecord::Attribute { element, name: lean_dom::atoms::SRC });
        }
    }
}

/// `doctype(name, public, system)`: a new doctype.
fn create_doctype(scope: Scope, args: Args, mut rv: Ret) {
    let mut parts = Vec::new();
    for i in 0..3 {
        let Some(part) = to_text(scope, args.get(i)) else {
            return;
        };
        parts.push(part);
    }
    let mut parts = parts.into_iter();
    let mut next = || parts.next().unwrap_or_default();
    let doctype = lean_dom::Doctype {
        name: next(),
        public_id: next(),
        system_id: next(),
    };
    if doctype.name.contains([' ', '\t', '\n', '\x0c', '\r', '>', '\0']) {
        return throw_dom(
            scope,
            "InvalidCharacterError",
            "the name is not one for a doctype",
        );
    }
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let node = state.doc.create_doctype(doctype);
    return_node(scope, &mut rv, state, Some(node));
}

/// `doctypePart(node, which)`: 0 `publicId`, 1 `systemId`.
fn doctype_part(scope: Scope, args: Args, mut rv: Ret) {
    let system = args.get(1).uint32_value(scope) == Some(1);
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = ffi::shared(scope).state.borrow();
    if let Some(d) = state.doc.doctype(node) {
        let part = if system { &d.system_id } else { &d.public_id };
        rv.set(js_str(scope, part).into());
    }
}

/// Replaces the children of a node by parsed markup.
fn replace_children(
    shared: &Shared,
    state: &mut State,
    node: NodeId,
    html: &str,
    shadows: bool,
) -> Outcome {
    let doc = &state.doc;
    if !doc.is_element(node) && doc.kind(node) != Some(NodeKind::DocumentFragment) {
        return Outcome::Done(Err(DomError::WrongKind));
    }
    let target = doc.template_contents(node).unwrap_or(node);
    let nodes = match parse(shared, state, node, html, (false, shadows)) {
        Ok(nodes) => nodes,
        Err(e) => return e.into(),
    };
    Outcome::Done(state.replace_all(target, |state| state.insert_all(target, nodes, None)))
}

/// Markup from script after trusted types; null is the empty string.
fn admitted_markup<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sink: &str,
    about: Option<v8::Local<'s, v8::Value>>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::Local<'s, v8::String>> {
    let value = if value.is_null() { v8::String::empty(scope).into() } else { value };
    let value = policy::admit(scope, policy::Trusted::Html, sink, about, value)?;
    to_js_string(scope, value)
}

/// The `innerHTML` setter.
pub(crate) fn set_inner_html<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    let Some(html) = admitted_markup(scope, "Element innerHTML", Some(args.this().into()), args.get(0)) else {
        return;
    };
    let Some(node) = crate::bindings::still(scope, args.this().into()) else { return };
    let outcome = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        with_str(scope, html, |html| {
            replace_children(shared, state, node, html, false)
        })
    };
    finish(scope, outcome);
}

/// `setMarkup(node, html, shadows, sink)`: `innerHTML` for fragments and shadow
/// roots, and `setHTMLUnsafe`.
fn set_markup<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    let sink = to_text(scope, args.get(3)).unwrap_or_default();
    let Some(html) = admitted_markup(scope, &sink, Some(args.get(0)), args.get(1)) else {
        return;
    };
    let shadows = args.get(2).boolean_value(scope);
    let Some(node) = crate::bindings::still(scope, args.get(0)) else { return };
    let outcome = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        with_str(scope, html, |html| {
            replace_children(shared, state, node, html, shadows)
        })
    };
    finish(scope, outcome);
}

/// The `outerHTML` setter.
pub(crate) fn set_outer_html<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    let Some(html) = admitted_markup(scope, "Element outerHTML", Some(args.this().into()), args.get(0)) else {
        return;
    };
    let Some(node) = crate::bindings::still(scope, args.this().into()) else { return };
    let outcome = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        match state.doc.parent(node) {
            // The standard: nothing happens without a parent.
            None => Outcome::Done(Ok(())),
            Some(parent) if parent == state.doc.root() => Outcome::Done(Err(DomError::Hierarchy)),
            Some(parent) => with_str(scope, html, |html| {
                let nodes = match parse(shared, state, parent, html, (false, false)) {
                    Ok(nodes) => nodes,
                    Err(e) => return e.into(),
                };
                let next = state.doc.next_sibling(node);
                state.detach(node);
                Outcome::Done(state.insert_all(parent, nodes, next))
            }),
        }
    };
    finish(scope, outcome);
}

/// `insertMarkup(element, where, html)` for `insertAdjacentHTML`; `where` is
/// 0 `beforebegin`, 1 `afterbegin`, 2 `beforeend`, 3 `afterend`.
fn insert_markup<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    let place = args.get(1).uint32_value(scope).unwrap_or(2);
    let html = policy::admit(scope, policy::Trusted::Html, "Element insertAdjacentHTML", Some(args.get(0)), args.get(2));
    let Some(html) = html.and_then(|html| to_js_string(scope, html)) else {
        return;
    };
    let Some(node) = crate::bindings::still(scope, args.get(0)) else { return };
    let outcome = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let outside = matches!(place, 0 | 3);
        let parent = if outside {
            state.doc.parent(node)
        } else {
            Some(node)
        };
        let reference = match place {
            0 => Some(node),
            1 => state.doc.first_child(node),
            2 => None,
            _ => state.doc.next_sibling(node),
        };
        // Markup goes into elements and fragments, not next to the root.
        let fits = |p: &NodeId| {
            state.doc.is_element(*p) || state.doc.kind(*p) == Some(NodeKind::DocumentFragment)
        };
        match parent.filter(fits) {
            None => Outcome::Done(Err(DomError::Hierarchy)),
            Some(parent) => with_str(scope, html, |html| {
                match parse(shared, state, parent, html, (false, false)) {
                    Ok(nodes) => Outcome::Done(state.insert_all(parent, nodes, reference)),
                    Err(e) => e.into(),
                }
            }),
        }
    };
    finish(scope, outcome);
}

/// `fragment(node, html)`: markup in a new fragment, parsed as what is in the
/// node, or in its parent if it is no element. Its scripts run when inserted, as
/// for `Range.createContextualFragment`.
fn markup_fragment<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, mut rv: Ret) {
    let html = policy::admit(scope, policy::Trusted::Html, "Range createContextualFragment", Some(args.get(0)), args.get(1));
    let Some(html) = html.and_then(|html| to_js_string(scope, html)) else {
        return;
    };
    // Now, as reading the text may have run script.
    let Some(at) = node_arg(scope, args.get(0)) else {
        return throw_dom(scope, "InvalidStateError", "the range has moved to another document");
    };
    let shared = ffi::shared(scope);
    let fragment = {
        let state = &mut *shared.state.borrow_mut();
        let fragment: Result<NodeId, NotParsed> = with_str(scope, html, |html| {
            let context = [Some(at), state.doc.parent(at)].into_iter().flatten().find(|&n| state.doc.is_element(n));
            // What is put into the root is read as what is in a body, or it
            // would come with a head and a body of its own.
            let is_root = |&n: &NodeId| state.doc.tag(n) == Some(lean_dom::atoms::HTML) && state.doc.is_html_element(n) && !state.is_xml(n);
            let body = context.filter(is_root).map(|_| state.doc.create_element("body"));
            let context = body.or(context).unwrap_or(state.doc.root());
            let nodes = parse(shared, state, context, html, (true, false));
            if let Some(body) = body {
                // Cannot fail: it was made above and has no parent.
                let _ = state.doc.remove(body);
            }
            let nodes = nodes?;
            let fragment = state.doc.create_fragment();
            state.made_like(at, fragment);
            for n in nodes {
                // Cannot fail: fresh nodes in a fresh fragment.
                let _ = state.doc.append_child(fragment, n);
            }
            Ok(fragment)
        });
        return_node(scope, &mut rv, state, fragment.as_ref().ok().copied());
        fragment
    };
    if let Err(e) = fragment {
        finish(scope, e.into());
    }
}

/// Offers the markup of `document.write` to the embedder's parser. Returns
/// whether that is dealt with.
fn feed_parser(scope: Scope, html: &str) -> bool {
    let shared = ffi::shared(scope);
    if shared.state.borrow().parsing.is_none() {
        return false;
    }
    let mut markup = html;
    loop {
        let counted = shared.state.borrow_mut().may_parse(markup);
        let Some(counted) = counted else {
            throw_too_many_nodes(scope);
            return true;
        };
        let outcome = {
            let state = &mut *shared.state.borrow_mut();
            let before = state.doc.node_count();
            let outcome = crate::parsing::step(shared, state, |doc| {
                shared.host.borrow_mut().document_write(doc, markup)
            });
            let made = state.doc.node_count().saturating_sub(before);
            state.created = state.created.saturating_add(made.saturating_sub(counted));
            outcome
        };
        if outcome == WriteOutcome::Unhandled {
            return false;
        }
        settle(scope);
        let WriteOutcome::Script(node) = outcome else {
            return true;
        };
        // A script that writes itself would never end.
        let depth = shared.writing.get();
        if depth < MAX_WRITE_DEPTH {
            shared.writing.set(depth + 1);
            run_written(scope, node);
            shared.writing.set(depth);
        }
        if scope.is_execution_terminating() {
            return true;
        }
        markup = "";
    }
}

/// `write(document, html)`: `document.write`. A document that script has opened has a
/// parser of its own, see `writing.rs`. Without a parser to feed, as all scripts
/// run after parsing, the markup goes right behind the running script, or to
/// the end of the body. Returns whether there was one.
fn document_write(scope: Scope, args: Args, mut rv: Ret) {
    let Some(html) = to_js_string(scope, args.get(1)).filter(|_| crate::writing::is_told(scope, &args)) else {
        return;
    };
    let parsing = ffi::shared(scope).state.borrow().parsing.is_some();
    if parsing {
        let text = html.to_rust_string_lossy(scope);
        if crate::writing::write(scope, &text) {
            rv.set_bool(true);
            return;
        }
        if feed_parser(scope, &text) {
            rv.set_bool(true);
            return;
        }
    }
    let outcome = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let script = state.current_script.filter(|&s| state.is_connected(s));
        let in_body = |state: &State, n: NodeId| {
            state
                .doc
                .ancestors(n)
                .any(|a| state.doc.tag(a) == Some(lean_dom::atoms::BODY))
        };
        let place = match script.filter(|&s| in_body(state, s)) {
            Some(s) => state.doc.parent(s).map(|p| (p, state.doc.next_sibling(s))),
            None => {
                let doc = &state.doc;
                let html = doc.document_element();
                let body = html.and_then(|h| {
                    doc.children(h)
                        .find(|&c| doc.tag(c) == Some(lean_dom::atoms::BODY))
                });
                body.map(|b| (b, None))
            }
        };
        match place {
            None => Outcome::Done(Ok(())),
            Some((parent, reference)) => with_str(scope, html, |html| {
                let Ok(nodes) = parse(shared, state, parent, html, (true, false)) else {
                    return Outcome::TooManyNodes;
                };
                // To a policy, this is the parser's work, not the script's.
                policy::note_written(state, &nodes);
                Outcome::Done(state.insert_all(parent, nodes, reference))
            }),
        }
    };
    finish(scope, outcome);
}

fn template_content(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let content = state.doc.template_contents(node);
    return_node(scope, &mut rv, state, content);
}

/// `position(a, b)`: `a.compareDocumentPosition(b)`.
fn compare_position(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(a), Some(b)) = (node_arg(scope, args.get(0)), node_arg(scope, args.get(1))) else {
        return;
    };
    let state = ffi::shared(scope).state.borrow();
    let doc = &state.doc;
    let path = |n: NodeId| {
        let mut path: Vec<NodeId> = std::iter::once(n).chain(doc.ancestors(n)).collect();
        path.reverse();
        path
    };
    const PRECEDING: i32 = 2;
    const FOLLOWING: i32 = 4;
    let (pa, pb) = (path(a), path(b));
    let common = pa.iter().zip(&pb).take_while(|(x, y)| x == y).count();
    let bits = if a == b {
        0
    } else if common == 0 {
        // Disconnected, implementation specific, in a consistent order.
        1 | 32
            | if a.index() < b.index() {
                FOLLOWING
            } else {
                PRECEDING
            }
    } else if common == pa.len() {
        16 | FOLLOWING
    } else if common == pb.len() {
        8 | PRECEDING
    } else {
        let mut next = doc.next_sibling(pa[common]);
        while next.is_some_and(|n| n != pb[common]) {
            next = next.and_then(|n| doc.next_sibling(n));
        }
        if next.is_some() {
            FOLLOWING
        } else {
            PRECEDING
        }
    };
    rv.set_int32(bits);
}

// ----- URLs -----

fn url_parts<'s>(scope: &v8::PinScope<'s, '_>, url: &Url) -> v8::Local<'s, v8::Value> {
    let host = url.host_str().unwrap_or("");
    let port = url.port().map(|p| p.to_string()).unwrap_or_default();
    let full_host = if port.is_empty() {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    };
    let prefixed = |mark: &str, part: Option<&str>| match part {
        Some(p) if !p.is_empty() => format!("{mark}{p}"),
        _ => String::new(),
    };
    let parts: [&str; 11] = [
        url.as_str(),
        &format!("{}:", url.scheme()),
        url.username(),
        url.password().unwrap_or(""),
        &full_host,
        host,
        &port,
        url.path(),
        &prefixed("?", url.query()),
        &prefixed("#", url.fragment()),
        &url.origin().ascii_serialization(),
    ];
    let parts = parts.map(|p| js_str(scope, p).into());
    v8::Array::new_with_elements(scope, &parts).into()
}

/// `url(href, base)`: the parts of a URL, or `null` if it is invalid. The
/// order is that of `URL_PARTS` in the prelude.
fn parse_url(scope: Scope, args: Args, mut rv: Ret) {
    let Some(href) = to_text(scope, args.get(0)) else {
        return;
    };
    let base = args.get(1);
    let base = if base.is_undefined() {
        None
    } else {
        let Some(base) = to_text(scope, base) else {
            return;
        };
        Some(base)
    };
    match crate::urls::parse(&href, base.as_deref()) {
        Some(url) => rv.set(url_parts(scope, &url)),
        None => rv.set_null(),
    }
}

/// `urlSet(href, part, value)`: the parts after a setter ran.
fn set_url_part(scope: Scope, args: Args, mut rv: Ret) {
    let Some(href) = to_text(scope, args.get(0)) else {
        return;
    };
    let Some(part) = to_text(scope, args.get(1)) else {
        return;
    };
    let Some(value) = to_text(scope, args.get(2)) else {
        return;
    };
    let Some(url) = crate::urls::parse(&href, None) else {
        return;
    };
    // Setters ignore values that do not fit, per the URL standard.
    let url = crate::urls::set(&url, &part, &value).unwrap_or(url);
    rv.set(url_parts(scope, &url));
}

/// `resolve(href, element)`: absolute against the document base, or `null`.
/// With an element, as its attributes are resolved: see `State::resolve_link`.
fn resolve_url(scope: Scope, args: Args, mut rv: Ret) {
    let Some(href) = to_text(scope, args.get(0)) else {
        return;
    };
    let element = if args.length() > 1 { node_arg(scope, args.get(1)) } else { None };
    let url = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        // A document without window is in UTF-8.
        match element {
            Some(node) if state.inert_document(node).is_none() => state.resolve_link(&href),
            _ => state.resolve(&href),
        }
    };
    match url {
        Some(url) => rv.set(js_str(scope, url.as_str()).into()),
        None => rv.set_null(),
    }
}

/// `setUrl(href)`: `history.pushState` and changes of the fragment. Returns
/// whether the document may have this URL.
fn set_document_url(scope: Scope, args: Args, mut rv: Ret) {
    let Some(href) = to_text(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let allowed = match (Url::parse(&state.url), Url::parse(&href)) {
        (Ok(from), Ok(to)) => can_rewrite(&from, &to),
        _ => false,
    };
    if allowed {
        state.url = href;
        state.base = None;
    }
    rv.set_bool(allowed);
}

/// "Can have its URL rewritten" of the HTML standard: a document can pretend
/// to be at another path of its server, but neither elsewhere nor in another
/// file.
fn can_rewrite(from: &Url, to: &Url) -> bool {
    let authority = |u: &Url| {
        let port = u.port_or_known_default();
        (
            u.scheme().to_owned(),
            u.username().to_owned(),
            u.password().map(str::to_owned),
            u.host_str().map(str::to_owned),
            port,
        )
    };
    if authority(from) != authority(to) {
        return false;
    }
    match to.scheme() {
        "http" | "https" => true,
        "file" => from.path() == to.path(),
        _ => from.path() == to.path() && from.query() == to.query(),
    }
}

// ----- encodings -----

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The string's characters as bytes; `Err` if one is above U+00FF. `None` if
/// there is an exception.
fn latin1(scope: Scope, value: v8::Local<v8::Value>) -> Option<Result<Vec<u8>, ()>> {
    let text = to_text(scope, value)?;
    Some(
        text.chars()
            .map(|c| u8::try_from(c as u32).map_err(drop))
            .collect(),
    )
}

fn btoa(scope: Scope, args: Args, mut rv: Ret) {
    let Some(bytes) = latin1(scope, args.get(0)) else {
        return;
    };
    let Ok(bytes) = bytes else {
        return throw_dom(
            scope,
            "InvalidCharacterError",
            "the string contains characters outside of the Latin1 range",
        );
    };
    rv.set(js_str(scope, &base64_of(&bytes)).into());
}

pub(crate) fn base64_of(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(BASE64[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Forgiving base64 decode of the Infra standard.
fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if data.len().is_multiple_of(4) {
        for _ in 0..2 {
            if data.last() == Some(&b'=') {
                data.pop();
            }
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 2);
    for chunk in data.chunks(4) {
        let mut n = 0u32;
        for &b in chunk {
            let v = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            n = n << 6 | u32::from(v);
        }
        n <<= 6 * (4 - chunk.len());
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..chunk.len() - 1]);
    }
    Some(out)
}

fn atob(scope: Scope, args: Args, mut rv: Ret) {
    let Some(text) = latin1(scope, args.get(0)) else {
        return;
    };
    let Some(bytes) = text.ok().and_then(|bytes| decode_base64(&bytes)) else {
        return throw_dom(
            scope,
            "InvalidCharacterError",
            "the string to be decoded is not correctly encoded",
        );
    };
    if args.get(1).is_true() {
        if let Some(array) = byte_array(scope, bytes) {
            rv.set(array.into());
        }
        return;
    }
    let made = v8::String::new_from_one_byte(scope, &bytes, v8::NewStringType::Normal);
    if let Some(text) = made {
        rv.set(text.into());
    }
}

/// A new `Uint8Array` that owns `bytes`.
pub(crate) fn byte_array<'s>(
    scope: &v8::PinScope<'s, '_>,
    bytes: Vec<u8>,
) -> Option<v8::Local<'s, v8::Uint8Array>> {
    let len = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
    v8::Uint8Array::new(scope, buffer, 0, len)
}

fn encode_utf8(scope: Scope, args: Args, mut rv: Ret) {
    let Some(text) = to_text(scope, args.get(0)) else {
        return;
    };
    if let Some(array) = byte_array(scope, text.into_bytes()) {
        rv.set(array.into());
    }
}

/// `encodingOf(label)`: the name of an encoding by one of its labels, or `null`.
fn encoding_of(scope: Scope, args: Args, mut rv: Ret) {
    let Some(label) = to_text(scope, args.get(0)) else {
        return;
    };
    match encoding_rs::Encoding::for_label_no_replacement(label.as_bytes()) {
        Some(found) => rv.set(js_str(scope, &found.name().to_ascii_lowercase()).into()),
        None => rv.set_null(),
    }
}

/// The encoding of a `label` argument: 0 is UTF-8, others have their names.
fn encoding_arg(scope: Scope, label: v8::Local<v8::Value>) -> &'static encoding_rs::Encoding {
    if !label.is_string() {
        return encoding_rs::UTF_8;
    }
    let label = to_text(scope, label).unwrap_or_default();
    encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8)
}

pub(crate) fn bytes_of(value: v8::Local<v8::Value>) -> Option<Vec<u8>> {
    let view = v8::Local::<v8::ArrayBufferView>::try_from(value).ok()?;
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    Some(bytes)
}

/// `decode(bytes, encoding, fatal)`: `null` if the input is malformed and
/// `fatal` is set.
fn decode_text(scope: Scope, args: Args, mut rv: Ret) {
    let Some(bytes) = bytes_of(args.get(0)) else { return };
    let encoding = encoding_arg(scope, args.get(1));
    let (text, malformed) = encoding.decode_without_bom_handling(&bytes);
    if malformed && args.get(2).is_true() {
        return rv.set_null();
    }
    rv.set(js_str(scope, &text).into());
}

/// Decoders that have seen the start of a text, by the numbers that script has
/// for them.
#[derive(Default)]
pub(crate) struct Decoders {
    list: Vec<(u32, v8::Weak<v8::Object>, encoding_rs::Decoder)>,
    last: u32,
    /// With this many, those that script has lost are looked for.
    full: usize,
}

impl Decoders {
    /// Takes out those that script has lost.
    pub fn sweep(&mut self) {
        self.list.retain(|d| !d.1.is_empty());
        self.full = (self.list.len() * 2).max(256);
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }
}

/// `decoder(owner, encoding)`: the number of a new decoder for a text in parts.
/// It is there until its last part, a mistake or the end of `owner`.
fn new_decoder(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(owner) = v8::Local::<v8::Object>::try_from(args.get(0)) else { return };
    let decoder = encoding_arg(scope, args.get(1)).new_decoder_without_bom_handling();
    let owner = v8::Weak::new(scope, owner);
    let all = &mut ffi::shared(scope).state.borrow_mut().decoders;
    if all.list.len() >= all.full {
        all.sweep();
    }
    all.last += 1;
    all.list.push((all.last, owner, decoder));
    rv.set_uint32(all.last);
}

/// `decodePart(number, bytes, fatal, last)`: like `decode`. What is not whole at
/// the end waits for the next part.
fn decode_part(scope: Scope, args: Args, mut rv: Ret) {
    let Some(bytes) = bytes_of(args.get(1)) else { return };
    let number = args.get(0).uint32_value(scope).unwrap_or(0);
    let (fatal, last) = (args.get(2).is_true(), args.get(3).is_true());
    let text = {
        let all = &mut ffi::shared(scope).state.borrow_mut().decoders;
        // Numbers ascend.
        let Ok(at) = all.list.binary_search_by_key(&number, |d| d.0) else {
            return rv.set_null();
        };
        let decoder = &mut all.list[at].2;
        let mut text = String::with_capacity(decoder.max_utf8_buffer_length(bytes.len()).unwrap_or(0));
        let (_, _, malformed) = decoder.decode_to_string(&bytes, &mut text, last);
        let refused = malformed && fatal;
        if refused || last {
            all.list.remove(at);
        }
        (!refused).then_some(text)
    };
    match text {
        Some(text) => rv.set(js_str(scope, &text).into()),
        None => rv.set_null(),
    }
}

fn random_bytes(scope: Scope, args: Args, mut rv: Ret) {
    let len = args.get(0).uint32_value(scope).unwrap_or(0).min(65_536);
    let mut bytes = vec![0; len as usize];
    if getrandom::fill(&mut bytes).is_err() {
        return throw_dom(scope, "OperationError", "no source of randomness");
    }
    if let Some(array) = byte_array(scope, bytes) {
        rv.set(array.into());
    }
}

// ----- questions to the embedder -----

/// `rect(node)`: `[x, y, width, height]` of the border box, or `undefined`.
fn layout_rect(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    if !state.is_connected(node) {
        return;
    }
    let view = state.view();
    let Some(rect) = shared.host.borrow_mut().layout_rect(&view, node) else {
        return;
    };
    let values = rect.map(|v| v8::Number::new(scope, v).into());
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `skipped(node)`: whether it is left out as it is far away.
fn skipped(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    if state.is_connected(node) {
        let view = state.view();
        rv.set_bool(shared.host.borrow_mut().is_skipped(&view, node));
    }
}

fn view_transition(scope: Scope, args: Args, mut rv: Ret) {
    let Some(phase) = to_text(scope, args.get(0)) else {
        return;
    };
    let elapsed = args.get(1).number_value(scope).unwrap_or_default();
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let result = shared
        .host
        .borrow_mut()
        .view_transition(&state.view(), &phase, elapsed);
    if let Some(running) = result {
        rv.set_bool(running);
    }
}

/// `computed(element, property)`: a resolved value, or `undefined`.
fn computed_style(scope: Scope, args: Args, mut rv: Ret) {
    let Some(property) = to_text(scope, args.get(1)) else {
        return;
    };
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    // Shapes can be measured wherever they are.
    if !state.is_connected(node) && !property.starts_with("-lean-svg ") {
        return;
    }
    let view = state.view();
    let value = shared
        .host
        .borrow_mut()
        .computed_style(&view, node, &property);
    if let Some(value) = value {
        rv.set(js_str(scope, &value).into());
    }
}

fn match_media(scope: Scope, args: Args, mut rv: Ret) {
    let Some(query) = to_text(scope, args.get(0)) else {
        return;
    };
    rv.set_bool(ffi::shared(scope).host.borrow_mut().match_media(&query));
}

/// The properties that `el.style` has, in no order.
static CSS_NAMES: &str = "\
    accent-color align-content align-items align-self all anchor-name anchor-scope animation animation-composition \
    animation-delay animation-direction animation-duration animation-fill-mode \
    animation-iteration-count animation-name animation-play-state animation-timeline \
    animation-timing-function appearance aspect-ratio backdrop-filter backface-visibility \
    background background-attachment background-blend-mode background-clip background-color \
    background-image background-origin background-position background-position-x \
    background-position-y background-repeat background-size block-size border border-block \
    border-block-color border-block-end border-block-start border-block-style \
    border-block-width border-bottom border-bottom-color border-bottom-left-radius \
    border-bottom-right-radius border-bottom-style border-bottom-width border-collapse \
    border-color border-image border-image-outset border-image-repeat border-image-slice \
    border-image-source border-image-width border-inline border-inline-color border-inline-end \
    border-inline-start border-inline-style border-inline-width border-left border-left-color \
    border-left-style border-left-width border-radius border-right border-right-color \
    border-right-style border-right-width border-spacing border-style border-top \
    border-top-color border-top-left-radius border-top-right-radius border-top-style \
    border-top-width border-width bottom box-shadow box-sizing break-after break-before \
    break-inside caption-side caret-color clear clip clip-path clip-rule color color-scheme \
    column-count column-fill column-gap column-rule column-rule-color column-rule-style \
    column-rule-width column-span column-width columns contain container container-name \
    container-type content content-visibility counter-increment counter-reset counter-set \
    cursor cx cy d direction display empty-cells fill fill-opacity fill-rule filter flex \
    flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap float font font-family \
    font-feature-settings font-kerning font-optical-sizing font-size font-size-adjust \
    font-stretch font-style font-synthesis font-variant font-variant-caps \
    font-variant-ligatures font-variant-numeric font-variation-settings font-weight \
    forced-color-adjust gap grid grid-area grid-auto-columns grid-auto-flow grid-auto-rows \
    grid-column grid-column-end grid-column-gap grid-column-start grid-gap grid-row \
    grid-row-end grid-row-gap grid-row-start grid-template grid-template-areas \
    grid-template-columns grid-template-rows height hyphens image-orientation image-rendering \
    inline-size inset inset-block inset-block-end inset-block-start inset-inline \
    inset-inline-end inset-inline-start isolation justify-content justify-items justify-self \
    left letter-spacing line-break line-height list-style list-style-image list-style-position \
    list-style-type margin margin-block margin-block-end margin-block-start margin-bottom \
    margin-inline margin-inline-end margin-inline-start margin-left margin-right margin-top \
    marker-end marker-mid marker-start \
    mask mask-image mask-position mask-repeat mask-size max-block-size max-height \
    max-inline-size max-width min-block-size min-height min-inline-size min-width \
    mix-blend-mode object-fit object-position offset opacity order orphans outline \
    outline-color outline-offset outline-style outline-width overflow overflow-anchor \
    overflow-wrap overflow-x overflow-y overscroll-behavior overscroll-behavior-x \
    overscroll-behavior-y padding padding-block padding-block-end padding-block-start \
    padding-bottom padding-inline padding-inline-end padding-inline-start padding-left \
    padding-right padding-top page-break-after page-break-before page-break-inside perspective \
    perspective-origin place-content place-items place-self pointer-events position position-anchor position-area position-try position-try-fallbacks position-try-order position-visibility quotes r \
    resize right rotate row-gap rx ry scale scroll-behavior scroll-margin scroll-margin-top \
    scroll-padding scroll-padding-top scroll-snap-align scroll-snap-stop scroll-snap-type \
    scrollbar-color scrollbar-gutter scrollbar-width shape-outside size speak stroke \
    stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit \
    stroke-opacity stroke-width tab-size table-layout text-align text-align-last text-anchor \
    text-decoration text-decoration-color text-decoration-line text-decoration-style \
    text-decoration-thickness text-emphasis text-indent text-justify text-orientation \
    text-overflow text-rendering text-shadow text-size-adjust text-transform \
    text-underline-offset text-wrap top touch-action transform transform-origin \
    transform-style transition transition-behavior transition-delay transition-duration \
    transition-property transition-timing-function translate unicode-bidi user-select \
    vector-effect vertical-align view-transition-name visibility white-space widows width \
    will-change word-break word-spacing word-wrap writing-mode x y z-index zoom \
    -webkit-appearance -webkit-backdrop-filter -webkit-box-orient -webkit-box-shadow \
    -webkit-font-smoothing -webkit-line-clamp -webkit-mask -webkit-mask-image \
    -webkit-overflow-scrolling -webkit-tap-highlight-color -webkit-text-fill-color \
    -webkit-text-security -webkit-text-size-adjust -webkit-text-stroke -webkit-transform -webkit-transition \
    -webkit-user-select \
    animation-range animation-range-end animation-range-start baseline-source block-ellipsis \
    border-block-end-color border-block-end-style border-block-end-width \
    border-block-start-color border-block-start-style border-block-start-width \
    border-end-end-radius border-end-start-radius border-inline-end-color \
    border-inline-end-style border-inline-end-width border-inline-start-color \
    border-inline-start-style border-inline-start-width border-start-end-radius \
    border-start-start-radius box-decoration-break contain-intrinsic-block-size \
    contain-intrinsic-height contain-intrinsic-inline-size contain-intrinsic-size \
    contain-intrinsic-width continue field-sizing font-language-override font-palette \
    font-synthesis-small-caps font-synthesis-style font-synthesis-weight \
    font-variant-alternates font-variant-east-asian font-variant-emoji font-variant-position font-width \
    hanging-punctuation hyphenate-character hyphenate-limit-chars line-clamp mask-border \
    mask-border-mode mask-border-outset mask-border-repeat mask-border-slice \
    mask-border-source mask-border-width mask-clip mask-composite mask-origin mask-type \
    max-lines offset-anchor offset-distance offset-path offset-position offset-rotate \
    overflow-block overflow-clip-margin overflow-inline overscroll-behavior-block \
    overscroll-behavior-inline print-color-adjust scroll-margin-block \
    scroll-margin-block-end scroll-margin-block-start scroll-margin-bottom \
    scroll-margin-inline scroll-margin-inline-end scroll-margin-inline-start \
    scroll-margin-left scroll-margin-right scroll-padding-block scroll-padding-block-end \
    scroll-padding-block-start scroll-padding-bottom scroll-padding-inline \
    scroll-padding-inline-end scroll-padding-inline-start scroll-padding-left \
    scroll-padding-right scroll-timeline scroll-timeline-axis scroll-timeline-name shape-image-threshold shape-margin text-box text-box-edge \
    text-box-trim text-combine-upright text-decoration-inset text-decoration-skip-ink \
    text-emphasis-color text-emphasis-position text-emphasis-style text-underline-position \
    text-wrap-mode text-wrap-style timeline-scope transform-box view-timeline view-timeline-axis \
    view-timeline-inset view-timeline-name white-space-collapse -webkit-animation \
    -webkit-border-radius -webkit-clip-path -webkit-filter -webkit-mask-position \
    -webkit-mask-repeat -webkit-mask-size -webkit-text-stroke-color \
    -webkit-text-stroke-width -webkit-transform-origin";

/// `cssNames()`: all of them, with spaces between.
fn css_names(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set(js_str(scope, CSS_NAMES).into());
}

/// `imageSize(img)`: `[width, height]` once the picture is there.
fn image_size(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let size = ffi::shared(scope).host.borrow_mut().image_size(node);
    if let Some((w, h)) = size {
        let values = [w, h].map(|v| v8::Integer::new_from_unsigned(scope, v).into());
        rv.set(v8::Array::new_with_elements(scope, &values).into());
    }
}

/// `imageSource(img)`: the URL that it has chosen.
fn image_source(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let source = ffi::shared(scope).host.borrow_mut().image_source(node);
    if let Some(source) = source {
        rv.set(js_str(scope, &source).into());
    }
}

// ----- mutation observers -----

/// `observe(id, node, options, names)`
fn observe(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let options = args.get(2).uint32_value(scope).unwrap_or(0);
    let names: Option<Vec<String>> = v8::Local::<v8::Array>::try_from(args.get(3)).ok().map(|a| {
        (0..list_length(a))
            .filter_map(|i| a.get_index(scope, i))
            .map(|v| v.to_rust_string_lossy(scope))
            .collect()
    });
    let Some(node) = node_arg(scope, args.get(1)) else {
        return;
    };
    let done = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let all: Vec<&str> = names.iter().flatten().map(String::as_str).collect();
        let ok = state.may_name(&all);
        if ok {
            let filter: Option<Vec<Atom>> =
                names.map(|names| names.iter().map(|n| state.doc.intern(n)).collect());
            state.observers.observe(id, node, options, filter);
        }
        ok
    };
    if !done {
        return throw_too_many_names(scope);
    }
    rv.set_bool(true);
}

fn disconnect(scope: Scope, args: Args, _rv: Ret) {
    if let Some(id) = args.get(0).uint32_value(scope) {
        ffi::shared(scope)
            .state
            .borrow_mut()
            .observers
            .disconnect(id);
    }
}

fn waiting(scope: Scope, _args: Args, mut rv: Ret) {
    let ids = ffi::shared(scope).state.borrow().observers.waiting();
    let ids: Vec<v8::Local<v8::Value>> = ids
        .into_iter()
        .map(|i| v8::Integer::new_from_unsigned(scope, i).into())
        .collect();
    rv.set(v8::Array::new_with_elements(scope, &ids).into());
}

/// `records(id)`: takes the records of an observer as arrays
/// `[kind, target, added, removed, previous, next, name, old,
/// namespace]`.
fn records(scope: Scope, args: Args, mut rv: Ret) {
    let Some(id) = args.get(0).uint32_value(scope) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let taken = state.observers.take(id);
    let mut out: Vec<v8::Local<v8::Value>> = Vec::with_capacity(taken.len());
    for (record, old) in taken {
        let null: v8::Local<v8::Value> = v8::null(scope).into();
        let mut node = |n: Option<NodeId>| -> v8::Local<v8::Value> {
            match n.and_then(|n| wrap(scope, state, n)) {
                Some(object) => object.into(),
                None => null,
            }
        };
        let target = node(Some(record.target));
        let mut fields = [null; 9];
        fields[1] = target;
        let kind = match &record.change {
            Change::Children {
                added,
                removed,
                previous,
                next,
            } => {
                let added: Vec<_> = added.iter().map(|&n| node(Some(n))).collect();
                let removed: Vec<_> = removed.iter().map(|&n| node(Some(n))).collect();
                fields[4] = node(*previous);
                fields[5] = node(*next);
                fields[2] = v8::Array::new_with_elements(scope, &added).into();
                fields[3] = v8::Array::new_with_elements(scope, &removed).into();
                0
            }
            Change::Attribute(name, space) => {
                fields[6] = js_name(scope, state.doc.atom_str(*name)).into();
                if let Some(space) = space {
                    fields[8] = js_name(scope, state.doc.atom_str(*space)).into();
                }
                1
            }
            Change::Text => 2,
        };
        fields[0] = v8::Integer::new(scope, kind).into();
        if let Some(old) = old {
            fields[7] = match old.as_ref() {
                OldValue::Text(text) => js_str(scope, text),
                OldValue::Units(units) => crate::strings::js_units(scope, units),
            }.into();
        }
        out.push(v8::Array::new_with_elements(scope, &fields).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

/// `defineElement(name)`: from now on, changes to elements with this name
/// reach the `reactions` hook.
fn define_element(scope: Scope, args: Args, _rv: Ret) {
    let Some(name) = to_text(scope, args.get(0)) else {
        return;
    };
    if !ffi::shared(scope).state.borrow_mut().may_name(&[&name]) {
        return throw_too_many_names(scope);
    }
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let name = state.doc.intern(&name);
    // Connectedness must be known before changes are judged by it.
    let root = state.doc.root();
    state.is_connected(root);
    if state.index.custom.insert(name) {
        state.record_shadow(ShadowChange::Defined { name });
    }
    state.selectors.element_defined();
}

/// `document.currentScript`
pub(crate) fn current_script(scope: Scope, args: Args, mut rv: Ret) {
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let script = state
        .current_script
        .filter(|_| this(&args) == Some(state.doc.root()))
        .filter(|&s| state.doc.kind(s) == Some(NodeKind::Element));
    return_node(scope, &mut rv, state, script);
}

#[cfg(test)]
mod tests {
    use super::decode_base64;

    #[test]
    fn forgiving_base64() {
        for (input, want) in [
            ("", Some("")),
            ("YQ==", Some("a")),
            ("YQ", Some("a")),
            (" Y W I= ", Some("ab")),
            ("YWJj", Some("abc")),
            ("Y", None),
            ("YQ=", None),
            ("Y*Jj", None),
        ] {
            let got = decode_base64(input.as_bytes());
            assert_eq!(got.as_deref(), want.map(str::as_bytes), "{input}");
        }
    }
}
