//! The `HTML*Element` and `SVG*Element` interfaces, made when first used.
//!
//! A page meets a few dozen of them, so building all prototypes up front would
//! only cost start time. The prelude adds the members of each interface when
//! its prototype comes into being.
//!
//! That is JavaScript, and JavaScript the page may have tampered with (a
//! patched `String.prototype.split` is enough), so it must not run while the
//! document is borrowed. A wrapper made inside a native function therefore
//! only notes that its interface lacks members; [`complete`] adds them when
//! the function is about to return, before script sees the object.

use lean_dom::{atoms as a, Atom};

use crate::bindings::{Args, Ret, Scope, Templates};
use crate::ffi;
use crate::state::Shared;
use crate::strings::js_name;

/// Interface names and the elements that have them. The parent is
/// `HTMLElement` unless noted in [`parent`].
const TABLE: &[(&str, &[Atom])] = &[
    ("HTMLDivElement", &[a::DIV]),
    ("HTMLSpanElement", &[a::SPAN]),
    ("HTMLAnchorElement", &[a::A]),
    ("HTMLParagraphElement", &[a::P]),
    ("HTMLHtmlElement", &[a::HTML]),
    ("HTMLHeadElement", &[a::HEAD]),
    ("HTMLBodyElement", &[a::BODY]),
    ("HTMLTitleElement", &[a::TITLE]),
    ("HTMLBaseElement", &[a::BASE]),
    ("HTMLLinkElement", &[a::LINK]),
    ("HTMLMetaElement", &[a::META]),
    ("HTMLStyleElement", &[a::STYLE]),
    ("HTMLScriptElement", &[a::SCRIPT]),
    ("HTMLTemplateElement", &[a::TEMPLATE]),
    ("HTMLSlotElement", &[a::SLOT]),
    (
        "HTMLHeadingElement",
        &[a::H1, a::H2, a::H3, a::H4, a::H5, a::H6],
    ),
    ("HTMLHRElement", &[a::HR]),
    ("HTMLPreElement", &[a::PRE, a::LISTING, a::XMP]),
    ("HTMLQuoteElement", &[a::BLOCKQUOTE, a::Q]),
    ("HTMLOListElement", &[a::OL]),
    ("HTMLUListElement", &[a::UL]),
    ("HTMLLIElement", &[a::LI]),
    ("HTMLDListElement", &[a::DL]),
    ("HTMLMenuElement", &[a::MENU]),
    ("HTMLDataElement", &[a::DATA]),
    ("HTMLTimeElement", &[a::TIME]),
    ("HTMLBRElement", &[a::BR]),
    ("HTMLModElement", &[a::INS, a::DEL]),
    ("HTMLPictureElement", &[a::PICTURE]),
    ("HTMLSourceElement", &[a::SOURCE]),
    ("HTMLImageElement", &[a::IMG]),
    ("HTMLIFrameElement", &[a::IFRAME]),
    ("HTMLEmbedElement", &[a::EMBED]),
    ("HTMLObjectElement", &[a::OBJECT]),
    ("HTMLMediaElement", &[]),
    ("HTMLVideoElement", &[a::VIDEO]),
    ("HTMLAudioElement", &[a::AUDIO]),
    ("HTMLTrackElement", &[a::TRACK]),
    ("HTMLCanvasElement", &[a::CANVAS]),
    ("HTMLMapElement", &[a::MAP]),
    ("HTMLAreaElement", &[a::AREA]),
    ("HTMLTableElement", &[a::TABLE]),
    ("HTMLTableCaptionElement", &[a::CAPTION]),
    ("HTMLTableColElement", &[a::COLGROUP, a::COL]),
    ("HTMLTableSectionElement", &[a::TBODY, a::THEAD, a::TFOOT]),
    ("HTMLTableRowElement", &[a::TR]),
    ("HTMLTableCellElement", &[a::TD, a::TH]),
    ("HTMLFormElement", &[a::FORM]),
    ("HTMLLabelElement", &[a::LABEL]),
    ("HTMLInputElement", &[a::INPUT]),
    ("HTMLButtonElement", &[a::BUTTON]),
    ("HTMLSelectElement", &[a::SELECT]),
    ("HTMLDataListElement", &[a::DATALIST]),
    ("HTMLOptGroupElement", &[a::OPTGROUP]),
    ("HTMLOptionElement", &[a::OPTION]),
    ("HTMLTextAreaElement", &[a::TEXTAREA]),
    ("HTMLOutputElement", &[a::OUTPUT]),
    ("HTMLProgressElement", &[a::PROGRESS]),
    ("HTMLMeterElement", &[a::METER]),
    ("HTMLFieldSetElement", &[a::FIELDSET]),
    ("HTMLLegendElement", &[a::LEGEND]),
    ("HTMLDetailsElement", &[a::DETAILS]),
    ("HTMLDialogElement", &[a::DIALOG]),
    ("HTMLParamElement", &[a::PARAM]),
    ("HTMLFontElement", &[a::FONT]),
    ("HTMLDirectoryElement", &[a::DIR]),
    ("HTMLFrameSetElement", &[a::FRAMESET]),
    ("HTMLFrameElement", &[a::FRAME]),
    ("HTMLMarqueeElement", &[a::MARQUEE]),
    ("HTMLUnknownElement", &[]),
];

/// Elements of HTML that are just `HTMLElement`s. All other names without a
/// hyphen are unknown.
const NO_OWN: &[Atom] = &[
    a::ABBR, a::ACRONYM, a::ADDRESS, a::ARTICLE, a::ASIDE, a::B, a::BASEFONT, a::BDI,
    a::BDO, a::BIG, a::CENTER, a::CITE, a::CODE, a::DD, a::DFN, a::DT,
    a::EM, a::FIGCAPTION, a::FIGURE, a::FOOTER, a::HEADER, a::HGROUP, a::I, a::KBD,
    a::MAIN, a::MARK, a::NAV, a::NOBR, a::NOEMBED, a::NOFRAMES, a::NOSCRIPT, a::PLAINTEXT,
    a::RB, a::RP, a::RT, a::RTC, a::RUBY, a::S, a::SAMP, a::SEARCH,
    a::SECTION, a::SMALL, a::STRIKE, a::STRONG, a::SUB, a::SUMMARY, a::SUP, a::TT,
    a::U, a::VAR, a::WBR,
];
/// Stands for them in `Interfaces::by_tag`.
const PLAIN_ROW: u8 = u8::MAX;

const GRAPHICS: &str = "SVGGraphicsElement";
const GEOMETRY: &str = "SVGGeometryElement";
const GRADIENT: &str = "SVGGradientElement";
const POSITIONED: &str = "SVGTextPositioningElement";
const CONTENT: &str = "SVGTextContentElement";
const ANIMATION: &str = "SVGAnimationElement";
const PLAIN: &str = "SVGElement";

/// Interfaces outside HTML: name, parent and element (none if abstract).
const FOREIGN: &[(&str, &str, &str)] = &[
    ("SVGPathElement", GEOMETRY, "path"),
    ("SVGGElement", GRAPHICS, "g"),
    ("SVGSVGElement", GRAPHICS, "svg"),
    ("SVGUseElement", GRAPHICS, "use"),
    ("SVGCircleElement", GEOMETRY, "circle"),
    ("SVGRectElement", GEOMETRY, "rect"),
    ("SVGLineElement", GEOMETRY, "line"),
    ("SVGPolygonElement", GEOMETRY, "polygon"),
    ("SVGPolylineElement", GEOMETRY, "polyline"),
    ("SVGEllipseElement", GEOMETRY, "ellipse"),
    ("SVGTextElement", POSITIONED, "text"),
    ("SVGTSpanElement", POSITIONED, "tspan"),
    ("SVGAElement", GRAPHICS, "a"),
    ("SVGTitleElement", PLAIN, "title"),
    ("SVGDescElement", PLAIN, "desc"),
    ("SVGDefsElement", GRAPHICS, "defs"),
    ("SVGSymbolElement", GRAPHICS, "symbol"),
    ("SVGStopElement", PLAIN, "stop"),
    ("SVGLinearGradientElement", GRADIENT, "linearGradient"),
    ("SVGRadialGradientElement", GRADIENT, "radialGradient"),
    ("SVGClipPathElement", PLAIN, "clipPath"),
    ("SVGMaskElement", PLAIN, "mask"),
    ("SVGPatternElement", PLAIN, "pattern"),
    ("SVGMarkerElement", PLAIN, "marker"),
    ("SVGImageElement", GRAPHICS, "image"),
    ("SVGForeignObjectElement", GRAPHICS, "foreignObject"),
    ("SVGFilterElement", PLAIN, "filter"),
    ("SVGFEColorMatrixElement", PLAIN, "feColorMatrix"),
    ("SVGStyleElement", PLAIN, "style"),
    ("SVGScriptElement", PLAIN, "script"),
    ("SVGSwitchElement", GRAPHICS, "switch"),
    ("SVGViewElement", PLAIN, "view"),
    ("SVGMetadataElement", PLAIN, "metadata"),
    ("SVGTextPathElement", CONTENT, "textPath"),
    ("SVGAnimateElement", ANIMATION, "animate"),
    ("SVGAnimateTransformElement", ANIMATION, "animateTransform"),
    ("SVGAnimateMotionElement", ANIMATION, "animateMotion"),
    ("SVGSetElement", ANIMATION, "set"),
    (GRAPHICS, PLAIN, ""),
    (GEOMETRY, GRAPHICS, ""),
    (GRADIENT, PLAIN, ""),
    (CONTENT, GRAPHICS, ""),
    (POSITIONED, CONTENT, ""),
    (ANIMATION, PLAIN, ""),
    ("MathMLElement", "Element", ""),
];

const ROWS: usize = TABLE.len() + FOREIGN.len();

fn name_of(row: usize) -> &'static str {
    match TABLE.get(row) {
        Some((name, _)) => name,
        None => FOREIGN[row - TABLE.len()].0,
    }
}

fn parent_of(row: usize) -> &'static str {
    match row.checked_sub(TABLE.len()) {
        Some(i) => FOREIGN[i].1,
        None if matches!(TABLE[row].0, "HTMLVideoElement" | "HTMLAudioElement") => {
            "HTMLMediaElement"
        }
        None => "HTMLElement",
    }
}

/// The row of a parent, unless the templates hold it.
fn row_named(name: &str) -> Option<usize> {
    if matches!(name, "HTMLElement" | PLAIN | "Element") {
        return None;
    }
    let foreign = || {
        FOREIGN
            .iter()
            .position(|t| t.0 == name)
            .map(|i| i + TABLE.len())
    };
    TABLE.iter().position(|t| t.0 == name).or_else(foreign)
}

struct Made {
    function: v8::Global<v8::FunctionTemplate>,
    instance: v8::Global<v8::ObjectTemplate>,
    /// Whether the prelude has added the members in this context.
    decorated: bool,
}

/// Whether an element can be defined under a name.
fn may_be_custom(name: &str) -> bool {
    const TAKEN: [&str; 9] = [
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
        "",
    ];
    name.contains('-')
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.contains(|c: char| c.is_ascii_uppercase())
        && !TAKEN.contains(&name)
}

#[derive(Default)]
pub(crate) struct Interfaces {
    made: Vec<Option<Made>>,
    /// Tag atom -> table row + 1, for the atoms known up front.
    by_tag: Vec<u8>,
    /// Rows whose wrappers exist but whose members do not.
    pending: Vec<usize>,
    /// Wrappers of CDATA sections (true) and processing instructions, which
    /// are made like those of texts and comments.
    undressed: Vec<(v8::Global<v8::Object>, bool)>,
}

impl Interfaces {
    /// Whether no interface has been made yet.
    pub fn is_empty(&self) -> bool {
        self.made.iter().all(Option::is_none)
    }

    /// Prototypes belong to a context; a new one needs its members again.
    pub fn new_context(&mut self) {
        for made in self.made.iter_mut().flatten() {
            made.decorated = false;
        }
        self.pending.clear();
    }

    /// `name` is that of the tag.
    fn row(&mut self, tag: Atom, name: &str) -> Option<usize> {
        if self.by_tag.is_empty() {
            for (i, (_, tags)) in TABLE.iter().enumerate() {
                for tag in *tags {
                    let at = tag.index() as usize;
                    if self.by_tag.len() <= at {
                        self.by_tag.resize(at + 1, 0);
                    }
                    self.by_tag[at] = i as u8 + 1;
                }
            }
            for tag in NO_OWN {
                let at = tag.index() as usize;
                if self.by_tag.len() <= at {
                    self.by_tag.resize(at + 1, 0);
                }
                self.by_tag[at] = PLAIN_ROW;
            }
        }
        match self.by_tag.get(tag.index() as usize) {
            Some(&PLAIN_ROW) => None,
            None | Some(0) if may_be_custom(name) => None,
            None | Some(0) => row_named("HTMLUnknownElement"),
            Some(&row) => Some(usize::from(row) - 1),
        }
    }
}

/// Makes the template of a row if needed; returns whether its prototype still
/// lacks its members.
fn ensure(scope: &v8::PinScope<'_, '_>, templates: &Templates, row: usize) -> bool {
    let shared = ffi::shared(scope);
    if let Some(made) = shared
        .interfaces
        .borrow()
        .made
        .get(row)
        .and_then(Option::as_ref)
    {
        return !made.decorated;
    }
    let name = parent_of(row);
    let parent = match row_named(name) {
        Some(p) => {
            ensure(scope, templates, p);
            let interfaces = shared.interfaces.borrow();
            interfaces.made[p].as_ref().map(|m| m.function.clone())
        }
        None => templates.function(name).cloned(),
    };
    let (function, instance) = templates.element_interface(scope, name_of(row), parent);
    let interfaces = &mut *shared.interfaces.borrow_mut();
    if interfaces.made.len() < ROWS {
        interfaces.made.resize_with(ROWS, || None);
    }
    interfaces.made[row] = Some(Made {
        function,
        instance,
        decorated: false,
    });
    true
}

/// The constructor of a row, with its prototype complete. `decorate` is the
/// prelude's hook.
fn constructor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    row: usize,
    decorate: Option<v8::Local<v8::Function>>,
) -> Option<v8::Local<'s, v8::Function>> {
    let shared = ffi::shared(scope);
    let bare = ensure(scope, shared.templates.get()?, row);
    let function = {
        let interfaces = shared.interfaces.borrow();
        v8::Local::new(scope, &interfaces.made[row].as_ref()?.function)
    }
    .get_function(scope)?;
    if bare {
        if let Some(made) = shared.interfaces.borrow_mut().made[row].as_mut() {
            made.decorated = true;
        }
        if let Some(decorate) = decorate {
            if let Some(parent) = row_named(parent_of(row)) {
                constructor(scope, parent, Some(decorate));
            }
            let key = js_name(scope, "prototype");
            let proto = function.get(scope, key.into())?;
            let name = js_name(scope, name_of(row));
            let this = v8::undefined(scope).into();
            if decorate.call(scope, this, &[name.into(), proto]).is_none() && scope.is_execution_terminating() {
                // Later once more, from the start.
                if let Some(made) = shared.interfaces.borrow_mut().made[row].as_mut() {
                    made.decorated = false;
                }
                decorate_later(shared, row);
                shared.heap.unfinished.set(true);
            }
        }
    }
    Some(function)
}

fn decorate_later(shared: &Shared, row: usize) {
    let pending = &mut shared.interfaces.borrow_mut().pending;
    if !pending.contains(&row) {
        pending.push(row);
    }
    shared.undecorated.set(true);
}

/// The prototype of an interface that has been used.
pub(crate) fn prototype_named<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
) -> Option<v8::Local<'s, v8::Value>> {
    let row = row_named(name)?;
    let function = {
        let interfaces = ffi::shared(scope).interfaces.borrow();
        v8::Local::new(scope, &interfaces.made.get(row)?.as_ref()?.function)
    }
    .get_function(scope)?;
    let key = js_name(scope, "prototype");
    function.get(scope, key.into())
}

/// The instance template for an HTML element, or `None` for plain
/// `HTMLElement`s. Called with the state borrowed; the members of the
/// interface may be missing until [`complete`] runs.
pub(crate) fn instance_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag: Atom,
    name: &str,
) -> Option<v8::Local<'s, v8::ObjectTemplate>> {
    let row = ffi::shared(scope)
        .interfaces
        .borrow_mut()
        .row(tag, name)?;
    template_of(scope, row)
}

/// The same for the elements of SVG and MathML.
pub(crate) fn foreign_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    svg: bool,
    name: &str,
) -> Option<v8::Local<'s, v8::ObjectTemplate>> {
    let known = |t: &(&str, &str, &str)| {
        if svg {
            t.2 == name && !name.is_empty()
        } else {
            t.1 == "Element"
        }
    };
    let row = FOREIGN.iter().position(known)?;
    template_of(scope, row + TABLE.len())
}

fn template_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    row: usize,
) -> Option<v8::Local<'s, v8::ObjectTemplate>> {
    let shared = ffi::shared(scope);
    if ensure(scope, shared.templates.get()?, row) {
        decorate_later(shared, row);
    }
    let interfaces = shared.interfaces.borrow();
    Some(v8::Local::new(
        scope,
        &interfaces.made[row].as_ref()?.instance,
    ))
}

/// Adds the members of interfaces that wrappers were made for. Called with
/// nothing borrowed, before script gets to see the wrappers.
#[inline(always)]
pub(crate) fn complete(scope: &mut v8::PinScope) {
    if ffi::shared(scope).undecorated.get() {
        complete_now(scope);
    }
}

#[cold]
#[inline(never)]
fn complete_now(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    shared.undecorated.set(false);
    let rows = std::mem::take(&mut shared.interfaces.borrow_mut().pending);
    let undressed = std::mem::take(&mut shared.interfaces.borrow_mut().undressed);
    v8::scope!(let scope, scope);
    for (object, cdata) in undressed {
        v8::tc_scope!(let tc, scope);
        let name = if cdata {
            "CDATASection"
        } else {
            "ProcessingInstruction"
        };
        if dress(tc, &object, name).is_none() && tc.is_execution_terminating() {
            shared.interfaces.borrow_mut().undressed.push((object, cdata));
            shared.undecorated.set(true);
            shared.heap.unfinished.set(true);
        }
    }
    let decorate = decorate_hook(scope);
    for row in rows {
        v8::tc_scope!(let tc, scope);
        // Fails only if the page broke the built-ins it relies on.
        constructor(tc, row, decorate);
    }
}

/// Notes a wrapper of a node that only XML has: its prototype takes script to
/// make.
pub(crate) fn dress_later(scope: &v8::PinScope, object: v8::Local<v8::Object>, cdata: bool) {
    let shared = ffi::shared(scope);
    let object = v8::Global::new(scope, object);
    shared.interfaces.borrow_mut().undressed.push((object, cdata));
    shared.undecorated.set(true);
}

/// Gives an object the prototype of an interface of the prelude. Fails only if
/// the page broke the built-ins it relies on.
fn dress(scope: &mut v8::PinScope, object: &v8::Global<v8::Object>, name: &str) -> Option<bool> {
    let provide = {
        let state = ffi::shared(scope).state.borrow();
        let hook = state.hooks.provide.as_ref()?;
        v8::Local::new(scope, hook)
    };
    let this = v8::undefined(scope).into();
    let name = js_name(scope, name).into();
    let class = provide.call(scope, this, &[name])?.to_object(scope)?;
    let key = js_name(scope, "prototype").into();
    let prototype = class.get(scope, key)?;
    v8::Local::new(scope, object).set_prototype(scope, prototype)
}

fn decorate_hook<'s>(scope: &v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::Function>> {
    let state = ffi::shared(scope).state.borrow();
    state
        .hooks
        .decorate
        .as_ref()
        .map(|f| v8::Local::new(scope, f))
}

/// Notes the callbacks that [`install`] hands to V8, for snapshots.
pub(crate) fn record_references() {
    crate::snapshot::record_lazy(lazy_interface);
    crate::snapshot::record_lazy(provided);
    crate::snapshot::record_function(crate::frames::window_of);
}

/// Defines the interfaces on `window` as properties that resolve on first use.
pub(crate) fn install(scope: &mut v8::PinScope, window: v8::Local<v8::Object>) -> Option<()> {
    for i in 0..ROWS {
        let name = js_name(scope, name_of(i)).into();
        let row = v8::Integer::new(scope, i as i32).into();
        window.set_lazy_data_property_with_data(
            scope,
            name,
            lazy_interface,
            row,
            v8::PropertyAttribute::DONT_ENUM,
            v8::SideEffectType::HasNoSideEffect,
            v8::SideEffectType::HasSideEffect,
        )?;
    }
    Some(())
}

fn lazy_interface(
    scope: &mut v8::PinScope,
    _name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let Some(row) = args.data().uint32_value(scope) else {
        return;
    };
    // V8 stays in the context of the script that reads the property.
    crate::frames::at_home_of(scope, args.holder(), |scope| {
        let decorate = decorate_hook(scope);
        if let Some(function) = constructor(scope, row as usize, decorate) {
            rv.set(function.into());
        }
    });
}

/// `(name, visible)`: defines a global whose value the prelude makes when a
/// page first reads it. Without a function per name, as an accessor would need.
pub(crate) fn provide(scope: Scope, args: Args, _rv: Ret) {
    let Ok(name) = v8::Local::<v8::Name>::try_from(args.get(0)) else {
        return;
    };
    let visible = args.get(1).is_true();
    let window = scope.get_current_context().global(scope);
    // Fails only for a page that has closed its global object.
    let _ = window.set_lazy_data_property_with_data(
        scope,
        name,
        provided,
        v8::undefined(scope).into(),
        match visible {
            true => v8::PropertyAttribute::NONE,
            false => v8::PropertyAttribute::DONT_ENUM,
        },
        v8::SideEffectType::HasNoSideEffect,
        v8::SideEffectType::HasSideEffect,
    );
}

fn provided(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    crate::frames::at_home_of(scope, args.holder(), |scope| {
        let provide = {
            let state = ffi::shared(scope).state.borrow();
            let hook = state.hooks.provide.as_ref();
            hook.map(|f| v8::Local::new(scope, f))
        };
        let this = v8::undefined(scope).into();
        if let Some(value) = provide.and_then(|f| f.call(scope, this, &[name.into()])) {
            rv.set(value);
        }
    });
}
