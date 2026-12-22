//! HTML parsing: feeds decoded text to `html5ever` and builds a [`Document`].

use std::borrow::Cow;
use std::cell::RefCell;

use encoding_rs::CoderResult;
use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode as ParserQuirks, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tokenizer::TokenizerOpts;
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{Attribute, ExpandedName, LocalName, ParseOpts, QualName};

use crate::document::{Doctype, Document, Namespace, NodeId, NodeKind, QuirksMode, DEFAULT_MAX_DEPTH};
use crate::encoding;

/// Bytes of decoded text handed to the parser at a time.
const CHUNK: usize = 32 * 1024;

/// Options for [`parse_html_with`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ParseOptions<'a> {
    /// Encoding label from outside the document, such as the `charset` of the
    /// `Content-Type` header. Unknown labels are ignored.
    pub encoding_hint: Option<&'a str>,
    /// With scripting on, `<noscript>` contents are kept as one text node;
    /// with it off (the default) they are parsed as markup.
    pub scripting: bool,
}

/// Limits that protect later stages from hostile input.
#[derive(Clone, Copy, Debug)]
pub struct ParseLimits {
    /// Elements nested deeper than this are re-parented to the ancestor at
    /// this depth (see [`Document::limit_depth`]); 0 means no limit. The
    /// default is [`DEFAULT_MAX_DEPTH`] (512), which [`parse_html`] and
    /// [`parse_html_with`] use.
    pub max_depth: usize,
}

impl Default for ParseLimits {
    fn default() -> Self {
        ParseLimits {
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

/// Parses an HTML document with scripting disabled. Never fails: any input
/// yields a document, as the HTML specification requires.
///
/// The encoding comes from a byte order mark, else `encoding_hint`, else a
/// `<meta charset>` in the first 1024 bytes, else UTF-8.
pub fn parse_html(bytes: &[u8], encoding_hint: Option<&str>) -> Document {
    parse_html_with(
        bytes,
        &ParseOptions {
            encoding_hint,
            scripting: false,
        },
    )
}

/// Parses an HTML document with explicit options.
pub fn parse_html_with(bytes: &[u8], options: &ParseOptions<'_>) -> Document {
    parse_html_limited(bytes, options, &ParseLimits::default())
}

/// Parses an HTML document with explicit options and limits. Nodes below the
/// depth limit are moved, not dropped, so the node count is unchanged.
pub fn parse_html_limited(
    bytes: &[u8],
    options: &ParseOptions<'_>,
    limits: &ParseLimits,
) -> Document {
    let mut doc = Document::new();
    doc.set_max_depth(limits.max_depth);
    doc.set_scripting_enabled(options.scripting);
    let opts = ParseOpts {
        // The byte order mark is skipped here, before decoding.
        tokenizer: TokenizerOpts {
            discard_bom: false,
            ..Default::default()
        },
        tree_builder: TreeBuilderOpts {
            scripting_enabled: options.scripting,
            ..Default::default()
        },
    };
    let mut parser = html5ever::parse_document(
        Sink {
            doc: RefCell::new(doc),
            root: NodeId::DOCUMENT,
        },
        opts,
    );

    let (encoding, bom) = encoding::detect(bytes, options.encoding_hint);
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut input = &bytes[bom..];
    let mut chunk = String::with_capacity(CHUNK);
    loop {
        let (result, read, _) = decoder.decode_to_string(input, &mut chunk, true);
        input = &input[read..];
        if !chunk.is_empty() {
            parser.process(StrTendril::from_slice(&chunk));
            chunk.clear();
        }
        if result == CoderResult::InputEmpty {
            break;
        }
    }
    let mut doc = parser.finish();
    doc.limit_depth(NodeId::DOCUMENT, limits.max_depth);
    doc.shrink_to_fit();
    doc
}

impl Document {
    /// Parses `html` with the HTML fragment parsing algorithm, as the
    /// `innerHTML` setter does, in the context of the element `context`.
    /// Returns the new nodes, detached and in order; insert them with
    /// [`Document::append_child`] or [`Document::insert_before`]. The nodes
    /// are created in this document, so its atoms are shared. A `context` that
    /// is not a live element yields an empty list. Nesting is capped at
    /// [`Document::max_depth`]. The mutation log is not written during the
    /// parse.
    pub fn parse_fragment(&mut self, context: NodeId, html: &str) -> Vec<NodeId> {
        if self.kind(context) != Some(NodeKind::Element) {
            return Vec::new();
        }
        let (Some(tag), Some(ns)) = (self.tag(context), self.namespace(context)) else {
            return Vec::new();
        };
        let handle = Handle {
            id: context,
            ns: html5ever::Namespace::from(ns.url()),
            local: LocalName::from(self.atom_str(tag)),
        };
        let tracking = self.mutation_tracking();
        let scripting = self.scripting_enabled();
        let max_depth = self.max_depth();
        let quirks = match self.quirks_mode() {
            QuirksMode::Quirks => ParserQuirks::Quirks,
            QuirksMode::LimitedQuirks => ParserQuirks::LimitedQuirks,
            QuirksMode::NoQuirks => ParserQuirks::NoQuirks,
        };
        // The tree builder appends its root `<html>` to the "document"; a
        // scratch fragment takes that role so the real tree is untouched.
        let scratch = self.create_fragment();
        let mut doc = std::mem::take(self);
        doc.suspend_tracking();
        let opts = ParseOpts {
            tokenizer: TokenizerOpts::default(),
            tree_builder: TreeBuilderOpts {
                scripting_enabled: scripting,
                quirks_mode: quirks,
                ..Default::default()
            },
        };
        let sink = Sink {
            doc: RefCell::new(doc),
            root: scratch,
        };
        let mut parser = html5ever::driver::parse_fragment_for_element(
            sink, opts, handle, scripting, None,
        );
        parser.process(StrTendril::from_slice(html));
        let mut doc = parser.finish();
        let root = doc.first_child(scratch);
        let mut out: Vec<NodeId> = root.map(|r| doc.children(r).collect()).unwrap_or_default();
        for &n in &out {
            doc.unlink(n);
        }
        // Frees the scratch fragment and the empty root element.
        let _ = doc.remove(scratch);
        if max_depth != 0 {
            // Counted from the fragment: the results are level 1.
            let holder = doc.create_fragment();
            for &n in &out {
                doc.link(holder, n, None);
            }
            doc.limit_depth(holder, max_depth);
            out = doc.children(holder).collect();
            for &n in &out {
                doc.unlink(n);
            }
            let _ = doc.remove(holder);
        }
        doc.resume_tracking(tracking);
        *self = doc;
        out
    }
}

/// What the parser holds for each node it still refers to: the id, plus the
/// element name in the parser's own types so that `elem_name` is free.
#[derive(Clone)]
struct Handle {
    id: NodeId,
    ns: html5ever::Namespace,
    local: LocalName,
}

impl Handle {
    fn unnamed(id: NodeId) -> Handle {
        Handle {
            id,
            ns: html5ever::Namespace::default(),
            local: LocalName::default(),
        }
    }
}

struct Sink {
    doc: RefCell<Document>,
    /// The node the parser treats as the document: the document node, or a
    /// scratch fragment when parsing a fragment.
    root: NodeId,
}

fn namespace(ns: &html5ever::Namespace) -> Namespace {
    if *ns == html5ever::ns!(html) {
        Namespace::Html
    } else {
        Namespace::from_url(ns).unwrap_or_default()
    }
}

impl Sink {
    /// Inserts before `reference`, or at the end, merging adjacent text.
    fn insert(&self, parent: NodeId, child: NodeOrText<Handle>, reference: Option<NodeId>) {
        let doc = &mut *self.doc.borrow_mut();
        let child = match child {
            NodeOrText::AppendNode(h) => {
                // The parser may move nodes that already have a parent.
                doc.unlink(h.id);
                h.id
            }
            NodeOrText::AppendText(text) => {
                let before = match reference {
                    Some(r) => doc.prev_sibling(r),
                    None => doc.last_child(parent),
                };
                if let Some(t) = before.filter(|&n| doc.is_text(n)) {
                    // Cannot fail: `t` is a live text node.
                    let _ = doc.append_text(t, &text);
                    return;
                }
                doc.create_text(&text)
            }
        };
        doc.link(parent, child, reference);
    }
}

impl TreeSink for Sink {
    type Handle = Handle;
    type Output = Document;
    type ElemName<'a> = ExpandedName<'a>;

    fn finish(self) -> Document {
        self.doc.into_inner()
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        Handle::unnamed(self.root)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> ExpandedName<'a> {
        ExpandedName {
            ns: &target.ns,
            local: &target.local,
        }
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        let doc = &mut *self.doc.borrow_mut();
        let tag = doc.intern(&name.local);
        let id = doc.create_element_ns(namespace(&name.ns), tag);
        doc.init_attrs(
            id,
            attrs
                .iter()
                .map(|a| (namespace(&a.name.ns), &*a.name.local, &*a.value)),
        );
        if flags.mathml_annotation_xml_integration_point {
            doc.mark_integration_point(id);
        }
        Handle {
            id,
            ns: name.ns,
            local: name.local,
        }
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        Handle::unnamed(self.doc.borrow_mut().create_comment(&text))
    }

    /// The HTML parser never produces processing instructions; keep the data
    /// as a comment, as HTML does for `<?...>`.
    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Handle {
        Handle::unnamed(
            self.doc
                .borrow_mut()
                .create_comment(&format!("?{target} {data}")),
        )
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.insert(parent.id, child, None);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        prev_element: &Handle,
        child: NodeOrText<Handle>,
    ) {
        let parent = self.doc.borrow().parent(element.id);
        match parent {
            Some(p) => self.insert(p, child, Some(element.id)),
            None => self.insert(prev_element.id, child, None),
        }
    }

    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        let parent = self.doc.borrow().parent(sibling.id);
        if let Some(p) = parent {
            self.insert(p, child, Some(sibling.id));
        }
    }

    fn append_doctype_to_document(&self, name: StrTendril, public: StrTendril, system: StrTendril) {
        if self.root != NodeId::DOCUMENT {
            return;
        }
        let doc = &mut *self.doc.borrow_mut();
        let id = doc.create_doctype(Doctype {
            name: name.into(),
            public_id: public.into(),
            system_id: system.into(),
        });
        doc.link(NodeId::DOCUMENT, id, None);
    }

    fn get_template_contents(&self, target: &Handle) -> Handle {
        Handle::unnamed(
            self.doc
                .borrow()
                .template_contents(target.id)
                .unwrap_or(target.id),
        )
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        x.id == y.id
    }

    fn set_quirks_mode(&self, mode: ParserQuirks) {
        if self.root != NodeId::DOCUMENT {
            return;
        }
        self.doc.borrow_mut().set_quirks_mode(match mode {
            ParserQuirks::Quirks => QuirksMode::Quirks,
            ParserQuirks::LimitedQuirks => QuirksMode::LimitedQuirks,
            ParserQuirks::NoQuirks => QuirksMode::NoQuirks,
        });
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        let doc = &mut *self.doc.borrow_mut();
        for a in attrs {
            let (ns, name) = (namespace(&a.name.ns), doc.intern(&a.name.local));
            if doc.attr_ns(target.id, ns, name).is_none() {
                // Cannot fail: the parser only passes live elements.
                let _ = doc.set_attr_ns(target.id, ns, name, &a.value);
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        self.doc.borrow_mut().unlink(target.id);
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        self.doc
            .borrow_mut()
            .reparent_children(node.id, new_parent.id);
    }

    fn is_mathml_annotation_xml_integration_point(&self, target: &Handle) -> bool {
        self.doc.borrow().is_integration_point(target.id)
    }

    /// Shadow roots are not supported yet; such templates stay templates.
    fn allow_declarative_shadow_roots(&self, _intended_parent: &Handle) -> bool {
        false
    }
}
