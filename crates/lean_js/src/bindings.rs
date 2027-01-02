//! The native half of the DOM API: templates and their callbacks.
//!
//! Callbacks are plain functions on prototype templates. A V8 signature checks
//! the receiver before a callback runs, and the receiver's internal field
//! gives the `NodeId` without a table lookup.

mod all;

use std::rc::Rc;

use lean_dom::{atoms, DomError, Namespace, NodeId, NodeKind};

use crate::collect::maybe_collect;
use crate::collections::{self, Key, Kind};
use crate::event_loop::{now, Call};
use crate::ffi::{self, Quick, Slot};
use crate::host::{
    ContentKind, FetchCache, FetchCredentials, FetchMode, FetchOptions, FetchRedirect,
    FetchRequest, LogLevel,
};
use crate::limits::{
    may_compile, may_name, reserve_nodes, throw_too_many_names, throw_too_many_nodes, TOO_MANY_NAMES, TOO_MUCH_SOURCE,
};
use crate::messages;
use crate::node::CloneError;
use crate::policy;
use crate::quick;
use crate::scripts::settle;
use crate::shadow;
use crate::snapshot;
use crate::selector::{Lookup, Place, SelectorList};
use crate::state::State;
use crate::strings::{js_name, js_str, js_units, lone_units, to_js_string, to_text, with_str, VALID_NAMES};
use crate::web;
use crate::workers;

pub(crate) type Scope<'a, 's, 'i> = &'a mut v8::PinScope<'s, 'i>;
pub(crate) type Args<'s> = v8::FunctionCallbackArguments<'s>;
pub(crate) type Ret<'s> = v8::ReturnValue<'s, v8::Value>;

/// Templates live as long as the isolate and serve all its contexts.
pub(crate) struct Templates {
    global: v8::Global<v8::ObjectTemplate>,
    natives: v8::Global<v8::ObjectTemplate>,
    /// Interfaces exposed on `window`, by name.
    interfaces: Vec<(&'static str, v8::Global<v8::FunctionTemplate>)>,
    document: v8::Global<v8::ObjectTemplate>,
    fragment: v8::Global<v8::ObjectTemplate>,
    shadow_root: v8::Global<v8::ObjectTemplate>,
    doctype: v8::Global<v8::ObjectTemplate>,
    text: v8::Global<v8::ObjectTemplate>,
    comment: v8::Global<v8::ObjectTemplate>,
    element: v8::Global<v8::ObjectTemplate>,
    html_element: v8::Global<v8::ObjectTemplate>,
    svg_element: v8::Global<v8::ObjectTemplate>,
    node_list: v8::Global<v8::ObjectTemplate>,
    html_collection: v8::Global<v8::ObjectTemplate>,
    html_all: v8::Global<v8::ObjectTemplate>,
}

/// The interfaces exposed on `window`, in the order `Templates::new` makes them.
const INTERFACE_NAMES: [&str; 16] = [
    "EventTarget",
    "Node",
    "Document",
    "DocumentFragment",
    "DocumentType",
    "CharacterData",
    "Text",
    "Comment",
    "Element",
    "HTMLElement",
    "SVGElement",
    "NodeList",
    "HTMLCollection",
    "HTMLAllCollection",
    "HTMLDocument",
    "ShadowRoot",
];

// ----- building templates -----

/// The function V8 calls for a native one: afterwards, with nothing borrowed
/// any more, it completes the interfaces of the wrappers that were made.
pub(crate) fn guarded<F>(
    callback: F,
) -> impl for<'a, 's, 'i> Fn(Scope<'a, 's, 'i>, Args<'s>, Ret<'s>) + Copy
where
    F: for<'a, 's, 'i> Fn(Scope<'a, 's, 'i>, Args<'s>, Ret<'s>) + Copy,
{
    move |scope: &mut v8::PinScope,
          args: v8::FunctionCallbackArguments,
          rv: v8::ReturnValue<v8::Value>| {
        if ffi::shared(scope).multi.get() {
            return crate::frames::routed(scope, args, rv, &callback);
        }
        ffi::shared(scope).working(|| callback(scope, args, rv));
        crate::html::complete(scope);
    }
}

/// A method that throws if it gets fewer arguments than `N`.
fn needing<const N: i32>(callback: impl Native) -> impl Native {
    move |scope: &mut v8::PinScope,
          args: v8::FunctionCallbackArguments,
          rv: v8::ReturnValue<v8::Value>| {
        if args.length() < N {
            return lacks_arguments(scope, N, args.length());
        }
        callback(scope, args, rv);
    }
}

#[cold]
fn lacks_arguments(scope: &mut v8::PinScope, needed: i32, present: i32) {
    let message = format!("at least {needed} arguments required, but only {present} present");
    throw_type_error(scope, &message);
}

/// Like [`guarded`], for functions that make no wrapper.
fn in_its_document<F>(
    callback: F,
) -> impl for<'a, 's, 'i> Fn(Scope<'a, 's, 'i>, Args<'s>, Ret<'s>) + Copy
where
    F: for<'a, 's, 'i> Fn(Scope<'a, 's, 'i>, Args<'s>, Ret<'s>) + Copy,
{
    move |scope: &mut v8::PinScope,
          args: v8::FunctionCallbackArguments,
          rv: v8::ReturnValue<v8::Value>| {
        if ffi::shared(scope).multi.get() {
            return crate::frames::routed(scope, args, rv, &callback);
        }
        ffi::shared(scope).working(|| callback(scope, args, rv));
    }
}

/// What a native function looks like, for the functions that register them.
pub(crate) trait Native:
    for<'a, 's, 'i> Fn(Scope<'a, 's, 'i>, Args<'s>, Ret<'s>) + Copy
{
}
impl<F: for<'a, 's, 'i> Fn(Scope<'a, 's, 'i>, Args<'s>, Ret<'s>) + Copy> Native for F {}

/// Adds members to the prototype of one interface.
struct Interface<'s> {
    template: v8::Local<'s, v8::FunctionTemplate>,
    proto: v8::Local<'s, v8::ObjectTemplate>,
    signature: v8::Local<'s, v8::Signature>,
}

/// Registers functions that have a quick version; see [`crate::quick`].
struct Quicker<'a, 's, Q>(&'a Interface<'s>, Q);

impl<'s, Q: Fn(Quick) -> Option<()> + Copy> Quicker<'_, 's, Q> {
    fn function(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        slow: impl Native,
        length: i32,
    ) -> v8::Local<'s, v8::FunctionTemplate> {
        match length {
            0 => self.raw(scope, slow, length),
            1 => self.raw(scope, needing::<1>(slow), length),
            _ => self.raw(scope, needing::<2>(slow), length),
        }
    }

    fn raw(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        slow: impl Native,
        length: i32,
    ) -> v8::Local<'s, v8::FunctionTemplate> {
        let callback = ffi::quick(self.1, guarded(slow));
        snapshot::record_raw(callback);
        self.0
            .build(scope, v8::FunctionTemplate::builder_raw(callback), length)
    }

    fn getter(&self, scope: &v8::PinScope<'s, '_, ()>, name: &str, get: impl Native) {
        let get = self.function(scope, get, 0);
        self.0.define(scope, name, get, None);
    }

    /// Of an accessor, only the getter is quick, unless it is one of these.
    fn accessor_with(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        get: impl Native,
        quick_set: impl Fn(Quick) -> Option<()> + Copy,
        set: impl Native,
    ) {
        let get = self.function(scope, get, 0);
        let set = self.0.quick(quick_set).function(scope, set, 1);
        self.0.define(scope, name, get, Some(set));
    }

    /// Of an accessor, only the getter is quick.
    fn accessor(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        get: impl Native,
        set: impl Native,
    ) {
        let get = self.function(scope, get, 0);
        let set = self.0.function(scope, set, 1);
        self.0.define(scope, name, get, Some(set));
    }

    fn method(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        length: i32,
        callback: impl Native,
    ) {
        let function = self.function(scope, callback, length);
        self.0
            .proto
            .set(js_name(scope, name).into(), function.into());
    }
}

/// Registers functions without [`guarded`]; see [`Interface::pure`].
struct Pure<'a, 's>(&'a Interface<'s>);

impl<'s> Pure<'_, 's> {
    fn getter(&self, scope: &v8::PinScope<'s, '_, ()>, name: &str, get: impl Native) {
        let get = self.0.unguarded(scope, get, 0);
        self.0.define(scope, name, get, None);
    }

    fn method(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        length: i32,
        callback: impl Native,
    ) {
        let function = self.0.unguarded(scope, callback, length);
        self.0
            .proto
            .set(js_name(scope, name).into(), function.into());
    }
}

impl<'s> Interface<'s> {
    /// For functions that never make a wrapper, and so leave nothing to do
    /// once they are done.
    fn pure(&self) -> Pure<'_, 's> {
        Pure(self)
    }

    /// For functions that `quick` often answers.
    fn quick<Q: Fn(Quick) -> Option<()> + Copy>(&self, quick: Q) -> Quicker<'_, 's, Q> {
        Quicker(self, quick)
    }

    fn new(
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        parent: Option<&Interface<'s>>,
        fields: usize,
    ) -> Self {
        snapshot::record_function(construct_event_target);
        snapshot::record_function(construct_html_element);
        snapshot::record_function(construct_node::<1>);
        snapshot::record_function(construct_node::<2>);
        snapshot::record_function(construct_node::<3>);
        snapshot::record_function(construct_node::<4>);
        snapshot::record_function(illegal_constructor);
        // The numbers are those `construct` in the prelude knows.
        let template = match name {
            "EventTarget" => v8::FunctionTemplate::new(scope, construct_event_target),
            "HTMLElement" => v8::FunctionTemplate::new(scope, construct_html_element),
            "Text" => v8::FunctionTemplate::new(scope, construct_node::<1>),
            "Comment" => v8::FunctionTemplate::new(scope, construct_node::<2>),
            "DocumentFragment" => v8::FunctionTemplate::new(scope, construct_node::<3>),
            "Document" => v8::FunctionTemplate::new(scope, construct_node::<4>),
            _ => v8::FunctionTemplate::new(scope, illegal_constructor),
        };
        template.set_class_name(js_name(scope, name));
        template
            .instance_template(scope)
            .set_internal_field_count(fields);
        if let Some(parent) = parent {
            template.inherit(parent.template);
        }
        Interface {
            template,
            proto: template.prototype_template(scope),
            signature: v8::Signature::new(scope, template),
        }
    }

    fn function(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        callback: impl Native,
        length: i32,
    ) -> v8::Local<'s, v8::FunctionTemplate> {
        match length {
            0 => self.made(scope, guarded(callback), length),
            1 => self.made(scope, guarded(needing::<1>(callback)), length),
            _ => self.made(scope, guarded(needing::<2>(callback)), length),
        }
    }

    fn unguarded(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        callback: impl Native,
        length: i32,
    ) -> v8::Local<'s, v8::FunctionTemplate> {
        match length {
            0 => self.made(scope, in_its_document(callback), length),
            1 => self.made(scope, in_its_document(needing::<1>(callback)), length),
            _ => self.made(scope, in_its_document(needing::<2>(callback)), length),
        }
    }

    fn made(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        callback: impl Native,
        length: i32,
    ) -> v8::Local<'s, v8::FunctionTemplate> {
        snapshot::record_function(callback);
        self.build(scope, v8::FunctionTemplate::builder(callback), length)
    }

    fn build(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        builder: v8::FunctionBuilder<'s, v8::FunctionTemplate>,
        length: i32,
    ) -> v8::Local<'s, v8::FunctionTemplate> {
        builder
            .signature(self.signature)
            .length(length)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
    }

    fn method(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        length: i32,
        callback: impl Native,
    ) {
        let f = self.function(scope, callback, length);
        self.proto.set(js_name(scope, name).into(), f.into());
    }

    fn getter(&self, scope: &v8::PinScope<'s, '_, ()>, name: &str, get: impl Native) {
        let get = self.function(scope, get, 0);
        self.define(scope, name, get, None);
    }

    fn accessor(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        get: impl Native,
        set: impl Native,
    ) {
        let get = self.function(scope, get, 0);
        let set = self.function(scope, set, 1);
        self.define(scope, name, get, Some(set));
    }

    fn define(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
        name: &str,
        get: v8::Local<'s, v8::FunctionTemplate>,
        set: Option<v8::Local<'s, v8::FunctionTemplate>>,
    ) {
        let name = js_name(scope, name).into();
        self.proto
            .set_accessor_property(name, Some(get), set, v8::PropertyAttribute::NONE);
    }

    fn instance(&self, scope: &v8::PinScope<'s, '_, ()>) -> v8::Global<v8::ObjectTemplate> {
        v8::Global::new(scope, self.template.instance_template(scope))
    }
}

/// Members shared by `Document`, `DocumentFragment` and `Element`.
fn parent_node<'s>(scope: &v8::PinScope<'s, '_, ()>, i: &Interface<'s>) {
    i.quick(quick::children).getter(scope, "children", children);
    i.getter(scope, "childElementCount", child_element_count);
    i.quick(quick::first_element_child)
        .getter(scope, "firstElementChild", first_element_child);
    i.quick(quick::last_element_child)
        .getter(scope, "lastElementChild", last_element_child);
    i.method(scope, "querySelector", 1, query_selector);
    i.method(scope, "querySelectorAll", 1, query_selector_all);
}

impl Templates {
    pub fn new(scope: &v8::PinScope<'_, '_, ()>) -> Templates {
        let s = scope;
        let event_target = Interface::new(s, "EventTarget", None, 1);

        let node = Interface::new(s, "Node", Some(&event_target), 1);
        node.quick(quick::node_type)
            .getter(s, "nodeType", node_type);
        node.quick(quick::node_name)
            .getter(s, "nodeName", node_name);
        node.quick(quick::data)
            .accessor(s, "nodeValue", data, set_data);
        node.quick(quick::text_content).accessor_with(
            s,
            "textContent",
            text_content,
            quick::set_text_content,
            set_text_content,
        );
        node.quick(quick::parent)
            .getter(s, "parentNode", parent_node_getter);
        node.quick(quick::parent_element)
            .getter(s, "parentElement", parent_element);
        node.quick(quick::child_nodes)
            .getter(s, "childNodes", child_nodes);
        node.quick(quick::first_child)
            .getter(s, "firstChild", first_child);
        node.quick(quick::last_child)
            .getter(s, "lastChild", last_child);
        node.quick(quick::previous_sibling)
            .getter(s, "previousSibling", previous_sibling);
        node.quick(quick::next_sibling)
            .getter(s, "nextSibling", next_sibling);
        node.quick(quick::owner_document)
            .getter(s, "ownerDocument", owner_document);
        node.quick(quick::is_connected)
            .getter(s, "isConnected", is_connected);
        node.method(s, "appendChild", 1, append_child);
        node.method(s, "insertBefore", 2, insert_before);
        node.method(s, "removeChild", 1, remove_child);
        node.method(s, "replaceChild", 2, replace_child);
        node.pure().method(s, "contains", 1, contains);
        node.quick(quick::has_child_nodes)
            .method(s, "hasChildNodes", 0, has_child_nodes);
        node.method(s, "getRootNode", 0, shadow::get_root_node);
        node.method(s, "cloneNode", 0, clone_node);

        let document = Interface::new(s, "Document", Some(&node), 1);
        parent_node(s, &document);
        document
            .quick(quick::document_element)
            .getter(s, "documentElement", document_element);
        document.getter(s, "head", head);
        document.quick(quick::body).getter(s, "body", body);
        document.accessor(s, "title", title, set_title);
        document.getter(s, "readyState", ready_state);
        document.getter(s, "currentScript", web::current_script);
        document.getter(s, "compatMode", compat_mode);
        document.getter(s, "URL", document_url);
        document.getter(s, "documentURI", document_url);
        document.method(s, "createElement", 1, create_element);
        document.method(s, "createElementNS", 2, create_element_ns);
        document.method(s, "createTextNode", 1, create_text_node);
        document.method(s, "createComment", 1, create_comment);
        document.method(s, "createDocumentFragment", 0, create_document_fragment);
        document
            .quick(quick::get_element_by_id)
            .method(s, "getElementById", 1, get_element_by_id);
        document.method(s, "getElementsByTagName", 1, get_elements_by_tag_name);
        document.method(s, "getElementsByClassName", 1, get_elements_by_class_name);

        let fragment = Interface::new(s, "DocumentFragment", Some(&node), 1);
        parent_node(s, &fragment);
        fragment.method(s, "getElementById", 1, get_element_by_id);
        // The prelude adds the members, as most pages use none of them.
        let shadow_root = Interface::new(s, "ShadowRoot", Some(&fragment), 1);

        let doctype = Interface::new(s, "DocumentType", Some(&node), 1);
        doctype.getter(s, "name", node_name);
        doctype.method(s, "remove", 0, remove);

        let chardata = Interface::new(s, "CharacterData", Some(&node), 1);
        chardata
            .quick(quick::data)
            .accessor(s, "data", data, set_data);
        chardata.pure().getter(s, "length", data_length);
        chardata.quick(quick::next_element_sibling).getter(
            s,
            "nextElementSibling",
            next_element_sibling,
        );
        chardata.quick(quick::previous_element_sibling).getter(
            s,
            "previousElementSibling",
            previous_element_sibling,
        );
        chardata.method(s, "remove", 0, remove);
        let text = Interface::new(s, "Text", Some(&chardata), 1);
        let comment = Interface::new(s, "Comment", Some(&chardata), 1);

        let element = Interface::new(s, "Element", Some(&node), 1);
        parent_node(s, &element);
        element
            .quick(quick::node_name)
            .getter(s, "tagName", node_name);
        element
            .quick(quick::local_name)
            .getter(s, "localName", local_name);
        element.pure().getter(s, "namespaceURI", namespace_uri);
        element.quick(quick::id).accessor(s, "id", id, set_id);
        element
            .quick(quick::class_name)
            .accessor(s, "className", class_name, set_class_name);
        element
            .quick(quick::get_attribute)
            .method(s, "getAttribute", 1, get_attribute);
        // For the prelude, which takes it away.
        element
            .quick(quick::own_attribute)
            .method(s, "own attribute", 1, own_attribute);
        element
            .quick(quick::set_attribute)
            .method(s, "setAttribute", 2, set_attribute);
        element
            .quick(quick::set_own_attribute)
            .method(s, "set own attribute", 2, set_own_attribute);
        element.method(s, "removeAttribute", 1, remove_attribute);
        element
            .quick(quick::has_attribute)
            .method(s, "hasAttribute", 1, has_attribute);
        element
            .quick(quick::has_attributes)
            .method(s, "hasAttributes", 0, has_attributes);
        element.method(s, "getAttributeNames", 0, get_attribute_names);
        element.quick(quick::next_element_sibling).getter(
            s,
            "nextElementSibling",
            next_element_sibling,
        );
        element.quick(quick::previous_element_sibling).getter(
            s,
            "previousElementSibling",
            previous_element_sibling,
        );
        element.accessor(s, "innerHTML", inner_html, web::set_inner_html);
        element.accessor(s, "outerHTML", outer_html, web::set_outer_html);
        element.method(s, "matches", 1, matches);
        element.method(s, "closest", 1, closest);
        element.method(s, "remove", 0, remove);
        element.method(s, "getElementsByTagName", 1, get_elements_by_tag_name);
        element.method(s, "getElementsByClassName", 1, get_elements_by_class_name);
        let html_element = Interface::new(s, "HTMLElement", Some(&element), 1);
        let svg_element = Interface::new(s, "SVGElement", Some(&element), 1);

        // What the document is an instance of; it adds nothing.
        let html_document = Interface::new(s, "HTMLDocument", Some(&document), 1);
        let instance = html_document.template.instance_template(s);
        // Only asked for what neither the document nor its prototypes have.
        let handler = v8::NamedPropertyHandlerConfiguration::new()
            .getter(crate::events::document_named)
            .query(crate::events::document_named_query)
            .flags(
                v8::PropertyHandlerFlags::NON_MASKING
                    | v8::PropertyHandlerFlags::ONLY_INTERCEPT_STRINGS,
            );
        instance.set_named_property_handler(handler);
        window_property(s, document.template, None);

        let node_list = collection(s, "NodeList");
        let html_collection = collection(s, "HTMLCollection");
        let html_all = collection(s, "HTMLAllCollection");
        let instance = html_all.template.instance_template(s);
        let caller = guarded(all::item);
        snapshot::record_function(caller);
        instance.set_call_as_function_handler(caller, None);
        ffi::mark_undetectable(instance);
        snapshot::record_named_reading(
            crate::events::document_named,
            crate::events::document_named_query,
        );
        snapshot::record_named_reading(
            crate::events::form_control,
            crate::events::form_control_query,
        );
        snapshot::record_indexed_writing(
            crate::events::control_at,
            crate::events::control_at_query,
            crate::events::set_option_at,
        );
        snapshot::record_named(
            named_getter,
            named_setter,
            named_query,
            named_deleter,
            named_enumerator,
            named_definer,
        );
        for interface in [&html_collection, &html_all] {
            let flags = v8::PropertyHandlerFlags::NON_MASKING
                | v8::PropertyHandlerFlags::ONLY_INTERCEPT_STRINGS;
            interface.method(s, "namedItem", 1, named_item);
            let handler = v8::NamedPropertyHandlerConfiguration::new()
                .getter(named_getter)
                .setter(named_setter)
                .query(named_query)
                .deleter(named_deleter)
                .enumerator(named_enumerator)
                .definer(named_definer)
                .flags(flags);
            interface
                .template
                .instance_template(s)
                .set_named_property_handler(handler);
        }

        let natives = v8::ObjectTemplate::new(s);
        // Every object from a template has a field, see `ffi::is_wrapper`.
        natives.set_internal_field_count(1);
        let global = v8::ObjectTemplate::new(s);
        all_natives(s, Natives { template: natives, group: 0 });
        window_functions(s, global);

        let interfaces = [
            &event_target,
            &node,
            &document,
            &fragment,
            &doctype,
            &chardata,
            &text,
            &comment,
            &element,
            &html_element,
            &svg_element,
            &node_list,
            &html_collection,
            &html_all,
            &html_document,
            &shadow_root,
        ]
        .iter()
        .zip(INTERFACE_NAMES)
        .map(|(i, name)| (name, v8::Global::new(s, i.template)))
        .collect();
        Templates {
            global: v8::Global::new(s, global),
            natives: v8::Global::new(s, natives),
            interfaces,
            document: html_document.instance(s),
            fragment: fragment.instance(s),
            shadow_root: shadow_root.instance(s),
            doctype: doctype.instance(s),
            text: text.instance(s),
            comment: comment.instance(s),
            element: element.instance(s),
            html_element: html_element.instance(s),
            svg_element: svg_element.instance(s),
            node_list: node_list.instance(s),
            html_collection: html_collection.instance(s),
            html_all: html_all.instance(s),
        }
    }

    /// Adds every template to the isolate's snapshot, in the order
    /// [`Templates::load`] reads them back.
    pub fn store(&self, scope: &mut v8::PinScope<'_, '_, ()>) {
        macro_rules! put {
            ($($g:expr),* $(,)?) => {$({
                let local = v8::Local::new(scope, $g);
                scope.add_isolate_data(local);
            })*};
        }
        put!(&self.global, &self.natives);
        for (_, template) in &self.interfaces {
            put!(template);
        }
        put!(
            &self.document,
            &self.fragment,
            &self.shadow_root,
            &self.doctype,
            &self.text,
            &self.comment,
            &self.element,
            &self.html_element,
            &self.svg_element,
            &self.node_list,
            &self.html_collection,
            &self.html_all,
        );
    }

    /// The templates a snapshot holds; the isolate must have been made from it.
    pub fn load(scope: &mut v8::PinScope<'_, '_>) -> Option<Templates> {
        let next = std::cell::Cell::new(0usize);
        macro_rules! get {
            ($t:ty) => {{
                let local = scope
                    .get_isolate_data_from_snapshot_once::<$t>(next.replace(next.get() + 1))
                    .ok()?;
                v8::Global::new(scope, local)
            }};
        }
        let global = get!(v8::ObjectTemplate);
        let natives = get!(v8::ObjectTemplate);
        let interfaces = INTERFACE_NAMES
            .iter()
            .map(|&name| Some((name, get!(v8::FunctionTemplate))))
            .collect::<Option<Vec<_>>>()?;
        Some(Templates {
            global,
            natives,
            interfaces,
            document: get!(v8::ObjectTemplate),
            fragment: get!(v8::ObjectTemplate),
            shadow_root: get!(v8::ObjectTemplate),
            doctype: get!(v8::ObjectTemplate),
            text: get!(v8::ObjectTemplate),
            comment: get!(v8::ObjectTemplate),
            element: get!(v8::ObjectTemplate),
            html_element: get!(v8::ObjectTemplate),
            svg_element: get!(v8::ObjectTemplate),
            node_list: get!(v8::ObjectTemplate),
            html_collection: get!(v8::ObjectTemplate),
            html_all: get!(v8::ObjectTemplate),
        })
    }

    pub fn global<'s>(
        &self,
        scope: &v8::PinScope<'s, '_, ()>,
    ) -> v8::Local<'s, v8::ObjectTemplate> {
        v8::Local::new(scope, &self.global)
    }

    /// Defines the interfaces on `window` and returns the object with the
    /// native functions the prelude uses.
    pub fn install<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        window: v8::Local<v8::Object>,
    ) -> Option<v8::Local<'s, v8::Object>> {
        for (name, template) in &self.interfaces {
            let function = v8::Local::new(scope, template).get_function(scope)?;
            window.define_own_property(
                scope,
                js_name(scope, name).into(),
                function.into(),
                v8::PropertyAttribute::DONT_ENUM,
            )?;
        }
        crate::html::install(scope, window)?;
        v8::Local::new(scope, &self.natives).new_instance(scope)
    }

    /// One of the interfaces on `window`.
    pub fn function(&self, name: &str) -> Option<&v8::Global<v8::FunctionTemplate>> {
        self.interfaces.iter().find(|i| i.0 == name).map(|i| &i.1)
    }

    /// Templates for one of the interfaces below `Element`.
    pub fn element_interface(
        &self,
        scope: &v8::PinScope<'_, '_, ()>,
        name: &str,
        parent: Option<v8::Global<v8::FunctionTemplate>>,
    ) -> (
        v8::Global<v8::FunctionTemplate>,
        v8::Global<v8::ObjectTemplate>,
    ) {
        // Classes of customized built-in elements are made from these.
        let template = match name.strip_prefix("HTML") {
            Some(rest) if rest.ends_with("Element") => {
                let name = js_name(scope, name);
                v8::FunctionTemplate::builder(construct_html_element)
                    .data(name.into())
                    .build(scope)
            }
            _ => v8::FunctionTemplate::new(scope, illegal_constructor),
        };
        template.set_class_name(js_name(scope, name));
        if let Some(parent) = parent {
            template.inherit(v8::Local::new(scope, parent));
        }
        let instance = template.instance_template(scope);
        instance.set_internal_field_count(1);
        if matches!(name, "HTMLIFrameElement" | "HTMLFrameElement") {
            window_property(scope, template, Some(name == "HTMLIFrameElement"));
        }
        if name == "HTMLFormElement" {
            // Only asked for what neither the form nor its prototypes have.
            let handler = v8::NamedPropertyHandlerConfiguration::new()
                .getter(crate::events::form_control)
                .query(crate::events::form_control_query)
                .flags(
                    v8::PropertyHandlerFlags::NON_MASKING
                        | v8::PropertyHandlerFlags::ONLY_INTERCEPT_STRINGS,
                );
            instance.set_named_property_handler(handler);
            let handler = v8::IndexedPropertyHandlerConfiguration::new()
                .getter(crate::events::control_at)
                .query(crate::events::control_at_query);
            instance.set_indexed_property_handler(handler);
        }
        if name == "HTMLSelectElement" {
            let handler = v8::IndexedPropertyHandlerConfiguration::new()
                .getter(crate::events::control_at)
                .setter(crate::events::set_option_at)
                .query(crate::events::control_at_query);
            instance.set_indexed_property_handler(handler);
        }
        (
            v8::Global::new(scope, template),
            v8::Global::new(scope, instance),
        )
    }
}

/// See [`crate::frames::window_of`].
fn window_property<'s>(
    scope: &v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    iframe: Option<bool>,
) {
    // Lazy element templates are distinct in sibling documents. Check the
    // actual wrapped node in window_of, so a borrowed getter works there too.
    let builder = v8::FunctionTemplate::builder(crate::frames::window_of);
    let (name, builder) = match iframe {
        Some(flag) => (
            "contentWindow",
            builder.data(v8::Boolean::new(scope, flag).into()),
        ),
        None => (
            "defaultView",
            builder.signature(v8::Signature::new(scope, template)),
        ),
    };
    let getter = builder
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    template.prototype_template(scope).set_accessor_property(
        js_name(scope, name).into(),
        Some(getter),
        None,
        v8::PropertyAttribute::NONE,
    );
}

fn collection<'s>(scope: &v8::PinScope<'s, '_, ()>, name: &str) -> Interface<'s> {
    let i = Interface::new(scope, name, None, collections::FIELDS);
    i.quick(quick::length)
        .getter(scope, "length", collection_length);
    if name == "HTMLAllCollection" {
        i.method(scope, "item", 0, all::item);
    } else {
        i.method(scope, "item", 1, collection_item);
    }
    snapshot::record_indexed(indexed_getter, indexed_query, indexed_enumerator);
    let handler = v8::IndexedPropertyHandlerConfiguration::new()
        .getter(indexed_getter)
        .query(indexed_query)
        .enumerator(indexed_enumerator);
    i.template
        .instance_template(scope)
        .set_indexed_property_handler(handler);
    i
}

/// An object with functions for the prelude that is being made, and which of
/// the groups of `RARE` it is for; all others are group 0.
#[derive(Clone, Copy)]
pub(crate) struct Natives<'s> {
    pub template: v8::Local<'s, v8::ObjectTemplate>,
    group: u32,
}

/// The group of parts that have all their functions.
const ALL: u32 = u32::MAX;

/// Functions that most pages do not need. Each costs 170 bytes in every
/// document, so they are made in groups, when the prelude asks for one with
/// `rare(group)`.
const RARE: &[(u32, &str)] = &[
    (
        5,
        "doctype doctypePart byNamespace nodeOf serializeXml instructionTarget attributeUri \
         setAttributeNS parseDocument openDocument closeDocument write writeKind runUrl \
         codeLike normalize equal moveBefore splitText elementSet walk iterate iterator \
         iteratorAt getHTML shadowHosts rootInfo assignSlot assigned attachShadow composedPath",
    ),
    (
        6,
        "closePort startPort ports posted post broadcast join leave lockOrder worker terminate import \
         isModule workletMode send close shareBlob chosenFiles filesSet postFiles readFile service",
    ),
    (
        7,
        "edit highlight rangeGet rangeInsert rangeNew rangeOrder rangePoint rangeRects rangeSet rangeTake \
         select selection selectionHas",
    ),
    (
        8,
        "player playing media imageSize imageSource fullscreen fontsLoading scriptFont fontsFor watchSight watchSize unwatch \
         watches pointer scrollIntoView elementsAt idleTime activation atob btoa \
         random allowsTypes typesViolated forceAsync setScriptText trustSource typesLevel isHandler adoptSheets linkSheet setLinkSheet isOf nameIs registerProperty windowContact openWindow dialog maySteer mayOpen historyGo historyPush \
         historyLength permission compileNamed compilePiece compileEnd",
    ),
    (9, "preludeName"),
];

fn group_of(name: &str) -> u32 {
    let has = |(_, names): &&(u32, &str)| names.split(' ').any(|n| n == name);
    RARE.iter().find(has).map_or(0, |r| r.0)
}

/// Adds a function to the object only the prelude sees. It is no constructor,
/// which would take an object for its prototype.
pub(crate) fn add_native(
    s: &v8::PinScope<'_, '_, ()>,
    natives: Natives,
    name: &str,
    callback: impl Native,
) {
    if natives.group != ALL && natives.group != group_of(name) {
        return;
    }
    let callback = guarded(callback);
    snapshot::record_function(callback);
    let mut f = v8::FunctionTemplate::builder(callback).constructor_behavior(v8::ConstructorBehavior::Throw);
    if !ABOUT_A_NODE.contains(&name) {
        f = f.data(at_home_only(s));
    }
    natives.template.set(js_name(s, name).into(), f.build(s).into());
}

/// The native functions of the prelude that are about their first argument, a
/// node, and work in the document of it. All others work in the document of
/// the prelude that calls them, whatever they are given: what they change is
/// there. That has to be said here and not left to the arguments, which may be
/// whatever a page wants.
#[rustfmt::skip]
const ABOUT_A_NODE: &[&str] = &[
    // The document
    "byName", "contentType", "encoding", "madeBy", "adopt", "adoptSheets", "write", "writeKind", "mayOpen",
    "openDocument", "closeDocument",
    // Trees
    "byNamespace", "customElements", "doctypePart", "elementSet", "equal", "instructionTarget", "moveBefore",
    "nodeList", "normalize", "position", "replaceData", "serializeXml", "splitText", "templateContent", "walk",
    // Text that becomes script or markup
    "attributeNS", "attributeUri", "fragment", "getHTML", "handler", "insertMarkup", "isOf", "nameIs", "nonce",
    "prefix", "setAttributeNS", "setMarkup", "forceAsync", "setScriptText", "setStyle", "sheetText", "linkSheet", "setLinkSheet",
    // Shadow trees
    "assignSlot", "assigned", "assignedSlot", "attachShadow", "composedEvent", "composedPath", "eventPath",
    "retarget", "rootInfo", "shadowRoot",
    // Frames and forms
    "radioVersion", "chosenFiles", "currentValue", "filesSet", "frameDocument", "globalOf", "nodeKind", "setCurrentValue", "submitForm",
    // Layout and media
    "computed", "imageSize", "imageSource", "list", "offset", "offsetParent", "offsetSize", "playing", "rect", "scrollBox",
    "scrollIntoView", "scrollTo", "setTop", "skipped", "start", "zoomOf",
];

/// What [`crate::frames::routed`] finds with a function that has nothing to do
/// with the document of its receiver or arguments.
fn at_home_only<'s>(s: &v8::PinScope<'s, '_, ()>) -> v8::Local<'s, v8::Value> {
    v8::Boolean::new(s, true).into()
}

/// `native.part(number)`: an object with functions that few pages use, so that
/// the others do without them.
fn native_part(scope: Scope, args: Args, mut rv: Ret) {
    let template = v8::ObjectTemplate::new(scope);
    template.set_internal_field_count(1);
    let natives = Natives {
        template,
        group: ALL,
    };
    match args.get(0).uint32_value(scope) {
        Some(10) => crate::audio::natives_into(scope, natives),
        Some(11) => crate::calls::natives_into(scope, natives),
        Some(12) => crate::capture::natives_into(scope, natives),
        Some(group @ 5..) => all_natives(scope, Natives { template, group }),
        Some(0) => crate::idb::natives_into(scope, natives),
        Some(1) => crate::canvas::natives_into(scope, natives),
        Some(2) => crate::sockets::natives_into(scope, natives),
        Some(4) => crate::animations::natives_into(scope, natives),
        _ => crate::crypto::natives_into(scope, natives),
    }
    if let Some(part) = template.new_instance(scope) {
        rv.set(part.into());
    }
}

fn all_natives(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    natives_into(s, natives);
    web::natives_into(s, natives);
    shadow::natives_into(s, natives);
    crate::streams::natives_into(s, natives);
    crate::compiles::natives_into(s, natives);
    crate::layout::natives_into(s, natives);
    crate::frames::natives_into(s, natives);
    crate::files::natives_into(s, natives);
    crate::writing::natives_into(s, natives);
    crate::events::natives_into(s, natives);
    crate::media::natives_into(s, natives);
    workers::service::natives_into(s, natives);
}

/// Functions only the prelude sees.
fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    use add_native as add;
    add(s, natives, "eventPath", event_path);
    add(s, natives, "part", native_part);
    add(s, natives, "drawsCanvas", crate::canvas::draws_canvas);
    add(s, natives, "drawsWebGL", crate::webgl::draws_webgl);
    add(s, natives, "cssValue", crate::animations::css_value);
    add(s, natives, "registerProperty", crate::animations::register_property);
    if natives.group == 0 {
        let class_token = ffi::quick(quick::class_token, guarded(class_token));
        snapshot::record_raw(class_token);
        natives.template.set(
            js_name(s, "classToken").into(),
            v8::FunctionTemplate::builder_raw(class_token)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(s)
                .into(),
        );
    }
    crate::ranges::natives_into(s, natives);
    crate::highlights::natives_into(s, natives);
    crate::editing::natives_into(s, natives);
    add(s, natives, "nodeOf", create_xml_node);
    add(s, natives, "byNamespace", by_namespace);
    add(s, natives, "nodeList", node_list);
    add(s, natives, "byName", by_name);
    add(s, natives, "radioVersion", radio_version);
    add(s, natives, "elementSet", element_set);
    add(s, natives, "selectorText", selector_text);
    add(s, natives, "serializeXml", serialize_xml);
    add(s, natives, "instructionTarget", instruction_target);
    add(s, natives, "prefix", element_prefix);
    add(s, natives, "attributeNS", attribute_ns);
    add(s, natives, "setAttributeNS", set_attribute_ns);
    add(s, natives, "attributeUri", attribute_uri);
    add(s, natives, "log", log);
    add(s, natives, "tellHost", crate::media::tell_host);
    add(s, natives, "report", report_error);
    add(s, natives, "fetch", start_fetch);
    add(s, natives, "environment", environment);
    add(s, natives, "online", online);
    add(s, natives, "hooks", set_hooks);
    add(s, natives, "provide", crate::html::provide);
    add(s, natives, "preludeName", prelude_name);
    add(s, natives, "now", performance_now);
    add(s, natives, "runs", crate::event_loop::runs);
    add(s, natives, "unixTime", unix_time);
    add(s, natives, "idleTime", idle_time);
    add(s, natives, "reportsPerformance", reports_performance);
    add(s, natives, "handler", compile_handler);
    add(s, natives, "runUrl", run_javascript_url);
    add(s, natives, "nonce", element_nonce);
    add(s, natives, "encoding", encoding);
    add(s, natives, "contentType", content_type);
    add(s, natives, "codeLike", policy::code_like);
    add(s, natives, "allowsTypes", policy::allows_types);
    add(s, natives, "typesLevel", policy::types_level);
    add(s, natives, "typesViolated", policy::types_violated);
    add(s, natives, "forceAsync", force_async);
    add(s, natives, "setScriptText", set_script_text);
    add(s, natives, "isHandler", is_handler);
    add(s, natives, "handlerNames", handler_names);
    add(s, natives, "trustSource", policy::trust_source);
    add(s, natives, "isOf", is_of);
    add(s, natives, "nameIs", name_is);
    add(s, natives, "setStyle", set_style);
    add(s, natives, "sheetText", set_sheet_text);
    add(s, natives, "cookie", cookie);
    add(s, natives, "kind", kind_of);
    add(s, natives, "workletMode", worklet_mode);
    add(s, natives, "isModule", is_module_worker);
    add(s, natives, "task", queue_task);
    add(s, natives, "clone", clone_value);
    add(s, natives, "ports", port_pair);
    add(s, natives, "startPort", start_port);
    add(s, natives, "closePort", close_port);
    add(s, natives, "send", send_message);
    add(s, natives, "join", join_channel);
    add(s, natives, "leave", leave_channel);
    add(s, natives, "broadcast", broadcast);
    add(s, natives, "lockOrder", crate::locks::order);
    add(s, natives, "worker", create_worker);
    add(s, natives, "terminate", terminate_worker);
    add(s, natives, "import", import_script);
    add(s, natives, "shareBlob", share_blob);
    add(s, natives, "close", close_worker);
}

fn window_functions(s: &v8::PinScope<'_, '_, ()>, global: v8::Local<v8::ObjectTemplate>) {
    fn add(
        s: &v8::PinScope<'_, '_, ()>,
        global: v8::Local<v8::ObjectTemplate>,
        name: &str,
        length: i32,
        callback: impl Native,
    ) {
        let callback = guarded(callback);
        snapshot::record_function(callback);
        let f = v8::FunctionTemplate::builder(callback)
            .length(length)
            .data(at_home_only(s))
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(s);
        global.set(js_name(s, name).into(), f.into());
    }
    add(s, global, "setTimeout", 1, set_timeout);
    add(s, global, "setInterval", 1, set_interval);
    add(s, global, "clearTimeout", 0, clear_timer);
    add(s, global, "clearInterval", 0, clear_timer);
    add(s, global, "queueMicrotask", 1, queue_microtask);
    add(
        s,
        global,
        "requestAnimationFrame",
        1,
        request_animation_frame,
    );
    add(s, global, "cancelAnimationFrame", 1, cancel_animation_frame);
    add(
        s,
        global,
        "webkitRequestAnimationFrame",
        1,
        request_animation_frame,
    );
    add(
        s,
        global,
        "webkitCancelAnimationFrame",
        1,
        cancel_animation_frame,
    );
}

// ----- wrappers -----

/// The wrapper of a node, created on first use.
#[inline]
pub(crate) fn wrap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: &mut State,
    node: NodeId,
) -> Option<v8::Local<'s, v8::Object>> {
    if let Some(known) = state.wrappers.get(node) {
        return Some(known.local(scope));
    }
    new_wrapper(scope, state, node)
}

fn new_wrapper<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: &mut State,
    node: NodeId,
) -> Option<v8::Local<'s, v8::Object>> {
    let t = ffi::shared(scope).templates.get()?;
    if state.doc.is_html_element(node) {
        let tag = state.doc.tag(node)?;
        if let Some(template) = crate::html::instance_template(scope, tag, state.doc.atom_str(tag)) {
            let object = template.new_instance(scope)?;
            return Some(adopt_wrapper(scope, state, node, object));
        }
    }
    if state.doc.kind(node) == Some(NodeKind::Element) {
        let svg = match state.doc.namespace(node) {
            Some(Namespace::Svg) => Some(true),
            Some(Namespace::MathMl) => Some(false),
            _ => None,
        };
        let name = state.doc.tag_name(node).unwrap_or("");
        if let Some(template) = svg.and_then(|svg| crate::html::foreign_template(scope, svg, name))
        {
            let object = template.new_instance(scope)?;
            return Some(adopt_wrapper(scope, state, node, object));
        }
    }
    let template = match state.doc.kind(node)? {
        NodeKind::Element => match state.doc.namespace(node) {
            Some(Namespace::Html) => &t.html_element,
            Some(Namespace::Svg) => &t.svg_element,
            _ => &t.element,
        },
        NodeKind::Text => &t.text,
        NodeKind::Comment => &t.comment,
        NodeKind::Document => &t.document,
        NodeKind::DocumentFragment if state.doc.is_shadow_root(node) => &t.shadow_root,
        NodeKind::DocumentFragment if state.is_document(node) => &t.document,
        NodeKind::DocumentFragment => &t.fragment,
        NodeKind::Doctype => &t.doctype,
    };
    let object = v8::Local::new(scope, template).new_instance(scope)?;
    if matches!(state.doc.node_type(node), 4 | 7) {
        crate::html::dress_later(scope, object, state.doc.is_cdata(node));
    }
    Some(adopt_wrapper(scope, state, node, object))
}

/// Ties a new object to its node.
fn adopt_wrapper<'s>(
    scope: &v8::PinScope<'s, '_>,
    state: &mut State,
    node: NodeId,
    object: v8::Local<'s, v8::Object>,
) -> v8::Local<'s, v8::Object> {
    ffi::set_field(scope, object, 0, node.index() as u32);
    let connected = state.is_connected(node);
    state.wrappers.insert(node, Slot::new(scope, object));
    state.wrappers.detached += !connected as usize;
    object
}

#[inline]
pub(crate) fn return_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rv: &mut Ret,
    state: &mut State,
    node: Option<NodeId>,
) {
    match node.and_then(|n| wrap(scope, state, n)) {
        Some(object) => rv.set(object.into()),
        None => rv.set_null(),
    }
}

/// The receiver's node. The signature guarantees that it is a node wrapper.
#[inline(always)]
pub(crate) fn this(args: &Args) -> Option<NodeId> {
    ffi::wrapper_node(args.this())
}

/// The longest list that natives take from the prelude.
const MAX_LIST: u32 = 1 << 20;

/// How many items of a list from the prelude count. It makes them with methods
/// that script can replace, so one may have 2^32 holes, for which there is no
/// memory.
pub(crate) fn list_length(list: v8::Local<v8::Array>) -> u32 {
    list.length().min(MAX_LIST)
}

/// The node an arbitrary value wraps.
pub(crate) fn node_arg(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Option<NodeId> {
    let object = v8::Local::<v8::Object>::try_from(value).ok()?;
    if !ffi::is_wrapper(object) {
        return None;
    }
    let node = ffi::wrapper_node(object)?;
    let state = ffi::shared(scope).state.borrow();
    let known = state.wrappers.get(node)?;
    known.is(object).then_some(node)
}

/// The receiver, looked up after the arguments `read` were: that may have run
/// script, which can have another frame take the node. Then nothing happens, as
/// the function runs for the document that it was in.
#[inline]
fn receiver(scope: &mut v8::PinScope, args: &Args, read: &[i32]) -> Option<NodeId> {
    if read.iter().all(|&i| args.get(i).is_string()) {
        return this(args);
    }
    still(scope, args.this().into())
}

/// The node again, or an exception if it is in another document now.
pub(crate) fn still(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Option<NodeId> {
    let node = node_arg(scope, value);
    if node.is_none() && v8::Local::<v8::Object>::try_from(value).is_ok_and(ffi::is_wrapper) {
        throw_dom(scope, "InvalidStateError", "the node is in another document now");
    }
    node
}

/// Like [`node_arg`], but throws a `TypeError` if the value is not a node.
fn require_node(scope: &mut v8::PinScope, args: &Args, index: i32) -> Option<NodeId> {
    let node = node_arg(scope, args.get(index));
    require(scope, node, index)
}

/// The same for a node that is to be inserted, which may come from another
/// document of the page.
fn require_new_node(scope: &mut v8::PinScope, args: &Args, index: i32) -> Option<NodeId> {
    let node = node_arg(scope, args.get(index))
        .or_else(|| crate::frames::adopt(scope, args.get(index)));
    require(scope, node, index)
}

fn require(scope: &mut v8::PinScope, node: Option<NodeId>, index: i32) -> Option<NodeId> {
    if node.is_none() {
        throw_type_error(
            scope,
            &format!("parameter {} is not of type 'Node'", index + 1),
        );
    }
    node
}

// ----- errors -----

pub(crate) fn throw_type_error(scope: &v8::PinScope, message: &str) {
    let message = js_str(scope, message);
    let error = v8::Exception::type_error(scope, message);
    scope.throw_exception(error);
}

/// Throws a `DOMException` with the given name.
pub(crate) fn throw_dom(scope: &mut v8::PinScope, name: &str, message: &str) {
    let factory = {
        let state = ffi::shared(scope).state.borrow();
        state
            .hooks
            .dom_exception
            .as_ref()
            .map(|f| v8::Local::new(scope, f))
    };
    let (name, message) = (js_str(scope, name), js_str(scope, message));
    let this = v8::undefined(scope).into();
    if let Some(error) = factory.and_then(|f| f.call(scope, this, &[name.into(), message.into()])) {
        scope.throw_exception(error);
    }
}

/// Throws for a failed document operation; returns whether it succeeded.
pub(crate) fn check(scope: &mut v8::PinScope, result: Result<(), DomError>) -> bool {
    let Err(error) = result else { return true };
    let name = match error {
        DomError::NotAChild => "NotFoundError",
        DomError::StaleNode => "InvalidStateError",
        DomError::Hierarchy | DomError::WrongKind => "HierarchyRequestError",
    };
    throw_dom(scope, name, &error.to_string());
    false
}

fn illegal_constructor(scope: Scope, _args: Args, _rv: Ret) {
    throw_type_error(scope, "Illegal constructor");
}

/// `super()` in the constructor of a custom element, or `new` on its class.
/// The prelude knows the definitions.
fn construct_html_element(scope: Scope, args: Args, rv: Ret) {
    crate::frames::at_home(scope, |scope| construct_own_node(scope, args, rv, 0));
}

/// `new Text()` and the like, or `super()` in a class made from them.
fn construct_node<const KIND: i32>(scope: Scope, args: Args, rv: Ret) {
    crate::frames::at_home(scope, |scope| construct_own_node(scope, args, rv, KIND));
}

fn construct_own_node(scope: Scope, args: Args, mut rv: Ret, kind: i32) {
    let construct = {
        let state = ffi::shared(scope).state.borrow();
        state
            .hooks
            .construct
            .as_ref()
            .map(|f| v8::Local::new(scope, f))
    };
    let Some(construct) = construct.filter(|_| args.is_construct_call()) else {
        return throw_type_error(scope, "Illegal constructor");
    };
    let this = v8::undefined(scope).into();
    // For elements, the interface that was called, unless it is `HTMLElement`.
    let given = if kind == 0 {
        let name = v8::Local::<v8::String>::try_from(args.data()).ok();
        let name = name.map(|n| n.to_rust_string_lossy(scope));
        name.and_then(|n| crate::html::prototype_named(scope, &n))
            .unwrap_or(this)
    } else {
        args.get(0)
    };
    let kind = v8::Integer::new(scope, kind).into();
    if let Some(node) = construct.call(scope, this, &[args.new_target(), kind, given]) {
        rv.set(node);
    }
}

fn construct_event_target(scope: Scope, args: Args, _rv: Ret) {
    if !args.is_construct_call() {
        throw_type_error(scope, "Please use the 'new' operator");
    }
}

/// Defines a callback for a getter that maps the receiver to another node.
macro_rules! node_getters {
    ($($name:ident = |$state:ident, $node:ident| $body:expr;)*) => {$(
        fn $name(scope: Scope, args: Args, mut rv: Ret) {
            let Some($node) = this(&args) else { return };
            let $state = &mut *ffi::shared(scope).state.borrow_mut();
            let found = $body;
            return_node(scope, &mut rv, $state, found);
        }
    )*};
}

node_getters! {
    parent_node_getter = |s, n| s.doc.parent(n);
    parent_element = |s, n| s.doc.parent_element(n);
    first_child = |s, n| s.doc.first_child(n);
    last_child = |s, n| s.doc.last_child(n);
    previous_sibling = |s, n| s.doc.prev_sibling(n);
    next_sibling = |s, n| s.doc.next_sibling(n);
    first_element_child = |s, n| s.doc.first_element_child(n);
    last_element_child = |s, n| s.doc.last_element_child(n);
    next_element_sibling = |s, n| s.doc.next_element_sibling(n);
    previous_element_sibling = |s, n| s.doc.prev_element_sibling(n);
    owner_document = |s, n| match s.inert_document(n) {
        Some((document, _)) => Some(document).filter(|&d| d != n),
        None => Some(s.doc.root()).filter(|&d| d != n),
    };
    document_element = |s, n| s.root_element(n);
    head = |s, n| section(s, n, &[atoms::HEAD]);
    body = |s, n| section(s, n, &[atoms::BODY, atoms::FRAMESET]);
}

/// The first child of the root element with one of these tags.
pub(crate) fn section(state: &State, document: NodeId, tags: &[lean_dom::Atom]) -> Option<NodeId> {
    let doc = &state.doc;
    let html = state
        .root_element(document)
        .filter(|&e| doc.tag(e) == Some(atoms::HTML) && doc.is_html_element(e))?;
    child_with(doc, html, tags)
}

/// The first child in HTML with one of these tags.
pub(crate) fn child_with(doc: &lean_dom::Document, parent: NodeId, tags: &[lean_dom::Atom]) -> Option<NodeId> {
    let found = doc
        .children(parent)
        .find(|&c| doc.tag(c).is_some_and(|t| tags.contains(&t)) && doc.is_html_element(c));
    found
}

// ----- Node -----

fn node_type(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    let document = state.is_document(node);
    rv.set_int32(if document { 9 } else { state.doc.node_type(node) as i32 });
}

fn node_name(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let kept = state.keeps_case(node);
    let document = state.is_document(node);
    let State { doc, strings, .. } = state;
    let name = match doc.kind(node) {
        _ if document => js_name(scope, "#document"),
        Some(NodeKind::Element) if kept || doc.prefix(node).is_some() => {
            let name = qualified_name(doc, node);
            js_str(scope, &match doc.is_html_element(node) && !kept {
                true => name.to_ascii_uppercase(),
                false => name,
            })
        }
        Some(NodeKind::Element) => match strings.tag_name(scope, doc, node) {
            Some(name) => name,
            None => return,
        },
        Some(NodeKind::Text) if doc.is_cdata(node) => js_name(scope, "#cdata-section"),
        Some(NodeKind::Text) => js_name(scope, "#text"),
        Some(NodeKind::Comment) => match doc.instruction_target(node) {
            Some(target) => js_str(scope, target),
            None => js_name(scope, "#comment"),
        },
        Some(NodeKind::Document) => js_name(scope, "#document"),
        Some(NodeKind::DocumentFragment) => js_name(scope, "#document-fragment"),
        Some(NodeKind::Doctype) => js_str(scope, doc.doctype(node).map_or("", |d| &d.name)),
        None => return,
    };
    rv.set(name.into());
}

fn data(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let State { doc, strings, .. } = &mut *ffi::shared(scope).state.borrow_mut();
    if let Some(units) = doc.raw_data(node) {
        return rv.set(js_units(scope, units).into());
    }
    match doc.text(node) {
        Some(text) => rv.set(strings.value(scope, text).into()),
        None => rv.set_null(),
    }
}

fn data_length(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    let text = state.doc.text(node).unwrap_or("");
    rv.set_uint32(if text.is_ascii() {
        text.len() as u32
    } else {
        text.encode_utf16().count() as u32
    });
}

/// The first argument as a string; null becomes the empty string.
fn nullable_string<'s>(
    scope: &v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::Local<'s, v8::String>> {
    if value.is_null() {
        Some(v8::String::empty(scope))
    } else {
        to_js_string(scope, value)
    }
}

fn nullable_text<'s>(
    scope: &v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<String> {
    if value.is_null_or_undefined() {
        Some(String::new())
    } else {
        to_text(scope, value)
    }
}

fn set_data(scope: Scope, args: Args, _rv: Ret) {
    let Some(text) = nullable_string(scope, args.get(0)) else {
        return;
    };
    let Some(node) = receiver(scope, &args, &[0]) else { return };
    {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        // Setting `nodeValue` of a node without data does nothing, per the
        // spec.
        if with_str(scope, text, |text| state.set_data(node, text)).is_ok() {
            if let Some(units) = lone_units(scope, text) {
                state.doc.retain_raw_data(node, &units);
            }
        }
    }
    settle(scope);
}

fn text_content(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    // Inert documents use fragment storage, but have Document semantics.
    if state.is_document(node) {
        return rv.set_null();
    }
    let State { doc, strings, .. } = state;
    if let Some(units) = doc.raw_data(node) {
        return rv.set(js_units(scope, units).into());
    }
    if doc.has_raw_data() && matches!(doc.kind(node), Some(NodeKind::Element | NodeKind::DocumentFragment))
        && doc.descendants(node).any(|n| doc.is_text(n) && doc.raw_data(n).is_some())
    {
        let mut units = Vec::new();
        for n in doc.descendants(node).filter(|&n| doc.is_text(n)) {
            doc.extend_data(n, &mut units);
        }
        return rv.set(js_units(scope, &units).into());
    }
    let text = match doc.kind(node) {
        Some(NodeKind::Document | NodeKind::Doctype) | None => return rv.set_null(),
        Some(NodeKind::Text | NodeKind::Comment) => {
            strings.value(scope, doc.text(node).unwrap_or(""))
        }
        _ => match doc.first_child(node) {
            None => v8::String::empty(scope),
            // The usual case, without building the string twice.
            Some(only) if doc.is_text(only) && doc.next_sibling(only).is_none() => {
                strings.value(scope, doc.text(only).unwrap_or(""))
            }
            Some(_) => js_str(scope, &doc.text_content(node)),
        },
    };
    rv.set(text.into());
}

fn set_text_content<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    let Some(node) = this(&args) else { return };
    put_text(scope, node, args.this().into(), args.get(0), "HTMLScriptElement textContent");
}

/// The IDL setter clears force async even when there is no attribute to remove.
fn force_async(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else { return };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    if args.length() > 1 {
        state.force_async.insert(node, false);
    }
    if let Some(&force) = state.force_async.get(&node) {
        rv.set_bool(force);
    }
}

/// `setScriptText(element, text, sink)`: for the other properties that set the
/// text of a `<script>`.
fn set_script_text<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    let sink = to_text(scope, args.get(2)).unwrap_or_default();
    if let Some(node) = node_arg(scope, args.get(0)) {
        put_text(scope, node, args.get(0), args.get(1), &sink);
    }
}

fn put_text<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: NodeId,
    target: v8::Local<'s, v8::Value>,
    value: v8::Local<'s, v8::Value>,
    sink: &str,
) {
    let mut value = value;
    if value.is_null_or_undefined() {
        value = v8::String::empty(scope).into();
    }
    let shared = ffi::shared(scope);
    let checked = shared.trusted.get() != crate::host::TrustedTypes::Free && {
        let doc = &shared.state.borrow().doc;
        doc.tag(node) == Some(atoms::SCRIPT) && doc.is_html_element(node)
    };
    if checked {
        let Some(admitted) = policy::admit(scope, policy::Trusted::Script, sink, Some(target), value) else {
            return;
        };
        value = admitted;
    }
    let Some(text) = to_js_string(scope, value) else { return };
    let Some(node) = still(scope, target) else { return };
    // Convert the argument first, even for the no-op Document setter.
    if shared.state.borrow().is_document(node) {
        return;
    }
    if checked {
        // Whether it is enforced or only reported, it was asked for.
        let text = text.to_rust_string_lossy(scope);
        policy::trust_script(ffi::shared(scope), node, text);
    }
    if !reserve_nodes(scope, 1) {
        return;
    }
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let reused = state.reusable_text(node);
        // Observers hear of the same text as well, and it moves ranges in it.
        let heard = match reused == Some(node) {
            true => state.observers.active() || !state.ranges.is_empty(),
            false => state.observers.hears_children(&state.doc, node),
        };
        let result = with_str(scope, text, |text| {
            // A lone surrogate reads as U+FFFD, but is not the same.
            let same = !heard && reused.is_some_and(|n| state.doc.text(n) == Some(text))
                && !text.contains('\u{FFFD}');
            state.strings.same_text = same;
            (!same).then(|| state.set_text_content(node, text))
        });
        let Some(result) = result else {
            if let Some(old) = reused.and_then(|n| state.doc.text(n)) {
                state.strings.keep(scope, old, text);
            }
            return;
        };
        if result.is_ok() {
            if let Some(units) = lone_units(scope, text) {
                if let Some(target) = state.reusable_text(node) {
                    state.doc.retain_raw_data(target, &units);
                }
            }
        }
        result
    };
    check(scope, result);
    settle(scope);
}

fn is_connected(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    // The index tracks the active page. Windowless documents are also roots
    // for Node.isConnected, but must stay out of that index.
    let connected = state.is_connected(node);
    if connected || state.inert.is_empty() {
        return rv.set_bool(connected);
    }
    rv.set_bool(state.is_document(state.doc.composed_root_node(node)));
}

fn has_child_nodes(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    rv.set_bool(state.doc.first_child(node).is_some());
}

fn append_child(scope: Scope, args: Args, mut rv: Ret) {
    let Some(parent) = this(&args) else { return };
    let Some(child) = require_new_node(scope, &args, 0) else {
        return;
    };
    let result = ffi::shared(scope)
        .state
        .borrow_mut()
        .insert(parent, child, None);
    if check(scope, result) {
        rv.set(args.get(0));
        settle(scope);
    }
}

fn insert_before(scope: Scope, args: Args, mut rv: Ret) {
    let Some(parent) = this(&args) else { return };
    let Some(child) = require_new_node(scope, &args, 0) else {
        return;
    };
    let reference = if args.get(1).is_null_or_undefined() {
        None
    } else {
        match require_node(scope, &args, 1) {
            Some(r) => Some(r),
            None => return,
        }
    };
    let result = ffi::shared(scope)
        .state
        .borrow_mut()
        .insert(parent, child, reference);
    // That the parent can have no children comes first.
    let result = result.map_err(|error| {
        let doc = &ffi::shared(scope).state.borrow().doc;
        let childless = matches!(
            doc.kind(parent),
            Some(NodeKind::Text | NodeKind::Comment | NodeKind::Doctype)
        );
        let around = || child == parent || doc.ancestors(parent).any(|a| a == child);
        if matches!(error, DomError::NotAChild) && (childless || around()) {
            DomError::Hierarchy
        } else {
            error
        }
    });
    if check(scope, result) {
        rv.set(args.get(0));
        settle(scope);
    }
}

fn remove_child(scope: Scope, args: Args, mut rv: Ret) {
    let Some(parent) = this(&args) else { return };
    let Some(child) = require_node(scope, &args, 0) else {
        return;
    };
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if state.doc.parent(child) == Some(parent) {
            state.detach(child);
            Ok(())
        } else {
            Err(DomError::NotAChild)
        }
    };
    if check(scope, result) {
        rv.set(args.get(0));
        settle(scope);
    }
}

fn replace_child(scope: Scope, args: Args, mut rv: Ret) {
    let Some(parent) = this(&args) else { return };
    let Some(new) = require_new_node(scope, &args, 0) else {
        return;
    };
    let Some(old) = require_node(scope, &args, 1) else {
        return;
    };
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        state.replace(parent, new, old)
    };
    if check(scope, result) {
        rv.set(args.get(1));
        settle(scope);
    }
}

fn remove(scope: Scope, args: Args, _rv: Ret) {
    let Some(node) = this(&args) else { return };
    ffi::shared(scope).state.borrow_mut().detach(node);
    settle(scope);
}

fn contains(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let other = node_arg(scope, args.get(0));
    let state = ffi::shared(scope).state.borrow();
    rv.set_bool(other.is_some_and(|o| o == node || state.doc.ancestors(o).any(|a| a == node)));
}

fn clone_node(scope: Scope, args: Args, mut rv: Ret) {
    maybe_collect(scope);
    let Some(node) = this(&args) else { return };
    let deep = args.get(0).boolean_value(scope);
    let copy = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        // Those without a window are fragments to native code.
        let copy = match state.is_document(node) {
            true => Err(CloneError::Document),
            false => state.clone_node(node, deep),
        };
        if let Ok(copy) = copy {
            state.made_like(node, copy);
        }
        if let Ok(copy) = copy {
            return_node(scope, &mut rv, state, Some(copy));
        }
        copy
    };
    match copy {
        Ok(_) => {}
        Err(CloneError::Document) if ffi::shared(scope).state.borrow().doc.is_shadow_root(node) => {
            throw_dom(scope, "NotSupportedError", "shadow roots cannot be cloned")
        }
        Err(CloneError::Document) => {
            // The prelude knows how to make documents.
            let construct = ffi::shared(scope).state.borrow().hooks.construct.clone();
            let Some(construct) = construct else { return };
            let construct = v8::Local::new(scope, construct);
            let args = [
                v8::Boolean::new(scope, deep).into(),
                v8::Integer::new(scope, 5).into(),
                args.this().into(),
            ];
            let this = v8::undefined(scope).into();
            if let Some(copy) = construct.call(scope, this, &args) {
                rv.set(copy);
            }
            return;
        }
        Err(CloneError::TooManyNodes) => throw_too_many_nodes(scope),
    }
    settle(scope);
}

// ----- Document -----

fn title_element(state: &State, document: NodeId) -> Option<NodeId> {
    let doc = &state.doc;
    let found = doc
        .descendants(document)
        .find(|&n| doc.tag(n) == Some(atoms::TITLE) && doc.is_html_element(n));
    found
}

fn title(scope: Scope, args: Args, mut rv: Ret) {
    let Some(document) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    let text = title_element(&state, document).map_or(String::new(), |t| state.doc.text_content(t));
    let words: Vec<&str> = text.split_ascii_whitespace().collect();
    rv.set(js_str(scope, &words.join(" ")).into());
}

fn set_title(scope: Scope, args: Args, _rv: Ret) {
    let Some(text) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(document) = this(&args) else { return };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let element = title_element(state, document).or_else(|| {
        let head = section(state, document, &[atoms::HEAD])?;
        let title = state.doc.create_element("title");
        state.insert(head, title, None).ok()?;
        Some(title)
    });
    if let Some(element) = element {
        // Cannot fail: a live element accepts text.
        let _ = with_str(scope, text, |text| state.set_text_content(element, text));
    }
}

/// The start of every function that makes a node: collects garbage if that is
/// due, and throws if there are too many nodes.
#[inline]
fn may_make_node(scope: &mut v8::PinScope) -> bool {
    {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if state.wrappers.detached < state.collect_at && state.may_create(1) {
            return true;
        }
    }
    maybe_collect(scope);
    reserve_nodes(scope, 1)
}

fn ready_state(scope: Scope, args: Args, mut rv: Ret) {
    let state = ffi::shared(scope).state.borrow();
    let inert = this(&args).is_some_and(|n| state.inert.contains_key(&n));
    rv.set(js_name(scope, if inert { "complete" } else { state.ready_state }).into());
}

fn compat_mode(scope: Scope, args: Args, mut rv: Ret) {
    let state = ffi::shared(scope).state.borrow();
    let inert = this(&args).filter(|n| state.inert.contains_key(n));
    let quirks = match inert {
        Some(document) => {
            let first = state.doc.first_child(document).and_then(|n| state.doc.kind(n));
            state.content_type(document) == crate::state::HTML && first != Some(NodeKind::Doctype)
        }
        None => state.doc.quirks_mode() == lean_dom::QuirksMode::Quirks,
    };
    rv.set(js_name(scope, if quirks { "BackCompat" } else { "CSS1Compat" }).into());
}

fn document_url(scope: Scope, args: Args, mut rv: Ret) {
    let state = ffi::shared(scope).state.borrow();
    let inert = this(&args).and_then(|n| state.inert.get(&n));
    rv.set(js_str(scope, inert.map_or(&*state.url, |d| &d.url)).into());
}

/// Whether a string can be an element name: a letter, then anything that
/// would not end the name in markup.
fn valid_name(name: &str) -> bool {
    let simple = |c: char| c.is_ascii_alphanumeric() || "-.:_".contains(c) || !c.is_ascii();
    match name.chars().next() {
        // What the parser takes.
        Some(first) if first.is_ascii_alphabetic() => valid_prefix(name),
        Some(':' | '_') => name.chars().all(simple),
        Some(first) => !first.is_ascii() && name.chars().all(simple),
        None => false,
    }
}

/// The same for what comes before the colon.
fn valid_prefix(name: &str) -> bool {
    !name.is_empty() && !name.contains(['\0', '\t', '\n', '\x0c', '\r', ' ', '/', '>'])
}

fn create_element(scope: Scope, args: Args, mut rv: Ret) {
    if !may_make_node(scope) {
        return;
    }
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let lower = |state: &State| !state.keeps_case(this(&args).unwrap_or(state.doc.root()));
    if !may_name(scope, name, lower) {
        return;
    }
    let created = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let document = this(&args).unwrap_or(state.doc.root());
        let kept = state.keeps_case(document);
        let space = match kept && state.content_type(document) != "application/xhtml+xml" {
            true => Namespace::None,
            false => Namespace::Html,
        };
        let State { doc, strings, .. } = state;
        // The cache may hold names from other calls, so the check comes after
        // the lookup.
        let tag = strings.atom(scope, doc, name, !kept, true);
        let tag = tag.filter(|&t| valid_name(doc.atom_str(t)));
        if let Some(tag) = tag {
            let node = doc.create_element_ns(space, tag);
            state.made_in(document, node);
            return_node(scope, &mut rv, state, Some(node));
        }
        tag.is_some()
    };
    if !created {
        throw_dom(
            scope,
            "InvalidCharacterError",
            "the tag name provided is not a valid name",
        );
    }
}

fn create_element_ns(scope: Scope, args: Args, mut rv: Ret) {
    if !may_make_node(scope) {
        return;
    }
    let Some(ns) = nullable_text(scope, args.get(0)) else {
        return;
    };
    let Some(name) = to_text(scope, args.get(1)) else {
        return;
    };
    let failed = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let node = check_qualified(&ns, &name, false).and_then(|()| {
            if !state.may_name(&names_in(&ns, &name)) {
                return Err(TOO_MANY_NAMES);
            }
            if name.contains(':') {
                return Ok(state.doc.create_element_qualified(&ns, &name));
            }
            Ok(match Namespace::from_url(&ns) {
                Some(known) => {
                    let tag = state.doc.intern(&name);
                    state.doc.create_element_ns(known, tag)
                }
                None => state.doc.create_element_qualified(&ns, &name),
            })
        });
        match node {
            Ok(node) => {
                this(&args).inspect(|&d| state.made_in(d, node));
                return_node(scope, &mut rv, state, Some(node));
                None
            }
            Err(failed) => Some(failed),
        }
    };
    if let Some((name, message)) = failed {
        throw_dom(scope, name, message);
    }
}

/// The name of an element with its prefix.
fn qualified_name(doc: &lean_dom::Document, node: NodeId) -> String {
    let local = doc.tag_name(node).unwrap_or("");
    match doc.prefix(node) {
        Some(prefix) => format!("{prefix}:{local}"),
        None => local.to_owned(),
    }
}

/// The names that a document gets from a namespace and a qualified name. Those
/// of HTML, SVG and the like are no new ones.
fn names_in<'a>(ns: &'a str, name: &'a str) -> [&'a str; 3] {
    let (prefix, local) = name.split_once(':').unwrap_or(("", name));
    let known = Namespace::from_url(ns).is_some();
    [prefix, local, if known { "" } else { ns }]
}

/// Checks a qualified name with its namespace, as `createElementNS` and
/// `setAttributeNS` have to. Returns the exception and its message.
fn check_qualified(
    ns: &str,
    name: &str,
    attribute: bool,
) -> Result<(), (&'static str, &'static str)> {
    let valid_local = |name: &str| match attribute {
        true => valid_prefix(name) && !name.contains('='),
        false => valid_name(name),
    };
    let valid = match name.split_once(':') {
        Some((prefix, local)) => valid_prefix(prefix) && valid_local(local),
        None => valid_local(name),
    };
    if !valid {
        return Err((
            "InvalidCharacterError",
            "the qualified name provided is not a valid name",
        ));
    }
    let prefix = name.split_once(':').map(|p| p.0);
    let is_xmlns = prefix == Some("xmlns") || name == "xmlns";
    let fits = !(prefix.is_some() && ns.is_empty()
        || prefix == Some("xml") && ns != Namespace::Xml.url()
        || is_xmlns != (ns == Namespace::XmlNs.url()));
    if fits {
        Ok(())
    } else {
        Err((
            "NamespaceError",
            "the qualified name does not fit the namespace",
        ))
    }
}

/// `nodeOf(kind, text, target)`: a node that only XML documents have: 4 a CDATA
/// section, 7 a processing instruction.
fn create_xml_node(scope: Scope, args: Args, mut rv: Ret) {
    if !may_make_node(scope) {
        return;
    }
    let cdata = args.get(0).uint32_value(scope) == Some(4);
    let Some(text) = to_text(scope, args.get(1)) else {
        return;
    };
    let target = if cdata {
        String::new()
    } else {
        let Some(target) = to_text(scope, args.get(2)) else {
            return;
        };
        target
    };
    let end = if cdata { "]]>" } else { "?>" };
    if text.contains(end) || !(cdata || valid_name(&target)) {
        return throw_dom(
            scope,
            "InvalidCharacterError",
            "the data has the end of the node in it, or the target is not a valid name",
        );
    }
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let node = if cdata {
        state.doc.create_cdata(&text)
    } else {
        state.doc.create_processing_instruction(&target, &text)
    };
    return_node(scope, &mut rv, state, Some(node));
}

/// `instructionTarget(node)`
fn instruction_target(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = ffi::shared(scope).state.borrow();
    if let Some(target) = state.doc.instruction_target(node) {
        rv.set(js_str(scope, target).into());
    }
}

/// `prefix(element)`: `null` if it has none.
fn element_prefix(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = ffi::shared(scope).state.borrow();
    match state.doc.prefix(node) {
        Some(prefix) => rv.set(js_str(scope, prefix).into()),
        None => rv.set_null(),
    }
}

/// `selectorText(text, relative)`: a selector as `CSSStyleRule` has it, or
/// `undefined` if it is none.
fn selector_text(scope: Scope, args: Args, mut rv: Ret) {
    use crate::css_selectors::{serialize, Context};
    let Some(text) = to_text(scope, args.get(0)) else {
        return;
    };
    let context = if args.get(2).is_true() {
        Context::Supports
    } else if args.get(1).is_true() {
        Context::Relative
    } else {
        Context::Top
    };
    if let Some(text) = serialize(&text, context) {
        rv.set(js_str(scope, &text).into());
    }
}

/// How an attribute is stored that has this namespace and local name: the
/// namespace and name of `lean_dom`, and the qualified name.
fn find_qualified(
    doc: &lean_dom::Document,
    node: NodeId,
    ns: &str,
    local: &str,
) -> Option<(Namespace, lean_dom::Atom, String)> {
    let found = doc.attrs(node).find(|a| {
        let name = doc.atom_str(a.name);
        match Namespace::from_url(ns) {
            Some(known) => a.namespace == known && name == local,
            None => {
                a.namespace == Namespace::Other
                    && doc.attr_namespace_uri(node, a.namespace, a.name) == Some(ns)
                    && name.split_once(':').map_or(name, |n| n.1) == local
            }
        }
    })?;
    let name = format!("{}{}", attribute_prefix(&found), doc.atom_str(found.name));
    Some((found.namespace, found.name, name))
}

/// `attributeNS(element, ns, local, what)`: 0 the value, 1 the qualified name,
/// both `null` if there is none; 2 removes it.
fn attribute_ns(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(ns), Some(local)) = (
        nullable_text(scope, args.get(1)),
        to_text(scope, args.get(2)),
    ) else {
        return;
    };
    let what = args.get(3).uint32_value(scope).unwrap_or(0);
    if !v8::Local::<v8::Object>::try_from(args.get(0)).is_ok_and(ffi::is_wrapper) {
        return throw_type_error(scope, "Illegal invocation");
    }
    let Some(node) = still(scope, args.get(0)) else { return };
    {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let found = find_qualified(&state.doc, node, &ns, &local);
        let Some((ns, name, qualified)) = found else {
            return rv.set_null();
        };
        match what {
            0 => {
                if ns == Namespace::None && name == atoms::ID {
                    if let Some(raw) = state.doc.raw_id(node) {
                        return rv.set(js_units(scope, raw).into());
                    }
                }
                let value = state.doc.attr_ns(node, ns, name).unwrap_or("");
                rv.set(js_str(scope, value).into());
            }
            1 => rv.set(js_str(scope, &qualified).into()),
            _ => {
                // Cannot fail: it is a live element.
                let _ = state.remove_attribute_ns(node, ns, name);
            }
        }
    }
    settle(scope);
}

/// `setAttributeNS(element, ns, name, value)`
fn set_attribute_ns<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    let (Some(ns), Some(name)) = (nullable_text(scope, args.get(1)), to_js_string(scope, args.get(2))) else {
        return;
    };
    let Some(value) = policy::admit_attribute(scope, args.get(0), Some(&ns), name, args.get(3)) else {
        return;
    };
    let Some(value) = to_js_string(scope, value) else { return };
    let name = name.to_rust_string_lossy(scope);
    if !v8::Local::<v8::Object>::try_from(args.get(0)).is_ok_and(ffi::is_wrapper) {
        return throw_type_error(scope, "Illegal invocation");
    }
    let Some(node) = still(scope, args.get(0)) else { return };
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        check_qualified(&ns, &name, true).and_then(|()| {
            let [prefix, local, uri] = names_in(&ns, &name);
            // In a namespace of its own it is stored with the prefix.
            let whole: &str = if uri.is_empty() { "" } else { &name };
            if !state.may_name(&[prefix, local, uri, whole]) {
                return Err(TOO_MANY_NAMES);
            }
            // One that is there keeps its prefix.
            let local = name.rsplit(':').next().unwrap_or(&name);
            let found = find_qualified(&state.doc, node, &ns, local);
            // Cannot fail: it is a live element.
            let raw = if ns.is_empty() && local == "id" { lone_units(scope, value) } else { None };
            let _ = with_str(scope, value, |value| match found {
                _ if raw.is_some() => state.set_dom_attribute(node, atoms::ID, value, raw),
                Some((Namespace::None, name, _)) => state.set_attribute(node, name, value),
                Some((Namespace::Other, _, name)) => state.set_attribute_ns(node, &ns, &name, value),
                _ => state.set_attribute_ns(node, &ns, &name, value),
            });
            Ok(())
        })
    };
    if let Err((name, message)) = result {
        return throw_dom(scope, name, message);
    }
    settle(scope);
}

/// `attributeUri(element, name)`: the namespace of an attribute by its
/// qualified name.
fn attribute_uri(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let Some(name) = to_text(scope, args.get(1)) else {
        return;
    };
    let Some(node) = still(scope, args.get(0)) else { return };
    let state = ffi::shared(scope).state.borrow();
    let doc = &state.doc;
    let found = doc
        .attrs(node)
        .find(|a| format!("{}{}", attribute_prefix(a), doc.atom_str(a.name)) == name);
    if let Some(uri) = found.and_then(|a| doc.attr_namespace_uri(node, a.namespace, a.name)) {
        if !uri.is_empty() {
            rv.set(js_name(scope, uri).into());
        }
    }
}

fn create_text_node(scope: Scope, args: Args, mut rv: Ret) {
    if !may_make_node(scope) {
        return;
    }
    let Some(text) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let node = with_str(scope, text, |text| state.doc.create_text(text));
    if let Some(units) = lone_units(scope, text) {
        state.doc.retain_raw_data(node, &units);
    }
    this(&args).inspect(|&d| state.made_in(d, node));
    return_node(scope, &mut rv, state, Some(node));
}

fn create_comment(scope: Scope, args: Args, mut rv: Ret) {
    if !may_make_node(scope) {
        return;
    }
    let Some(text) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let node = with_str(scope, text, |text| state.doc.create_comment(text));
    if let Some(units) = lone_units(scope, text) {
        state.doc.retain_raw_data(node, &units);
    }
    this(&args).inspect(|&d| state.made_in(d, node));
    return_node(scope, &mut rv, state, Some(node));
}

fn create_document_fragment(scope: Scope, args: Args, mut rv: Ret) {
    if !may_make_node(scope) {
        return;
    }
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let node = state.doc.create_fragment();
    this(&args).inspect(|&d| state.made_in(d, node));
    return_node(scope, &mut rv, state, Some(node));
}

fn get_element_by_id(scope: Scope, args: Args, mut rv: Ret) {
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(node) = receiver(scope, &args, &[0]) else { return };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    if let Some(units) = lone_units(scope, name) {
        let doc = &state.doc;
        let found = doc.descendants(node).find(|&n| doc.raw_id(n) == Some(units.as_slice()));
        return return_node(scope, &mut rv, state, found);
    }
    let State { doc, strings, .. } = state;
    let id = strings
        .atom(scope, doc, name, false, false)
        .filter(|&a| a != lean_dom::Atom::EMPTY);
    let found = id.and_then(|id| {
        if node == state.doc.root() {
            state.element_by_id(id)
        } else {
            let doc = &state.doc;
            let found = doc.descendants(node).find(|&n| doc.id(n) == Some(id));
            found
        }
    });
    return_node(scope, &mut rv, state, found);
}

// ----- Element -----

fn local_name(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let State { doc, strings, .. } = &mut *ffi::shared(scope).state.borrow_mut();
    rv.set(
        strings
            .value(scope, doc.tag_name(node).unwrap_or(""))
            .into(),
    );
}

fn namespace_uri(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    match state.doc.namespace_uri(node) {
        None => rv.set_null(),
        Some(uri) => rv.set(js_name(scope, uri).into()),
    }
}

/// Returns a reflected attribute: its value, or the empty string.
#[inline]
fn reflect(scope: Scope, args: Args, mut rv: Ret, name: lean_dom::Atom) {
    let Some(node) = this(&args) else { return };
    let State { doc, strings, .. } = &mut *ffi::shared(scope).state.borrow_mut();
    match strings.attr_value(scope, doc, node, name) {
        Some(value) => rv.set(value.into()),
        None => rv.set_empty_string(),
    }
}

fn set_reflected(scope: Scope, args: Args, name: lean_dom::Atom) {
    let Some(value) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(node) = receiver(scope, &args, &[0]) else { return };
    {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        // Cannot fail: the receiver is a live element.
        let raw = if name == atoms::ID { lone_units(scope, value) } else { None };
        let _ = with_str(scope, value, |value| state.set_dom_attribute(node, name, value, raw));
    }
    settle(scope);
}

fn id(scope: Scope, args: Args, rv: Ret) {
    reflect(scope, args, rv, atoms::ID);
}

fn set_id(scope: Scope, args: Args, _rv: Ret) {
    set_reflected(scope, args, atoms::ID);
}

fn class_name(scope: Scope, args: Args, rv: Ret) {
    reflect(scope, args, rv, atoms::CLASS);
}

fn set_class_name(scope: Scope, args: Args, _rv: Ret) {
    set_reflected(scope, args, atoms::CLASS);
}

/// The prefix of an attribute that the parser put into a namespace, as it does
/// in SVG and MathML.
fn attribute_prefix(attr: &lean_dom::AttrRef) -> &'static str {
    match attr.namespace {
        Namespace::XLink => "xlink:",
        Namespace::Xml => "xml:",
        Namespace::XmlNs if attr.name != atoms::XMLNS => "xmlns:",
        _ => "",
    }
}

/// The first attribute with a qualified name, of an element that may have more
/// than one.
#[cold]
fn first_named(doc: &lean_dom::Document, node: NodeId, name: &str) -> Option<(Namespace, lean_dom::Atom)> {
    let lower = doc.is_html_element(node).then(|| name.to_ascii_lowercase());
    let name = lower.as_deref().unwrap_or(name);
    doc.attrs(node)
        .find(|a| name.strip_prefix(attribute_prefix(a)) == Some(doc.atom_str(a.name)))
        .map(|a| (a.namespace, a.name))
}

/// The value of such an attribute by its full name.
fn prefixed_attribute<'d>(
    doc: &'d lean_dom::Document,
    node: NodeId,
    name: &str,
) -> Option<&'d str> {
    let declares = name == "xmlns";
    if !declares && (doc.is_html_element(node) || !name.contains(':')) {
        return None;
    }
    doc.attrs(node)
        .find(|a| {
            let prefix = attribute_prefix(a);
            (declares && a.namespace == Namespace::XmlNs || !prefix.is_empty()) && name.strip_prefix(prefix) == Some(doc.atom_str(a.name))
        })
        .map(|a| a.value)
}

fn get_attribute(scope: Scope, args: Args, rv: Ret) {
    attribute_of(scope, args, rv, false);
}

/// The same without the attributes that only have such a name in a namespace.
/// What an element does goes by this.
fn own_attribute(scope: Scope, args: Args, rv: Ret) {
    attribute_of(scope, args, rv, true);
}

fn attribute_of(scope: Scope, args: Args, mut rv: Ret, own: bool) {
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(node) = receiver(scope, &args, &[0]) else { return };
    let State { doc, strings, .. } = &mut *ffi::shared(scope).state.borrow_mut();
    if !own && doc.has_rare_names(node) {
        let first = with_str(scope, name, |name| first_named(doc, node, name));
        if first == Some((Namespace::None, atoms::ID)) {
            if let Some(raw) = doc.raw_id(node) {
                return rv.set(js_units(scope, raw).into());
            }
        }
        return match first.and_then(|(ns, name)| doc.attr_ns(node, ns, name)) {
            Some(value) => rv.set(js_str(scope, value).into()),
            None => rv.set_null(),
        };
    }
    let lower = doc.is_html_element(node);
    let value = strings
        .atom(scope, doc, name, lower, false)
        .and_then(|name| strings.attr_value(scope, doc, node, name))
        .or_else(|| {
            if own {
                return None;
            }
            let value = with_str(scope, name, |name| prefixed_attribute(doc, node, name))?;
            Some(js_str(scope, value))
        });
    match value {
        Some(value) => rv.set(value.into()),
        None => rv.set_null(),
    }
}

/// `isOf(element)`: what the element was made with as `is`, or `null`.
fn is_of(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else { return };
    let state = &*ffi::shared(scope).state.borrow();
    let is = match state.made_as.get(&node) {
        Some(is) => is.as_deref(),
        None => state.doc.attr(node, atoms::IS),
    };
    match is {
        Some(is) => rv.set(js_str(scope, is).into()),
        None => rv.set_null(),
    }
}

/// `nameIs(element, name)`: script made it with this `is`.
fn name_is(scope: Scope, args: Args, _rv: Ret) {
    let is = to_text(scope, args.get(1));
    if let (Some(node), Some(is)) = (node_arg(scope, args.get(0)), is) {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        state.made_as.insert(node, Some(is.into()));
    }
}

fn has_attribute(scope: Scope, args: Args, mut rv: Ret) {
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(node) = receiver(scope, &args, &[0]) else { return };
    let State { doc, strings, .. } = &mut *ffi::shared(scope).state.borrow_mut();
    let lower = doc.is_html_element(node);
    let atom = strings.atom(scope, doc, name, lower, false);
    let found = atom.is_some_and(|n| doc.attr(node, n).is_some())
        || with_str(scope, name, |name| {
            prefixed_attribute(doc, node, name).is_some()
                || doc.has_rare_names(node) && first_named(doc, node, name).is_some()
        });
    rv.set_bool(found);
}

fn set_attribute<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    set_attribute_of(scope, args, false);
}

/// The same, but never one that has the name in a namespace.
fn set_own_attribute<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, _rv: Ret) {
    set_attribute_of(scope, args, true);
}

fn set_attribute_of<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, own: bool) {
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(value) = policy::admit_attribute(scope, args.this().into(), None, name, args.get(1)) else {
        return;
    };
    let Some(value) = to_js_string(scope, value) else {
        return;
    };
    let Some(node) = receiver(scope, &args, &[0, 1]) else { return };
    if !may_name(scope, name, |state| state.doc.is_html_element(node)) {
        return;
    }
    let (mut source, mut handler) = (None, None);
    let valid = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let State { doc, strings, .. } = state;
        let lower = doc.is_html_element(node);
        let name = strings
            .atom(scope, doc, name, lower, true)
            .filter(|&n| {
                // Names are few, and most are used again and again.
                let known = &mut strings.valid_names[n.index() as usize % VALID_NAMES];
                *known == n && n != lean_dom::Atom::EMPTY || {
                    let valid = valid_attribute_name(doc.atom_str(n));
                    if valid {
                        *known = n;
                    }
                    valid
                }
            });
        if let Some(name) = name {
            let shared = ffi::shared(scope);
            // Cannot fail: the receiver is a live element.
            let raw = if name == atoms::ID { lone_units(scope, value) } else { None };
            let _ = with_str(scope, value, |value| {
                if !own && state.doc.has_rare_names(node) {
                    // The first with this name is the one to change.
                    if let Some((Namespace::Other, name)) = first_named(&state.doc, node, state.doc.atom_str(name)) {
                        state.strings.same_attribute = false;
                        return state.set_other_attribute(node, name, value);
                    }
                }
                // A lone surrogate reads as U+FFFD, but is not the same.
                let same = state.doc.attr(node, name) == Some(value)
                    && !(name == atoms::STYLE && state.policy.on)
                    && !state.hears_of_attributes()
                    && !state.clears_target(name, value)
                    && !value.contains('\u{FFFD}');
                state.strings.same_attribute = same;
                if same {
                    return Ok(());
                }
                if name == atoms::STYLE
                    && state.policy.on
                    && !policy::admit_style_attribute(shared, value)
                {
                    // The attribute is what style is computed from, so a
                    // refused one cannot be kept.
                    state.remove_attribute(node, name)
                } else {
                    state.set_dom_attribute(node, name, value, raw)
                }
            });
            let same = state.strings.same_attribute;
            handler = body_handler(&state.doc, node, name);
            if crate::media::is_source(state.doc.tag(node), name) {
                source = Some(name);
            }
            if same {
                if let Some(old) = state.doc.attr(node, name) {
                    state.strings.keep(scope, old, value);
                }
                if source.is_none() && handler.is_none() {
                    return;
                }
            }
        }
        name.is_some()
    };
    if !valid {
        throw_dom(
            scope,
            "InvalidCharacterError",
            "the attribute name is not a valid name",
        );
    }
    settle(scope);
    if source.is_none() && handler.is_none() {
        return;
    }
    let Some(node) = node_arg(scope, args.this().into()) else { return };
    if let Some(name) = source {
        crate::media::source_set(scope, node, name);
    }
    body_handler_set(scope, node, handler);
}

/// The type of the event if this is a handler of `<body>` or `<frameset>`,
/// which may be one of the window.
#[inline]
fn body_handler(doc: &lean_dom::Document, node: NodeId, name: lean_dom::Atom) -> Option<String> {
    let is_body = matches!(doc.tag(node), Some(atoms::BODY | atoms::FRAMESET));
    let name = is_body.then(|| doc.atom_str(name))?;
    name.strip_prefix("on").map(str::to_owned)
}

/// Such an attribute was set or taken away, wherever the element is.
fn body_handler_set(scope: &mut v8::PinScope, node: NodeId, kind: Option<String>) {
    use crate::events::{call_prelude, Arg, Call};
    if let Some(kind) = kind {
        call_prelude(scope, Call::BodyHandler, &[Arg::Node(node), Arg::Text(&kind)]);
    }
}

fn valid_attribute_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['\0', '\t', '\n', '\x0c', '\r', ' ', '/', '=', '>'])
}

fn remove_attribute(scope: Scope, args: Args, _rv: Ret) {
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(node) = receiver(scope, &args, &[0]) else { return };
    let (mut handler, mut source) = (None, None);
    {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let State { doc, strings, .. } = state;
        let lower = doc.is_html_element(node);
        if let Some(name) = strings.atom(scope, doc, name, lower, false) {
            // What waits for a picture that nobody wants any more is to know,
            // and a frame notes when its page last said what it shows.
            let tag = doc.tag(node);
            if matches!(tag, Some(atoms::IMG | atoms::IFRAME)) && doc.attr(node, name).is_some() && crate::media::is_source(tag, name) {
                source = Some(name);
            }
            handler = doc.attr(node, name).and_then(|_| body_handler(doc, node, name));
            // Cannot fail: the receiver is a live element.
            let first = match doc.has_rare_names(node) {
                true => first_named(doc, node, doc.atom_str(name)),
                false => None,
            };
            let _ = match first {
                Some((Namespace::Other, name)) => {
                    handler = None;
                    state.remove_attribute_ns(node, Namespace::Other, name)
                }
                _ => state.remove_attribute(node, name),
            };
        }
    }
    settle(scope);
    if handler.is_some() || source.is_some() {
        if let Some(node) = node_arg(scope, args.this().into()) {
            if let Some(name) = source {
                crate::media::source_set(scope, node, name);
            }
            body_handler_set(scope, node, handler);
        }
    }
}

fn has_attributes(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    rv.set_bool(state.doc.attrs(node).len() > 0);
}

fn get_attribute_names(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    let names: Vec<v8::Local<v8::Value>> = state
        .doc
        .attrs(node)
        .map(|a| match attribute_prefix(&a) {
            "" => js_name(scope, state.doc.atom_str(a.name)).into(),
            prefix => js_str(scope, &format!("{prefix}{}", state.doc.atom_str(a.name))).into(),
        })
        .collect();
    rv.set(v8::Array::new_with_elements(scope, &names).into());
}

fn inner_html(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    if state.is_xml(node) {
        let xml = lean_dom::serialize_xml_checked(&state.doc, node, false);
        drop(state);
        return return_xml(scope, rv, xml);
    }
    let doc = &state.doc;
    let container = doc.template_contents(node).unwrap_or(node);
    let html: String = doc
        .children(container)
        .map(|c| lean_dom::serialize(doc, c))
        .collect();
    rv.set(js_str(scope, &html).into());
}

fn outer_html(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    if state.is_xml(node) {
        let xml = lean_dom::serialize_xml_checked(&state.doc, node, true);
        drop(state);
        return return_xml(scope, rv, xml);
    }
    rv.set(js_str(scope, &lean_dom::serialize(&state.doc, node)).into());
}

fn return_xml(
    scope: &mut v8::PinScope,
    mut rv: Ret,
    xml: Result<String, lean_dom::NotWellFormed>,
) {
    match xml {
        Ok(xml) => rv.set(js_str(scope, &xml).into()),
        Err(error) => throw_dom(scope, "InvalidStateError", &error.to_string()),
    }
}

/// `serializeXml(node)`
fn serialize_xml(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = ffi::shared(scope).state.borrow();
    let xml = lean_dom::serialize_xml(&state.doc, node);
    rv.set(js_str(scope, &xml).into());
}

/// `classToken(element, token, op)`: 0 tests, 1 adds, 2 removes a class and
/// returns whether the element had it; 3 flips it and returns whether the
/// element has it now.
fn class_token(scope: Scope, args: Args, rv: Ret) {
    change_class(scope, args, rv);
    settle(scope);
}

fn change_class(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(token) = v8::Local::<v8::String>::try_from(args.get(1)) else {
        return;
    };
    let op = args.get(2).uint32_value(scope).unwrap_or(0);
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let State { doc, strings, .. } = state;
    let atom = strings.atom(scope, doc, token, false, false);
    let had = atom.is_some_and(|a| doc.has_class(node, a));
    rv.set_bool(if op == 3 { !had } else { had });
    let op = if op == 3 { 1 + had as u32 } else { op };
    let changes = (op == 1 && !had) || (op == 2 && had);
    if op == 0 || !changes && !(had || state.doc.attr(node, atoms::CLASS).is_some()) {
        return;
    }
    let doc = &state.doc;
    let text = doc.attr(node, atoms::CLASS).unwrap_or("");
    let length: usize = doc.classes(node).iter().map(|&c| doc.atom_str(c).len() + 1).sum();
    let plain = |b: u8| !matches!(b, b'\t' | b'\n' | b'\r' | b'\x0c');
    // Without spaces and doubles to lose.
    let tidy = text.len() + 1 == length.max(1) && text.bytes().all(plain);
    if !changes && tidy && !state.hears_of_attributes() {
        return;
    }
    let classes: Vec<&str> = match tidy {
        true => text.split(' ').filter(|c| !c.is_empty()).collect(),
        // Not from the atoms: the document may have too many names to know all.
        false => doc.class_names(node),
    };
    let value = with_str(scope, token, |token| {
        let mut classes: Vec<&str> = classes;
        if op == 2 {
            classes.retain(|&c| c != token);
        } else if !had {
            classes.push(token);
        }
        classes.join(" ")
    });
    // Cannot fail: `node` is a live element.
    let _ = state.set_attribute(node, atoms::CLASS, &value);
}

// ----- selectors -----

/// Parses the selector argument and runs `f` with it. Throws on bad selectors.
fn with_selector<R>(
    scope: &mut v8::PinScope,
    args: &Args,
    f: impl FnOnce(&mut State, &SelectorList) -> R,
) -> Option<R> {
    let source = to_js_string(scope, args.get(0))?;
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let State {
            doc,
            selectors,
            index,
            live,
            ..
        } = state;
        with_str(scope, source, |s| selectors.get(s, doc, &index.custom, live))
            .map(|list| {
                let versions = (state.index.tree_version, state.version);
                state.memo.begin(versions.0, versions.1, list.volatile);
                f(state, &list)
            })
    };
    match result {
        Ok(r) => Some(r),
        Err(message) => {
            throw_dom(scope, "SyntaxError", &message);
            None
        }
    }
}

/// The first or all elements below `root` that match.
fn select(state: &mut State, list: &SelectorList, root: NodeId, all: bool) -> Rc<[NodeId]> {
    if let Some(found) = state.memo.found(list.number, root).filter(|_| all) {
        return found;
    }
    if list.asked.get() == Some(root) {
        // Script asks this repeatedly. For names there are lists that follow
        // the changes in between.
        let name = list.as_name();
        if let Some((kind, arg)) = name.and_then(|(kind, name)| Some((kind, collections::arg(state, name)?))) {
            return collections::with_nodes(state, Key { root, kind, arg }, |n| {
                if all { n } else { &n[..n.len().min(1)] }.into()
            });
        }
    }
    let mut found = Vec::new();
    let known = list.has_id() && state.indexes_ids_of(root);
    let ids = |id| match state.index.known_id(id).filter(|_| known) {
        None => Lookup::Unknown,
        Some(None) => Lookup::Nobody,
        Some(Some(only)) => Lookup::Only(only),
    };
    list.search(&state.doc, &state.memo, root, ids, |n| {
        found.push(n);
        all
    });
    let found: Rc<[NodeId]> = found.into();
    if all || found.is_empty() {
        if all && !list.volatile && list.asked.get() == Some(root) {
            state.memo.keep_found(list.number, root, &found);
        }
        list.asked.set(Some(root));
    }
    found
}

fn query_selector(scope: Scope, args: Args, mut rv: Ret) {
    let Some(root) = this(&args) else { return };
    let found = with_selector(scope, &args, |state, list| match list.as_id() {
        Some(id) if root == state.doc.root() => state.element_by_id(id),
        _ => select(state, list, root, false).first().copied(),
    });
    if let Some(found) = found {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        return_node(scope, &mut rv, state, found);
    }
}

fn query_selector_all(scope: Scope, args: Args, rv: Ret) {
    let Some(root) = this(&args) else { return };
    let found = with_selector(scope, &args, |state, list| select(state, list, root, true));
    let Some(nodes) = found else { return };
    return_list(scope, args.this(), root, nodes, rv);
}

/// Returns a `NodeList` that never changes.
fn return_list(scope: Scope, this: v8::Local<v8::Object>, root: NodeId, nodes: Rc<[NodeId]>, mut rv: Ret) {
    let id = ffi::shared(scope)
        .state
        .borrow_mut()
        .collections
        .next_list_id();
    let key = Key {
        root,
        kind: Kind::Static,
        arg: id,
    };
    if let Some(list) = new_collection(scope, key, this) {
        let weak = v8::Weak::new(scope, list);
        let change = ffi::shared(scope)
            .state
            .borrow_mut()
            .collections
            .attach(id, weak, nodes);
        rv.set(list.into());
        // V8 only sees a tiny object; telling it about the ids makes it
        // collect dropped lists in time.
        scope.adjust_amount_of_external_allocated_memory(change);
    }
}

/// `nodeList(root, nodes)`: a `NodeList` of these nodes, for lists that the
/// prelude puts together.
fn node_list(scope: Scope, args: Args, rv: Ret) {
    let (Some(root), Ok(this), Ok(nodes)) = (
        node_arg(scope, args.get(0)),
        v8::Local::<v8::Object>::try_from(args.get(0)),
        v8::Local::<v8::Array>::try_from(args.get(1)),
    ) else {
        return;
    };
    let nodes: Vec<_> = (0..list_length(nodes))
        .filter_map(|i| {
            let node = nodes.get_index(scope, i)?;
            node_arg(scope, node)
        })
        .collect();
    return_list(scope, this, root, nodes.into(), rv);
}

fn matches(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    if let Some(hit) = with_selector(scope, &args, |state, list| {
        let place = Place {
            doc: &state.doc,
            scope: node,
            memo: &state.memo,
        };
        list.matches(&place, node)
    }) {
        rv.set_bool(hit);
    }
}

fn closest(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let found = with_selector(scope, &args, |state, list| {
        let doc = &state.doc;
        let place = Place {
            doc,
            scope: node,
            memo: &state.memo,
        };
        let mut around = std::iter::once(node).chain(doc.ancestors(node));
        around.find(|&n| doc.is_element(n) && list.matches(&place, n))
    });
    if let Some(found) = found {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        return_node(scope, &mut rv, state, found);
    }
}

// ----- collections -----

fn new_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    key: Key,
    root: v8::Local<v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    let t = ffi::shared(scope).templates.get()?;
    let template = match key.kind {
        Kind::ChildNodes | Kind::Static | Kind::Name => &t.node_list,
        Kind::All => &t.html_all,
        _ => &t.html_collection,
    };
    let object = v8::Local::new(scope, template).new_instance(scope)?;
    key.store(scope, object);
    object.set_internal_field(collections::FIELDS - 1, root.into());
    Some(object)
}

/// Returns a live collection, reusing a recent object for the same key.
fn return_collection(scope: Scope, args: &Args, rv: Ret, key: Key) {
    return_collection_of(scope, args.this().into(), rv, key);
}

fn return_collection_of(scope: Scope, root: v8::Local<v8::Value>, mut rv: Ret, key: Key) {
    {
        let state = ffi::shared(scope).state.borrow();
        if let Some(object) = state.collections.cached_object(key) {
            return rv.set(object.borrowed(scope).into());
        }
    }
    let Ok(root) = v8::Local::<v8::Object>::try_from(root) else {
        return;
    };
    if let Some(object) = new_collection(scope, key, root) {
        let slot = Slot::new(scope, object);
        let old = ffi::shared(scope)
            .state
            .borrow_mut()
            .collections
            .cache_object(key, slot);
        if let Some(old) = old {
            old.release(scope);
        }
        rv.set(object.into());
    }
}

fn child_nodes(scope: Scope, args: Args, rv: Ret) {
    let Some(root) = this(&args) else { return };
    let key = Key {
        root,
        kind: Kind::ChildNodes,
        arg: 0,
    };
    return_collection(scope, &args, rv, key);
}

fn children(scope: Scope, args: Args, rv: Ret) {
    let Some(root) = this(&args) else { return };
    let key = Key {
        root,
        kind: Kind::Children,
        arg: 0,
    };
    return_collection(scope, &args, rv, key);
}

fn child_element_count(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = this(&args) else { return };
    let state = ffi::shared(scope).state.borrow();
    let doc = &state.doc;
    rv.set_uint32(doc.children(node).filter(|&c| doc.is_element(c)).count() as u32);
}

fn named_collection(scope: Scope, args: &Args, rv: Ret, kind: Kind) {
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(root) = receiver(scope, args, &[0]) else { return };
    let arg = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        with_str(scope, name, |name| collections::arg(state, name))
    };
    let Some(arg) = arg else { return throw_too_many_names(scope) };
    return_collection(scope, args, rv, Key { root, kind, arg });
}

fn get_elements_by_tag_name(scope: Scope, args: Args, rv: Ret) {
    named_collection(scope, &args, rv, Kind::Tag);
}

/// `byNamespace(root, namespace, name)`: `getElementsByTagNameNS`.
fn by_namespace(scope: Scope, args: Args, rv: Ret) {
    let (Some(namespace), Some(name)) = (to_text(scope, args.get(1)), to_text(scope, args.get(2)))
    else {
        return;
    };
    let Some(root) = node_arg(scope, args.get(0)) else {
        return throw_type_error(scope, "Illegal invocation");
    };
    let arg = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        collections::ns_arg(state, &namespace, &name)
    };
    let Some(arg) = arg else { return throw_too_many_names(scope) };
    let kind = Kind::TagNs;
    return_collection_of(scope, args.get(0), rv, Key { root, kind, arg });
}

// Checking a radio changes neither its group nor the tree.
fn radio_version(scope: Scope, _args: Args, mut rv: Ret) {
    let state = ffi::shared(scope).state.borrow();
    rv.set_double(state.index.tree_version as f64 + state.index.radio_version as f64);
}

/// `byName(root, name)`: `getElementsByName`.
fn by_name(scope: Scope, args: Args, rv: Ret) {
    let Some(name) = to_text(scope, args.get(1)) else {
        return;
    };
    let Some(root) = node_arg(scope, args.get(0)) else {
        return throw_type_error(scope, "Illegal invocation");
    };
    let arg = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        collections::arg(state, &name)
    };
    let Some(arg) = arg else { return throw_too_many_names(scope) };
    let kind = Kind::Name;
    return_collection_of(scope, args.get(0), rv, Key { root, kind, arg });
}

/// `elementSet(root, set)`: `document.images` and the like, by their numbers in
/// `collections.rs`.
fn element_set(scope: Scope, args: Args, rv: Ret) {
    let arg = args.get(1).uint32_value(scope).unwrap_or(0);
    let Some(root) = node_arg(scope, args.get(0)) else {
        return;
    };
    let kind = if arg == 7 { Kind::All } else { Kind::Set };
    return_collection_of(scope, args.get(0), rv, Key { root, kind, arg });
}

fn get_elements_by_class_name(scope: Scope, args: Args, rv: Ret) {
    named_collection(scope, &args, rv, Kind::Class);
}

fn collection_length(scope: Scope, args: Args, mut rv: Ret) {
    let Some(key) = Key::load(args.this()) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    rv.set_uint32(collections::length(state, key) as u32);
}

fn collection_item(scope: Scope, args: Args, mut rv: Ret) {
    let Some(key) = Key::load(args.this()) else {
        return;
    };
    let Some(index) = args.get(0).uint32_value(scope) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let node = collections::item(state, key, index);
    return_node(scope, &mut rv, state, node);
}

fn named_item(scope: Scope, args: Args, rv: Ret) {
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(key) = Key::load(args.this()) else {
        return;
    };
    let found = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        with_str(scope, name, |name| all::entry_named(state, key, name))
    };
    all::return_entry(scope, args.this(), name, found, rv);
}

/// Runs `f` with the element that the holder has under the name, if there is
/// one.
fn with_entry(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: &v8::PropertyCallbackArguments,
    f: impl FnOnce(&mut v8::PinScope, v8::Local<v8::String>, all::Entry),
) -> v8::Intercepted {
    crate::frames::about(scope, args.holder(), v8::Intercepted::kNo, |scope| {
        let Some(key) = Key::load(args.holder()) else {
            return v8::Intercepted::kNo;
        };
        let Ok(name) = v8::Local::<v8::String>::try_from(name) else {
            return v8::Intercepted::kNo;
        };
        let found = {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            with_str(scope, name, |name| all::entry_named(state, key, name))
        };
        match found {
            Some(node) => {
                f(scope, name, node);
                v8::Intercepted::kYes
            }
            None => v8::Intercepted::kNo,
        }
    })
}

fn named_getter(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    if crate::events::has_real(scope, args.holder(), name) {
        return crate::events::real_value(scope, args.holder(), name, &mut rv);
    }
    with_entry(scope, name, &args, |scope, name, entry| {
        all::return_entry(scope, args.holder(), name, Some(entry), rv);
        crate::html::complete(scope);
    })
}

fn named_query(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    if crate::events::has_real(scope, args.holder(), name) {
        return crate::events::real_attributes(scope, args.holder(), name, &mut rv);
    }
    with_entry(scope, name, &args, |_, _, _| {
        let attributes = v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_ENUM;
        rv.set_int32(attributes.as_u32() as i32);
    })
}

/// Script can neither set nor delete these properties.
fn refuse_change(scope: &mut v8::PinScope, throws: bool, rv: &mut v8::ReturnValue<v8::Boolean>) {
    rv.set_bool(false);
    if throws {
        throw_type_error(scope, "the property stands for an element of the collection");
    }
}

fn named_setter(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    _value: v8::Local<v8::Value>,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    let throws = args.should_throw_on_error();
    with_entry(scope, name, &args, |scope, _, _| {
        refuse_change(scope, throws, &mut rv)
    })
}

fn named_deleter(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    let throws = args.should_throw_on_error();
    with_entry(scope, name, &args, |scope, _, _| {
        refuse_change(scope, throws, &mut rv)
    })
}

fn named_definer(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    _descriptor: &v8::PropertyDescriptor,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    let throws = args.should_throw_on_error();
    with_entry(scope, name, &args, |scope, _, _| {
        refuse_change(scope, throws, &mut rv)
    })
}

fn named_enumerator(
    scope: &mut v8::PinScope,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    crate::frames::about(scope, args.holder(), (), |scope| {
        let Some(key) = Key::load(args.holder()) else {
            return;
        };
        let names = {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            collections::with_document_nodes(state, key, |doc, nodes| {
                let mut seen = std::collections::HashSet::new();
                let mut names: Vec<v8::Local<v8::Value>> = Vec::new();
                for &n in nodes {
                    let name = doc
                        .attr(n, atoms::NAME)
                        .filter(|_| collections::admits_name(doc, n, key.kind));
                    for name in [doc.attr(n, atoms::ID), name].into_iter().flatten() {
                        // Canonical indices are already handled by indexed_enumerator.
                        if !name.is_empty() && all::index(name).is_none() && seen.insert(name) {
                            names.push(js_str(scope, name).into());
                        }
                    }
                }
                names
            })
        };
        rv.set(v8::Array::new_with_elements(scope, &names));
    })
}

fn indexed_getter(
    scope: &mut v8::PinScope,
    index: u32,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    crate::frames::about(scope, args.holder(), v8::Intercepted::kNo, |scope| {
        let Some(key) = Key::load(args.holder()) else {
            return v8::Intercepted::kNo;
        };
        let object = {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            collections::item(state, key, index).and_then(|n| wrap(scope, state, n))
        };
        crate::html::complete(scope);
        match object {
            Some(object) => {
                rv.set(object.into());
                v8::Intercepted::kYes
            }
            None => v8::Intercepted::kNo,
        }
    })
}

fn indexed_query(
    scope: &mut v8::PinScope,
    index: u32,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    crate::frames::about(scope, args.holder(), v8::Intercepted::kNo, |scope| {
        let Some(key) = Key::load(args.holder()) else {
            return v8::Intercepted::kNo;
        };
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if collections::item(state, key, index).is_none() {
            return v8::Intercepted::kNo;
        }
        rv.set_int32(v8::PropertyAttribute::READ_ONLY.as_u32() as i32);
        v8::Intercepted::kYes
    })
}

fn indexed_enumerator(
    scope: &mut v8::PinScope,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    crate::frames::about(scope, args.holder(), (), |scope| {
        let Some(key) = Key::load(args.holder()) else {
            return;
        };
        let len = {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            collections::length(state, key) as u32
        };
        let keys: Vec<v8::Local<v8::Value>> = (0..len)
            .map(|i| v8::Integer::new_from_unsigned(scope, i).into())
            .collect();
        rv.set(v8::Array::new_with_elements(scope, &keys));
    })
}

// ----- timers -----

fn function_arg<'s>(
    scope: &v8::PinScope<'s, '_>,
    args: &Args<'s>,
) -> Option<v8::Local<'s, v8::Function>> {
    let function = v8::Local::<v8::Function>::try_from(args.get(0)).ok();
    if function.is_none() {
        throw_type_error(scope, "parameter 1 is not of type 'Function'");
    }
    function
}

fn set_timer<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, mut rv: Ret, repeat: bool) {
    let function = match v8::Local::<v8::Function>::try_from(args.get(0)) {
        Ok(f) => f,
        Err(_) => {
            // A string is compiled now and run later.
            let of = if ffi::shared(scope).inside.is_some() { "WorkerGlobalScope" } else { "Window" };
            let sink = format!("{of} {}", if repeat { "setInterval" } else { "setTimeout" });
            let Some(text) = policy::admit(scope, policy::Trusted::Script, &sink, None, args.get(0)) else {
                return;
            };
            let Some(text) = to_text(scope, text) else {
                return;
            };
            let shared = ffi::shared(scope);
            if !shared.place.allows_scripts() || !policy::allows(shared, ContentKind::Eval, &text) {
                return throw_eval_error(scope);
            }
            if !may_compile(scope, text.len()) {
                return throw_type_error(scope, TOO_MUCH_SOURCE);
            }
            let source = js_str(scope, &text);
            let mut source = v8::script_compiler::Source::new(source, None);
            let Some(f) = v8::script_compiler::compile_function(
                scope,
                &mut source,
                &[],
                &[],
                v8::script_compiler::CompileOptions::NoCompileOptions,
                v8::script_compiler::NoCacheReason::NoReason,
            ) else {
                return;
            };
            crate::frames::note_script(scope, f.script_id());
            f
        }
    };
    let Some(delay) = args.get(1).int32_value(scope) else {
        return;
    };
    let call = Call {
        function: v8::Global::new(scope, function),
        args: (2..args.length())
            .map(|i| v8::Global::new(scope, args.get(i)))
            .collect(),
        from: crate::frames::stranger(scope, function.into()),
    };
    let now = now(scope);
    let shared = ffi::shared(scope);
    if shared.queues.borrow().timer_count() >= shared.limits.timers {
        return throw_dom(scope, "QuotaExceededError", "too many timers");
    }
    let id = shared
        .queues
        .borrow_mut()
        .set_timer(call, f64::from(delay), repeat, now);
    rv.set_uint32(id);
}

fn throw_eval_error(scope: &mut v8::PinScope) {
    // V8's API makes all errors but this one, so it takes the constructor.
    let make = |scope: &mut v8::PinScope<'_, '_>| -> Option<()> {
        v8::scope!(let scope, scope);
        let global = scope.get_current_context().global(scope);
        let key = js_name(scope, "EvalError");
        let class = global.get(scope, key.into())?;
        let class = v8::Local::<v8::Function>::try_from(class).ok()?;
        let message = js_str(
            scope,
            "refused to compile a string: the content security policy forbids it",
        );
        let error = class.new_instance(scope, &[message.into()])?;
        scope.throw_exception(error.into());
        Some(())
    };
    make(scope);
}

fn set_timeout<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, rv: Ret) {
    set_timer(scope, args, rv, false);
}

fn set_interval<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, rv: Ret) {
    set_timer(scope, args, rv, true);
}

fn clear_timer(scope: Scope, args: Args, _rv: Ret) {
    if let Some(id) = args.get(0).uint32_value(scope) {
        ffi::shared(scope).queues.borrow_mut().clear_timer(id);
    }
}

fn queue_microtask(scope: Scope, args: Args, _rv: Ret) {
    if let Some(function) = function_arg(scope, &args) {
        scope.enqueue_microtask(function);
    }
}

fn request_animation_frame(scope: Scope, args: Args, mut rv: Ret) {
    if let Some(function) = function_arg(scope, &args) {
        let shared = ffi::shared(scope);
        if shared.queues.borrow().frames.len() >= shared.limits.timers {
            return throw_dom(
                scope,
                "QuotaExceededError",
                "too many animation frame callbacks",
            );
        }
        let call = Call {
            from: crate::frames::stranger(scope, function.into()),
            function: v8::Global::new(scope, function),
            args: Vec::new(),
        };
        let id = ffi::shared(scope).queues.borrow_mut().request_frame(call);
        rv.set_uint32(id);
    }
}

fn cancel_animation_frame(scope: Scope, args: Args, _rv: Ret) {
    if let Some(id) = args.get(0).uint32_value(scope) {
        ffi::shared(scope).queues.borrow_mut().cancel_frame(id);
    }
}

// ----- functions for the prelude -----

/// `eventPath(target, handler)`, `false` if there are shadow roots, for which
/// there is `composedEvent`: the target followed by those of its
/// ancestors that can have a listener: script has seen them, or they have the
/// attribute `handler` (`onclick`). `undefined` if the target is not a node.
/// If a document may be at the end, `undefined` follows, where the prelude puts
/// the window.
fn event_path(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let State {
        doc,
        wrappers,
        strings,
        ..
    } = &mut *state;
    if doc.has_shadow_roots() {
        return rv.set_bool(false);
    }
    let handler = v8::Local::<v8::String>::try_from(args.get(1))
        .ok()
        .and_then(|name| strings.atom(scope, doc, name, false, false));
    let mut path: Vec<v8::Local<v8::Value>> = Vec::new();
    let mut unseen = Vec::new();
    for n in std::iter::once(node).chain(doc.ancestors(node)) {
        match wrappers.get(n) {
            Some(g) => path.push(g.local(scope).into()),
            None if handler.is_some_and(|h| doc.attr(n, h).is_some()) => {
                unseen.push((path.len(), n));
                path.push(v8::null(scope).into());
            }
            None => {}
        }
    }
    let top = doc.ancestors(node).last().unwrap_or(node);
    let has_window = matches!(doc.kind(top), Some(NodeKind::Document | NodeKind::DocumentFragment));
    for (at, n) in unseen {
        if let Some(object) = wrap(scope, state, n) {
            path[at] = object.into();
        }
    }
    if has_window && !path.is_empty() {
        path.push(v8::undefined(scope).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &path).into());
}

/// `log(level, message)`
fn log(scope: Scope, args: Args, _rv: Ret) {
    let level = match args.get(0).uint32_value(scope) {
        Some(0) => LogLevel::Debug,
        Some(2) => LogLevel::Info,
        Some(3) => LogLevel::Warn,
        Some(4) => LogLevel::Error,
        _ => LogLevel::Log,
    };
    let Some(message) = to_text(scope, args.get(1)) else {
        return;
    };
    ffi::shared(scope).host.borrow_mut().log(level, &message);
}

/// `report(exception)`: an exception from an event listener.
fn report_error(scope: Scope, args: Args, _rv: Ret) {
    let thrown = crate::event_loop::describe(scope, args.get(0), "Uncaught");
    crate::event_loop::report(scope, thrown);
}

/// With a sixth argument (XHR timeout in milliseconds), returns a filtered
/// response or an error name directly. Otherwise returns the request id, or a
/// string saying why the request was not made. `headers` is a flat array of
/// strings, `body` a byte array or null, `options` an array of mode,
/// credentials, redirect and cache as numbers, then integrity, referrer
/// (undefined for the page), referrer policy, and keepalive.
fn start_fetch(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let Some(href) = to_text(scope, args.get(0)) else {
        return;
    };
    let Some(url) = shared.state.borrow_mut().resolve(&href).map(String::from) else {
        return rv.set(js_name(scope, "invalid URL").into());
    };
    let Some(method) = to_text(scope, args.get(1)) else {
        return;
    };
    let list = |value| v8::Local::<v8::Array>::try_from(value).ok();
    let text = |scope: &mut v8::PinScope, list: Option<v8::Local<v8::Array>>, i| {
        let value = list
            .and_then(|l| l.get_index(scope, i))
            .filter(|v| v.is_string())?;
        to_text(scope, value)
    };
    // The prelude refuses them too, but script can change what that relies on.
    if ["CONNECT", "TRACE", "TRACK"].iter().any(|m| method.eq_ignore_ascii_case(m)) {
        return rv.set(js_name(scope, "the method is not allowed").into());
    }
    let mut headers = Vec::new();
    let flat = list(args.get(2));
    for i in 0..flat.map_or(0, |f| list_length(f) / 2) {
        let pair = (text(scope, flat, i * 2), text(scope, flat, i * 2 + 1));
        if let (Some(name), Some(value)) = pair {
            headers.push((name, value));
        }
    }
    // Most bodies are text, which goes into the request itself.
    let mut bytes = None;
    let body = v8::Local::<v8::ArrayBufferView>::try_from(args.get(3))
        .ok()
        .map(|view| {
            let mut data = vec![0; view.byte_length()];
            view.copy_contents(&mut data);
            String::from_utf8(data).unwrap_or_else(|e| {
                let lossy = String::from_utf8_lossy(e.as_bytes()).into_owned();
                bytes = Some(e.into_bytes());
                lossy
            })
        });
    let given = list(args.get(4));
    let number = |scope: &mut v8::PinScope, i| {
        given
            .and_then(|l| l.get_index(scope, i))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
    };
    let options = FetchOptions {
        mode: match number(scope, 0) {
            1 => FetchMode::NoCors,
            2 => FetchMode::SameOrigin,
            _ => FetchMode::Cors,
        },
        credentials: match number(scope, 1) {
            1 => FetchCredentials::Omit,
            2 => FetchCredentials::Include,
            _ => FetchCredentials::SameOrigin,
        },
        redirect: match number(scope, 2) {
            1 => FetchRedirect::Error,
            2 => FetchRedirect::Manual,
            _ => FetchRedirect::Follow,
        },
        cache: match number(scope, 3) {
            1 => FetchCache::NoStore,
            2 => FetchCache::Reload,
            3 => FetchCache::NoCache,
            4 => FetchCache::ForceCache,
            5 => FetchCache::OnlyIfCached,
            _ => FetchCache::Default,
        },
        integrity: text(scope, given, 4).unwrap_or_default(),
        referrer: text(scope, given, 5),
        referrer_policy: text(scope, given, 6).unwrap_or_default(),
        keepalive: number(scope, 7) != 0,
        fetch_event: number(scope, 8),
        body: bytes,
    };
    let id = {
        let queues = &mut *shared.queues.borrow_mut();
        if queues.requests() >= shared.limits.fetches {
            return rv.set(js_name(scope, "too many requests at a time").into());
        }
        queues.next_fetch_id(&url)
    };
    let request = FetchRequest {
        id,
        url,
        method,
        headers,
        body,
        worker: None,
    };
    if args.get(5).is_uint32() {
        shared.queues.borrow_mut().fetches.remove(&id);
        let ms = args.get(5).uint32_value(scope).unwrap_or(0);
        let timeout = std::time::Duration::from_millis(if ms == 0 { 5000 } else { ms.min(5000).into() });
        let result = shared.host.borrow_mut().fetch_sync(request, options, timeout);
        let response = match result {
            Ok(r) => r,
            Err(name) => return rv.set(js_name(scope, name).into()),
        };
        let flat: Vec<v8::Local<v8::Value>> = response.headers.iter()
            .flat_map(|(k, v)| [k, v]).map(|s| js_str(scope, s).into()).collect();
        let Some(bytes) = crate::web::byte_array(scope, response.body) else {
            return rv.set(js_name(scope, "NetworkError").into());
        };
        let values = [
            v8::Integer::new(scope, response.status.into()).into(),
            js_str(scope, &response.url).into(),
            v8::Array::new_with_elements(scope, &flat).into(),
            bytes.into(),
        ];
        return rv.set(v8::Array::new_with_elements(scope, &values).into());
    }
    let result = shared.host.borrow_mut().fetch_with(request, options);
    match result {
        Ok(()) => rv.set_uint32(id),
        Err(reason) => {
            shared.queues.borrow_mut().fetches.remove(&id);
            rv.set(js_str(scope, &reason).into());
        }
    }
}

/// The events that elements have attributes and properties for.
const ELEMENT_EVENTS: &str = "webkitanimationend webkitanimationiteration webkitanimationstart webkittransitionend abort \
    animationcancel animationend animationiteration animationstart auxclick command \
    beforeinput beforematch beforetoggle blur cancel canplay canplaythrough change click close \
    contextlost contextmenu contextrestored copy cuechange cut dblclick drag dragend dragenter \
    dragleave dragover dragstart drop durationchange emptied ended error focus formdata \
    gotpointercapture input invalid keydown keypress keyup load loadeddata loadedmetadata \
    loadstart lostpointercapture mousedown mouseenter mouseleave mousemove mouseout mouseover \
    mouseup paste pause play playing pointercancel pointerdown pointerenter pointerleave \
    pointermove pointerout pointerover pointerup progress ratechange reset resize scroll \
    scrollend securitypolicyviolation seeked seeking select selectionchange selectstart \
    slotchange stalled submit suspend timeupdate toggle transitioncancel transitionend transitionrun transitionstart volumechange \
    waiting wheel";

/// Those that `<body>` has for the window.
const WINDOW_EVENTS: &str = "load error blur focus resize scroll afterprint beforeprint beforeunload hashchange \
    languagechange message messageerror offline online pagehide pagereveal pageswap pageshow \
    popstate rejectionhandled storage unhandledrejection unload";

/// Those that all elements have and the window does not.
const FULLSCREEN_EVENTS: &str = "fullscreenchange fullscreenerror";

/// Those that nothing has a property for: scripts ask `'ontouchstart' in window` whether there
/// is a touch screen, and `navigator.maxTouchPoints` and `(pointer: fine)` say that there is
/// none. An attribute of such a name is code all the same.
const TOUCH_EVENTS: &str = "touchcancel touchend touchmove touchstart";

/// `handlerNames(which)`: the events of elements, or of the window with 1.
fn handler_names(scope: Scope, args: Args, mut rv: Ret) {
    let names = if args.get(0).is_undefined() { ELEMENT_EVENTS } else { WINDOW_EVENTS };
    rv.set(js_str(scope, names).into());
}

/// Whether an element can have an attribute with a handler for this event. Not
/// a question for the prototypes, whose properties a page can delete.
pub(crate) fn has_handler(kind: &str) -> bool {
    [ELEMENT_EVENTS, WINDOW_EVENTS, FULLSCREEN_EVENTS, TOUCH_EVENTS].iter().any(|all| all.split(' ').any(|n| n == kind))
}

/// `isHandler(name)`: the same by the name of the attribute.
fn is_handler(scope: Scope, args: Args, mut rv: Ret) {
    let name = to_text(scope, args.get(0)).unwrap_or_default();
    rv.set_bool(name.strip_prefix("on").is_some_and(has_handler));
}

/// `handler(target, type, source, form)`: compiles an event handler attribute
/// as the HTML standard says: a function whose scope chain is the element, its
/// form and the document. `null` if the content security policy forbids it,
/// `undefined` if the document has no window, so that nothing runs in it yet;
/// throws what the compiler throws.
fn compile_handler(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let (Some(name), Some(source)) = (to_text(scope, args.get(1)), to_text(scope, args.get(2)))
    else {
        return;
    };
    let shared = ffi::shared(scope);
    if node_arg(scope, args.get(0)).is_some_and(|n| shared.state.borrow().is_windowless(n)) {
        return rv.set_undefined();
    }
    if !shared.place.allows_scripts() || !policy::allows(shared, ContentKind::Handler, &source) {
        return;
    }
    if !may_compile(scope, source.len()) {
        return throw_type_error(scope, TOO_MUCH_SOURCE);
    }
    let (document, url) = {
        let state = &mut *shared.state.borrow_mut();
        let root = state.doc.root();
        let Some(document) = wrap(scope, state, root) else {
            return;
        };
        (document, js_str(scope, &state.url))
    };
    // The last one is the innermost scope. A handler on the window sees only
    // the document.
    let mut chain = vec![document];
    let form = v8::Local::<v8::Object>::try_from(args.get(3)).ok();
    let node = node_arg(scope, args.get(0));
    if let Some(node) = node {
        // Other elements and events have no such attributes.
        let space = shared.state.borrow().doc.namespace(node);
        if !matches!(space, Some(Namespace::Html | Namespace::Svg | Namespace::MathMl)) || !has_handler(&name) {
            return;
        }
    }
    let target = node.and(v8::Local::<v8::Object>::try_from(args.get(0)).ok());
    if let Some(target) = target {
        chain.extend(form);
        chain.push(target);
    }
    let names: &[&str] = if name == "error" && target.is_none() {
        &["event", "source", "lineno", "colno", "error"]
    } else {
        &["event"]
    };
    let names: Vec<v8::Local<v8::String>> = names.iter().map(|n| js_name(scope, n)).collect();
    let origin = v8::ScriptOrigin::new(
        scope,
        url.into(),
        0,
        0,
        false,
        -1,
        None,
        false,
        false,
        false,
        None,
    );
    let text = js_str(scope, &source);
    let mut source = v8::script_compiler::Source::new(text, Some(&origin));
    let function = v8::script_compiler::compile_function(
        scope,
        &mut source,
        &names,
        &chain,
        v8::script_compiler::CompileOptions::NoCompileOptions,
        v8::script_compiler::NoCacheReason::NoReason,
    );
    if let Some(function) = function {
        crate::frames::note_script(scope, function.script_id());
        function.set_name(js_str(scope, &format!("on{name}")));
        rv.set(function.into());
    }
}

/// `runUrl(url)`: queues the script of a `javascript:` URL.
fn run_javascript_url(scope: Scope, args: Args, _rv: Ret) {
    if let Some(url) = to_text(scope, args.get(0)) {
        crate::frames::steer_to_script(scope, &url);
    }
}

/// `nonce(element, value)`: the `nonce` property, which stays readable when
/// the attribute is hidden. Sets it if there is a value.
/// `encoding(0)`: `characterSet` of the document.
fn encoding(scope: Scope, args: Args, mut rv: Ret) {
    let document = node_arg(scope, args.get(0));
    let state = ffi::shared(scope).state.borrow();
    let inert = document.is_some_and(|n| state.inert.contains_key(&n));
    let name = if inert { "UTF-8" } else { state.encoding };
    rv.set(js_str(scope, name).into());
}

/// `contentType(document)`
fn content_type(scope: Scope, args: Args, mut rv: Ret) {
    let document = node_arg(scope, args.get(0));
    let state = ffi::shared(scope).state.borrow();
    let name = state.content_type(document.unwrap_or(state.doc.root()));
    rv.set(js_name(scope, name).into());
}

fn element_nonce(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let shared = ffi::shared(scope);
    if args.length() > 1 {
        let Some(value) = to_text(scope, args.get(1)) else {
            return;
        };
        let Some(node) = still(scope, args.get(0)) else { return };
        policy::set_nonce(shared, &mut shared.state.borrow_mut(), node, &value);
        return settle(scope);
    }
    let state = shared.state.borrow();
    rv.set(js_str(scope, policy::nonce(&state, node)).into());
}

/// `setStyle(element, text)`: the `style` attribute as the CSS object model
/// writes it, which no policy restricts.
fn set_style(scope: Scope, args: Args, _rv: Ret) {
    let Some(text) = to_js_string(scope, args.get(1)) else {
        return;
    };
    let Some(node) = still(scope, args.get(0)) else { return };
    {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if state.doc.is_element(node) {
            let _ = with_str(scope, text, |text| {
                state.set_attribute(node, atoms::STYLE, text)
            });
        }
    }
    settle(scope);
}

/// `sheetText(style, text, append)`: the text of a `<style>` element after a
/// change through the CSS object model.
fn set_sheet_text(scope: Scope, args: Args, _rv: Ret) {
    let Some(text) = to_js_string(scope, args.get(1)) else {
        return;
    };
    let append = args.get(2).is_true();
    if !reserve_nodes(scope, 1) {
        return;
    }
    let Some(node) = still(scope, args.get(0)) else { return };
    {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if state.doc.tag(node) == Some(atoms::STYLE) {
            with_str(scope, text, |text| {
                policy::trusted_style(state, node, |state| {
                    // Cannot fail: a live element takes text.
                    let _ = if append {
                        let new = state.doc.create_text(text);
                        state.insert(node, new, None)
                    } else {
                        state.set_text_content(node, text)
                    };
                });
            });
        }
    }
    settle(scope);
}

/// `cookie()` reads `document.cookie`, `cookie(text)` sets one. `undefined` if
/// the host has no cookies.
fn cookie(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let url = shared.state.borrow().url.clone();
    let Some(known) = shared.host.borrow_mut().document_cookie(&url) else {
        return;
    };
    if args.length() == 0 {
        return rv.set(js_str(scope, &known).into());
    }
    let Some(text) = to_text(scope, args.get(0)) else {
        return;
    };
    shared.host.borrow_mut().set_document_cookie(&url, &text);
    rv.set_bool(true);
}

fn online(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_bool(ffi::shared(scope).online.get());
}

/// `environment()`: values the prelude's `navigator`, `location` and window
/// size are made of.
fn environment(scope: Scope, _args: Args, mut rv: Ret) {
    let state = ffi::shared(scope).state.borrow();
    let undefined: v8::Local<v8::Value> = v8::undefined(scope).into();
    let inside = ffi::shared(scope).inside.as_ref();
    drop(state);
    let origin = ffi::shared(scope).origin();
    let feeds = crate::media::feeds(ffi::shared(scope));
    let state = ffi::shared(scope).state.borrow();
    let services = workers::service::kind(ffi::shared(scope));
    let values: [v8::Local<v8::Value>; 13] = [
        js_str(scope, &state.user_agent).into(),
        js_str(scope, &state.languages).into(),
        js_str(scope, &state.url).into(),
        v8::Integer::new_from_unsigned(scope, state.viewport.0).into(),
        v8::Integer::new_from_unsigned(scope, state.viewport.1).into(),
        v8::Number::new(scope, state.device_pixel_ratio).into(),
        // The port and the name of the worker this is.
        inside.map_or(undefined, |i| {
            v8::Integer::new_from_unsigned(scope, i.port_id.get()).into()
        }),
        inside.map_or(undefined, |i| match i.worklet_rate() {
            Some(rate) => v8::Number::new(scope, rate).into(),
            None => js_str(scope, &i.name).into(),
        }),
        js_str(scope, origin.text()).into(),
        // Whether there is a `MediaSource`.
        v8::Boolean::new(scope, feeds).into(),
        // What it has to do with service workers.
        v8::Integer::new(scope, services).into(),
        v8::Boolean::new(scope, inside.is_some_and(|i| i.secure_creator())).into(),
        v8::Boolean::new(scope, state.pdf_viewer).into(),
    ];
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `hooks(domException, fire, fetchDone, deliver, reactions, decorate, construct, finish, configure,
/// error, rejection, receive, blob)`
fn set_hooks(scope: Scope, args: Args, _rv: Ret) {
    let hooks = crate::state::Hooks::from_values(scope, |i| args.get(i as i32));
    ffi::shared(scope).state.borrow_mut().hooks = hooks;
}

/// Compare with a hook from the same script, also after snapshot restore.
/// A URL (even the prelude's) can belong to page code. Neither the name
/// property nor a proxy trap should run when printing a function.
fn prelude_name(scope: Scope, args: Args, mut rv: Ret) {
    let value = args.get(0);
    if value.is_proxy() {
        return;
    }
    let Ok(f) = v8::Local::<v8::Function>::try_from(value) else {
        return;
    };
    let id = f.script_id();
    if id <= 0 {
        return;
    }
    crate::frames::at_home_of(scope, f.into(), |scope| {
        let state = ffi::shared(scope).state.borrow();
        if let Some(hook) = &state.hooks.provide {
            if v8::Local::new(scope, hook).script_id() == id {
                rv.set(f.get_name(scope).into());
            }
        }
    });
}

// ----- messages and workers -----

fn number_arg(scope: &mut v8::PinScope, args: &Args, i: i32) -> u32 {
    args.get(i).uint32_value(scope).unwrap_or(0)
}

/// `task(f, x)`: calls `f(x)` as a task of its own. Unlike a timer it is not
/// slowed down.
fn queue_task(scope: Scope, args: Args, _rv: Ret) {
    let Ok(function) = v8::Local::<v8::Function>::try_from(args.get(0)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let queues = &mut *shared.queues.borrow_mut();
    if queues.tasks.len() >= shared.limits.timers {
        return throw_dom(scope, "QuotaExceededError", "too many tasks are waiting");
    }
    queues.tasks.push_back(Call {
        function: v8::Global::new(scope, function),
        args: vec![v8::Global::new(scope, args.get(1))],
        from: None,
    });
}

/// `kind(value)`: how `structuredClone` has to treat an object; the numbers
/// are those in `prelude_work.js`. Unlike `instanceof` it cannot be fooled.
fn kind_of(_scope: Scope, args: Args, mut rv: Ret) {
    let v = args.get(0);
    let kind = if v.is_proxy() || !v.is_object() || v.is_function() {
        10
    } else if v.is_array() {
        1
    } else if v.is_date() {
        2
    } else if v.is_reg_exp() {
        3
    } else if v.is_map() {
        4
    } else if v.is_set() {
        5
    } else if v.is_array_buffer() {
        6
    } else if v.is_array_buffer_view() {
        7
    } else if v.is_native_error() {
        8
    } else if v.is_number_object()
        || v.is_string_object()
        || v.is_boolean_object()
        || v.is_big_int_object()
    {
        9
    } else if v.is_shared_array_buffer()
        || v.is_symbol_object()
        || v.is_promise()
        || v.is_weak_map()
        || v.is_weak_set()
        || v.is_weak_ref()
        || v.is_generator_object()
        || v.is_map_iterator()
        || v.is_set_iterator()
        || v.is_external()
        || v.is_module_namespace_object()
        || v.is_wasm_memory_object()
        || v.is_wasm_module_object()
        || v8::Local::<v8::Object>::try_from(v).is_ok_and(|o| o.internal_field_count() > 0)
    {
        10
    } else {
        0
    };
    rv.set_int32(kind);
}

// addModule serializes graph loads in this scope.
fn worklet_mode(scope: Scope, args: Args, _rv: Ret) {
    let mode = match number_arg(scope, &args, 0) {
        1 => FetchCredentials::Omit,
        2 => FetchCredentials::Include,
        _ => FetchCredentials::SameOrigin,
    };
    if let Some(i) = ffi::shared(scope).inside.as_ref().filter(|i| i.worklet_rate().is_some()) {
        i.worklet_mode.set(Some(mode));
    }
}

/// Whether this is a worker made with a module.
fn is_module_worker(scope: Scope, _args: Args, mut rv: Ret) {
    let inside = ffi::shared(scope).inside.as_ref();
    rv.set_bool(inside.is_some_and(|i| i.module));
}

/// `clone(value, buffers)`
fn clone_value(scope: Scope, args: Args, mut rv: Ret) {
    if let Some(value) = messages::clone(scope, args.get(0), args.get(1)) {
        rv.set(value);
    }
}

/// `ports()`: the numbers of two ports that belong together.
fn port_pair(scope: Scope, _args: Args, mut rv: Ret) {
    let pair = ffi::shared(scope).ports.borrow_mut().pair();
    let Some((a, b)) = pair else {
        return throw_dom(scope, "QuotaExceededError", "too many message ports");
    };
    let ids = [a, b].map(|id| v8::Integer::new_from_unsigned(scope, id).into());
    rv.set(v8::Array::new_with_elements(scope, &ids).into());
}

fn start_port(scope: Scope, args: Args, _rv: Ret) {
    let id = number_arg(scope, &args, 0);
    let shared = ffi::shared(scope);
    shared.ports.borrow().start(id, &shared.mail);
}

fn close_port(scope: Scope, args: Args, _rv: Ret) {
    let id = number_arg(scope, &args, 0);
    ffi::shared(scope).ports.borrow_mut().close(id);
}

/// `send(port, value, buffers, ports)`
fn send_message(scope: Scope, args: Args, _rv: Ret) {
    let port = number_arg(scope, &args, 0);
    messages::send(scope, port, args.get(1), args.get(2), args.get(3), args.get(4).is_true());
}

/// `join(name)`: the number of a new broadcast channel.
fn join_channel(scope: Scope, args: Args, mut rv: Ret) {
    let Some(name) = to_text(scope, args.get(0)) else {
        return;
    };
    match messages::join(scope, name) {
        Some(id) => rv.set_uint32(id),
        None => throw_dom(scope, "QuotaExceededError", "too many broadcast channels"),
    }
}

fn leave_channel(scope: Scope, args: Args, _rv: Ret) {
    let id = number_arg(scope, &args, 0);
    messages::leave(scope, id);
}

/// `broadcast(channel, value)`
fn broadcast(scope: Scope, args: Args, _rv: Ret) {
    let id = number_arg(scope, &args, 0);
    messages::broadcast(scope, id, args.get(1));
}

/// `worker(url, module, name, credentials, source, rate, secureCreator)`: the numbers of the worker
/// and of its port, or a text that says why there is none.
fn create_worker(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(url), Some(name)) = (to_text(scope, args.get(0)), to_text(scope, args.get(2))) else {
        return;
    };
    let credentials = match number_arg(scope, &args, 3) {
        1 => FetchCredentials::Omit,
        2 => FetchCredentials::Include,
        _ => FetchCredentials::SameOrigin,
    };
    let source = match args.get(4) {
        source if source.is_string() => Some(source.to_rust_string_lossy(scope)),
        _ => None,
    };
    let module = args.get(1).is_true();
    let rate = args.get(5).number_value(scope).filter(|r| (3000.0..=384_000.0).contains(r));
    let secure_creator = args.get(6).is_true();
    match workers::create(ffi::shared(scope), &url, module, name, credentials, source, rate, secure_creator) {
        Ok((worker, port)) => {
            let ids = [worker, port].map(|id| v8::Integer::new_from_unsigned(scope, id).into());
            rv.set(v8::Array::new_with_elements(scope, &ids).into());
        }
        Err(why) => rv.set(js_str(scope, &why).into()),
    }
}

fn terminate_worker(scope: Scope, args: Args, _rv: Ret) {
    let id = number_arg(scope, &args, 0);
    workers::terminate(ffi::shared(scope), id);
}

/// `import(url, source)`: `importScripts` with an absolute URL. The source is
/// given if it is that of a blob of the worker.
fn import_script(scope: Scope, args: Args, _rv: Ret) {
    let Some(url) = to_text(scope, args.get(0)) else {
        return;
    };
    let known = match args.get(1) {
        source if source.is_string() => Some(source.to_rust_string_lossy(scope)),
        _ => None,
    };
    workers::import_script(scope, &url, known);
}

/// `shareBlob(url, type, bytes)` in a worker: lets the page know a `blob:` URL
/// as well; without bytes, it is gone.
fn share_blob(scope: Scope, args: Args, _rv: Ret) {
    let Some(inside) = &ffi::shared(scope).inside else {
        return;
    };
    let Some(url) = to_text(scope, args.get(0)) else {
        return;
    };
    let view = v8::Local::<v8::ArrayBufferView>::try_from(args.get(2)).ok();
    if view.is_some_and(|view| !inside.may_share(&url, view.byte_length())) {
        return;
    }
    let data = view.map(|view| {
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        (args.get(1).to_rust_string_lossy(scope), bytes)
    });
    inside.share(url, data);
}

/// `close()` in a worker: what runs goes on, nothing else begins.
fn close_worker(scope: Scope, _args: Args, _rv: Ret) {
    if let Some(inside) = &ffi::shared(scope).inside {
        inside.closing.set(true);
    }
}

fn performance_now(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    rv.set_double(coarse(shared.now() - shared.time_origin.get()));
}

/// `idleTime()`: see [`JsHost::idle_time`](crate::JsHost::idle_time).
fn idle_time(scope: Scope, _args: Args, mut rv: Ret) {
    let time = ffi::shared(scope).host.borrow_mut().idle_time();
    rv.set_double(if time > 0.0 { time.min(50.0) } else { 0.0 });
}

fn reports_performance(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_bool(ffi::shared(scope).host.borrow_mut().reports_performance());
}

/// `unixTime()`: what `Date.now()` is to return, or `undefined` for V8's clock.
fn unix_time(scope: Scope, _args: Args, mut rv: Ret) {
    if let Some(time) = ffi::shared(scope).unix_time() {
        rv.set_double(time.floor());
    }
}

/// Script gets times in steps of 100 microseconds: enough to measure itself,
/// too coarse to time the caches of the processor (High Resolution Time,
/// "coarsen time" without cross-origin isolation).
pub(crate) fn coarse(ms: f64) -> f64 {
    // Divided, not multiplied by 0.1, so that the steps print as such.
    (ms * 10.0).floor() / 10.0
}
