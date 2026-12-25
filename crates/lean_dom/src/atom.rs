//! Interned names.

use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use lean_sys::{PageString, PageVec};

use crate::steps;

/// An interned string: a tag name, attribute name, id or class.
///
/// Two atoms of the same [`Document`](crate::Document) are equal exactly when
/// their strings are equal (case-sensitively). The names in [`atoms`] have the
/// same value in every document; all other atoms are only meaningful in the
/// document that made them.
///
/// An atom never comes to stand for another string. One that
/// [`Document::intern`](crate::Document::intern) or
/// [`Document::atom`](crate::Document::atom) returned is good for the life of the
/// document. One that was only read from an element, as an id or a class, may
/// be forgotten some time after no element has it: then it is the empty string
/// and equal to no other atom, also if the same string comes back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Atom(pub(crate) u32);

impl Atom {
    /// The empty string.
    pub const EMPTY: Atom = Atom(0);

    /// The raw index, stable for the life of the document. Useful for hashing
    /// and bloom filters.
    pub fn index(self) -> u32 {
        self.0
    }

    /// The atom for a raw index, if it names one of the pre-interned [`atoms`]
    /// (valid in every document). Indices of document-specific atoms cannot be
    /// checked without the document: use
    /// [`Document::atom_from_index`](crate::Document::atom_from_index).
    pub fn from_index(index: u32) -> Option<Atom> {
        ((index as usize) < STATIC.len()).then_some(Atom(index))
    }
}

macro_rules! static_atoms {
    ($($id:ident = $s:literal,)*) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[repr(u32)]
        enum Index { EMPTY_, $($id,)* }

        /// Common HTML and SVG names, pre-interned with constant values.
        #[allow(missing_docs)]
        pub mod atoms {
            use super::{Atom, Index};
            $(pub const $id: Atom = Atom(Index::$id as u32);)*
        }

        const STATIC: &[&str] = {
            let _ = Index::EMPTY_;
            &["", $($s,)*]
        };
    };
}

static_atoms! {
    HTML = "html",
    HEAD = "head",
    BODY = "body",
    TITLE = "title",
    BASE = "base",
    LINK = "link",
    META = "meta",
    STYLE = "style",
    SCRIPT = "script",
    NOSCRIPT = "noscript",
    TEMPLATE = "template",
    SLOT = "slot",
    DIV = "div",
    SPAN = "span",
    P = "p",
    A = "a",
    H1 = "h1",
    H2 = "h2",
    H3 = "h3",
    H4 = "h4",
    H5 = "h5",
    H6 = "h6",
    HGROUP = "hgroup",
    HEADER = "header",
    FOOTER = "footer",
    MAIN = "main",
    NAV = "nav",
    SECTION = "section",
    ARTICLE = "article",
    ASIDE = "aside",
    ADDRESS = "address",
    SEARCH = "search",
    HR = "hr",
    PRE = "pre",
    BLOCKQUOTE = "blockquote",
    OL = "ol",
    UL = "ul",
    LI = "li",
    DL = "dl",
    DT = "dt",
    DD = "dd",
    FIGURE = "figure",
    FIGCAPTION = "figcaption",
    MENU = "menu",
    EM = "em",
    STRONG = "strong",
    SMALL = "small",
    S = "s",
    CITE = "cite",
    Q = "q",
    DFN = "dfn",
    ABBR = "abbr",
    RUBY = "ruby",
    RT = "rt",
    RP = "rp",
    RB = "rb",
    RTC = "rtc",
    DATA = "data",
    TIME = "time",
    CODE = "code",
    VAR = "var",
    SAMP = "samp",
    KBD = "kbd",
    SUB = "sub",
    SUP = "sup",
    I = "i",
    B = "b",
    U = "u",
    MARK = "mark",
    BDI = "bdi",
    BDO = "bdo",
    BR = "br",
    WBR = "wbr",
    INS = "ins",
    DEL = "del",
    PICTURE = "picture",
    SOURCE = "source",
    IMG = "img",
    IFRAME = "iframe",
    EMBED = "embed",
    OBJECT = "object",
    PARAM = "param",
    VIDEO = "video",
    AUDIO = "audio",
    TRACK = "track",
    MAP = "map",
    AREA = "area",
    TABLE = "table",
    CAPTION = "caption",
    COLGROUP = "colgroup",
    COL = "col",
    TBODY = "tbody",
    THEAD = "thead",
    TFOOT = "tfoot",
    TR = "tr",
    TD = "td",
    TH = "th",
    FORM = "form",
    LABEL = "label",
    INPUT = "input",
    BUTTON = "button",
    SELECT = "select",
    DATALIST = "datalist",
    OPTGROUP = "optgroup",
    OPTION = "option",
    SELECTEDCONTENT = "selectedcontent",
    TEXTAREA = "textarea",
    OUTPUT = "output",
    PROGRESS = "progress",
    METER = "meter",
    FIELDSET = "fieldset",
    LEGEND = "legend",
    DETAILS = "details",
    SUMMARY = "summary",
    DIALOG = "dialog",
    CANVAS = "canvas",
    CENTER = "center",
    FONT = "font",
    BIG = "big",
    TT = "tt",
    STRIKE = "strike",
    NOBR = "nobr",
    MARQUEE = "marquee",
    FRAME = "frame",
    FRAMESET = "frameset",
    NOFRAMES = "noframes",
    NOEMBED = "noembed",
    XMP = "xmp",
    PLAINTEXT = "plaintext",
    LISTING = "listing",
    APPLET = "applet",
    BASEFONT = "basefont",
    BGSOUND = "bgsound",
    DIR = "dir",
    IMAGE = "image",
    KEYGEN = "keygen",
    ACRONYM = "acronym",
    SVG = "svg",
    G = "g",
    PATH = "path",
    RECT = "rect",
    CIRCLE = "circle",
    ELLIPSE = "ellipse",
    LINE = "line",
    POLYLINE = "polyline",
    POLYGON = "polygon",
    TEXT = "text",
    TSPAN = "tspan",
    DEFS = "defs",
    USE = "use",
    SYMBOL = "symbol",
    CLIP_PATH = "clipPath",
    MASK = "mask",
    PATTERN = "pattern",
    LINEAR_GRADIENT = "linearGradient",
    RADIAL_GRADIENT = "radialGradient",
    STOP = "stop",
    FILTER = "filter",
    FOREIGN_OBJECT = "foreignObject",
    DESC = "desc",
    MATH = "math",
    MI = "mi",
    MO = "mo",
    MN = "mn",
    MS = "ms",
    MTEXT = "mtext",
    MROW = "mrow",
    MFRAC = "mfrac",
    MSUP = "msup",
    MSUB = "msub",
    MSUBSUP = "msubsup",
    MSQRT = "msqrt",
    MROOT = "mroot",
    MOVER = "mover",
    MUNDER = "munder",
    MUNDEROVER = "munderover",
    MTABLE = "mtable",
    MTR = "mtr",
    MTD = "mtd",
    MSTYLE = "mstyle",
    SEMANTICS = "semantics",
    ANNOTATION = "annotation",
    ANNOTATION_XML = "annotation-xml",
    ID = "id",
    CLASS = "class",
    NAME = "name",
    VALUE = "value",
    TYPE = "type",
    HREF = "href",
    SRC = "src",
    ALT = "alt",
    LANG = "lang",
    REL = "rel",
    TARGET = "target",
    WIDTH = "width",
    HEIGHT = "height",
    CONTENT = "content",
    CHARSET = "charset",
    MEDIA = "media",
    ROLE = "role",
    TABINDEX = "tabindex",
    HIDDEN = "hidden",
    ACTION = "action",
    METHOD = "method",
    ENCTYPE = "enctype",
    ACCEPT = "accept",
    ACCEPT_CHARSET = "accept-charset",
    AUTOCOMPLETE = "autocomplete",
    AUTOFOCUS = "autofocus",
    CHECKED = "checked",
    DISABLED = "disabled",
    READONLY = "readonly",
    REQUIRED = "required",
    MULTIPLE = "multiple",
    SELECTED = "selected",
    PLACEHOLDER = "placeholder",
    MAXLENGTH = "maxlength",
    MINLENGTH = "minlength",
    MIN = "min",
    MAX = "max",
    STEP = "step",
    SIZE = "size",
    FOR = "for",
    FORMACTION = "formaction",
    FORMMETHOD = "formmethod",
    FORMTARGET = "formtarget",
    FORMNOVALIDATE = "formnovalidate",
    NOVALIDATE = "novalidate",
    LIST = "list",
    OPEN = "open",
    COLS = "cols",
    ROWS = "rows",
    WRAP = "wrap",
    COLSPAN = "colspan",
    ROWSPAN = "rowspan",
    HEADERS = "headers",
    SCOPE = "scope",
    START = "start",
    REVERSED = "reversed",
    ALIGN = "align",
    VALIGN = "valign",
    BGCOLOR = "bgcolor",
    BACKGROUND = "background",
    BORDER = "border",
    BORDERCOLOR = "bordercolor",
    CELLPADDING = "cellpadding",
    CELLSPACING = "cellspacing",
    NOWRAP = "nowrap",
    COLOR = "color",
    FACE = "face",
    VLINK = "vlink",
    ALINK = "alink",
    CLEAR = "clear",
    COMPACT = "compact",
    NOSHADE = "noshade",
    HSPACE = "hspace",
    VSPACE = "vspace",
    FRAMEBORDER = "frameborder",
    SCROLLING = "scrolling",
    MARGINWIDTH = "marginwidth",
    MARGINHEIGHT = "marginheight",
    TOPMARGIN = "topmargin",
    BOTTOMMARGIN = "bottommargin",
    LEFTMARGIN = "leftmargin",
    RIGHTMARGIN = "rightmargin",
    RULES = "rules",
    SRCSET = "srcset",
    SIZES = "sizes",
    LOADING = "loading",
    DECODING = "decoding",
    FETCHPRIORITY = "fetchpriority",
    CROSSORIGIN = "crossorigin",
    INTEGRITY = "integrity",
    REFERRERPOLICY = "referrerpolicy",
    ASYNC = "async",
    DEFER = "defer",
    NOMODULE = "nomodule",
    NONCE = "nonce",
    AS = "as",
    BLOCKING = "blocking",
    SANDBOX = "sandbox",
    ALLOW = "allow",
    ALLOWFULLSCREEN = "allowfullscreen",
    SRCDOC = "srcdoc",
    HTTP_EQUIV = "http-equiv",
    PROPERTY = "property",
    ITEMPROP = "itemprop",
    ITEMSCOPE = "itemscope",
    ITEMTYPE = "itemtype",
    ITEMID = "itemid",
    ITEMREF = "itemref",
    DATETIME = "datetime",
    DOWNLOAD = "download",
    PING = "ping",
    HREFLANG = "hreflang",
    USEMAP = "usemap",
    ISMAP = "ismap",
    SHAPE = "shape",
    COORDS = "coords",
    CONTROLS = "controls",
    AUTOPLAY = "autoplay",
    LOOP = "loop",
    MUTED = "muted",
    POSTER = "poster",
    PRELOAD = "preload",
    PLAYSINLINE = "playsinline",
    KIND = "kind",
    SRCLANG = "srclang",
    DEFAULT = "default",
    CONTENTEDITABLE = "contenteditable",
    DRAGGABLE = "draggable",
    SPELLCHECK = "spellcheck",
    TRANSLATE = "translate",
    ACCESSKEY = "accesskey",
    INPUTMODE = "inputmode",
    ENTERKEYHINT = "enterkeyhint",
    INERT = "inert",
    POPOVER = "popover",
    POPOVERTARGET = "popovertarget",
    IS = "is",
    PART = "part",
    EXPORTPARTS = "exportparts",
    SHADOWROOTMODE = "shadowrootmode",
    ONCLICK = "onclick",
    ONLOAD = "onload",
    ONERROR = "onerror",
    ONCHANGE = "onchange",
    ONSUBMIT = "onsubmit",
    ONINPUT = "oninput",
    ARIA_LABEL = "aria-label",
    ARIA_HIDDEN = "aria-hidden",
    ARIA_LABELLEDBY = "aria-labelledby",
    ARIA_DESCRIBEDBY = "aria-describedby",
    ARIA_EXPANDED = "aria-expanded",
    ARIA_CONTROLS = "aria-controls",
    ARIA_HASPOPUP = "aria-haspopup",
    ARIA_CURRENT = "aria-current",
    ARIA_LIVE = "aria-live",
    ARIA_LEVEL = "aria-level",
    ARIA_SELECTED = "aria-selected",
    ARIA_CHECKED = "aria-checked",
    ARIA_DISABLED = "aria-disabled",
    ARIA_MODAL = "aria-modal",
    DATA_ID = "data-id",
    DATA_SRC = "data-src",
    DATA_TYPE = "data-type",
    DATA_NAME = "data-name",
    DATA_VALUE = "data-value",
    DATA_URL = "data-url",
    DATA_TARGET = "data-target",
    DATA_TOGGLE = "data-toggle",
    DATA_TESTID = "data-testid",
    XMLNS = "xmlns",
    XLINK = "xlink",
    VERSION = "version",
    VIEW_BOX = "viewBox",
    PRESERVE_ASPECT_RATIO = "preserveAspectRatio",
    FILL = "fill",
    STROKE = "stroke",
    STROKE_WIDTH = "stroke-width",
    STROKE_LINECAP = "stroke-linecap",
    STROKE_LINEJOIN = "stroke-linejoin",
    FILL_RULE = "fill-rule",
    CLIP_RULE = "clip-rule",
    FILL_OPACITY = "fill-opacity",
    STROKE_OPACITY = "stroke-opacity",
    OPACITY = "opacity",
    TRANSFORM = "transform",
    D = "d",
    X = "x",
    Y = "y",
    X1 = "x1",
    X2 = "x2",
    Y1 = "y1",
    Y2 = "y2",
    CX = "cx",
    CY = "cy",
    R = "r",
    RX = "rx",
    RY = "ry",
    POINTS = "points",
    OFFSET = "offset",
    STOP_COLOR = "stop-color",
    STOP_OPACITY = "stop-opacity",
    GRADIENT_UNITS = "gradientUnits",
    GRADIENT_TRANSFORM = "gradientTransform",
    FOCUSABLE = "focusable",
    ENCODING = "encoding",
}

/// Atoms are limited to 29 bits so attribute slots can pack a namespace.
pub(crate) const MAX_ATOMS: u32 = 1 << 29;

/// Open-addressing hash table of atom indices; 0 marks an empty slot.
#[derive(Debug, Default)]
struct Table {
    slots: PageVec<u32>,
    used: usize,
}

impl Table {
    /// Finds the atom for which `eq` holds, or the slot to insert it into.
    fn find(&self, hash: u64, eq: impl Fn(u32) -> bool) -> Result<u32, usize> {
        if self.slots.is_empty() {
            return Err(0);
        }
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            match self.slots[i] {
                0 => return Err(i),
                a if eq(a) => return Ok(a),
                _ => i = (i + 1) & mask,
            }
        }
    }

    fn needs_growth(&self) -> bool {
        (self.used + 1) * 4 > self.slots.len() * 3
    }

    fn grow(&mut self, hash_of: impl Fn(u32) -> u64) {
        let size = (self.slots.len() * 2).max(32);
        let old = std::mem::take(&mut self.slots);
        self.slots.resize(size, 0);
        for a in old.iter().copied().filter(|&a| a != 0) {
            if let Err(i) = self.find(hash_of(a), |_| false) {
                self.slots[i] = a;
            }
        }
    }
}

/// The process-wide table of static names, with the (randomly keyed) hasher
/// that every interner uses so one hash serves both lookups.
struct Shared {
    hasher: NameHasher,
    table: Table,
}

/// A fast string hash with a per-process random seed: eight bytes per
/// multiply instead of SipHash's rounds. Names are short and looked up on
/// every attribute access, so this matters; the seed keeps hash flooding by
/// page authors impractical.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NameHasher {
    seed: u64,
}

impl NameHasher {
    fn new() -> Self {
        NameHasher {
            seed: RandomState::new().hash_one(0x6c65_616e_u32),
        }
    }

    #[inline]
    pub fn hash_one(&self, s: &str) -> u64 {
        const K: u64 = 0x9E37_79B9_7F4A_7C15;
        let bytes = s.as_bytes();
        let mut h = self.seed ^ (bytes.len() as u64).wrapping_mul(K);
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
            h = (h ^ word).wrapping_mul(K).rotate_left(29);
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            h = (h ^ u64::from_le_bytes(word)).wrapping_mul(K).rotate_left(29);
        }
        // Fold the high bits down: tables index by the low ones.
        h ^= h >> 32;
        h.wrapping_mul(K) ^ (h >> 29)
    }
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let hasher = NameHasher::new();
        let mut table = Table::default();
        for (i, s) in STATIC.iter().enumerate().skip(1) {
            if table.needs_growth() {
                table.grow(|a| hasher.hash_one(STATIC[a as usize]));
            }
            if let Err(slot) = table.find(hasher.hash_one(*s), |a| STATIC[a as usize] == *s) {
                table.slots[slot] = i as u32;
                table.used += 1;
            }
        }
        Shared { hasher, table }
    })
}

/// Default for [`Interner::max_bytes`]: 1.2 million ids of the length of a UUID.
/// Hardly any page gets there; one that makes new ids all day does every few
/// hours, and then pays for one walk over all elements.
const MAX_BYTES: usize = 64 << 20;
/// What the place of an atom takes, which is never used again.
const PLACE_BYTES: usize = 4;
/// What an atom takes on average in the table.
const SLOT_BYTES: usize = 12;

/// Per-document interner. Static names cost it nothing; dynamic names are
/// stored back to back in one string.
#[derive(Debug)]
pub(crate) struct Interner {
    text: PageString,
    /// End offset in `text` of each dynamic atom.
    ends: PageVec<u32>,
    table: Table,
    /// One bit for each dynamic atom that somebody outside of the elements may
    /// know, so that it has to stay.
    pinned: Vec<AtomicU64>,
    /// The least size at which it is worthwhile to forget atoms.
    max_bytes: usize,
    /// The size at which to do that next.
    sweep_at: usize,
    pub sweeps: u32,
}

/// The atoms that are in use, for [`Interner::sweep`].
pub(crate) struct Used(Vec<u64>);

impl Used {
    #[inline]
    pub fn add(&mut self, a: Atom) {
        if let Some(i) = (a.0 as usize).checked_sub(STATIC.len()) {
            if let Some(word) = self.0.get_mut(i / 64) {
                *word |= 1 << (i % 64);
            }
        }
    }
}

impl Default for Interner {
    fn default() -> Self {
        Interner {
            text: PageString::default(),
            ends: PageVec::default(),
            table: Table::default(),
            pinned: Vec::new(),
            max_bytes: MAX_BYTES,
            sweep_at: MAX_BYTES,
            sweeps: 0,
        }
    }
}

impl Interner {
    /// Visits its arrays, for [`lean_sys::Freeze`].
    pub fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn lean_sys::Arena)) {
        visit(&mut self.text);
        visit(&mut self.ends);
        visit(&mut self.table.slots);
    }

    fn dynamic<'a>(text: &'a str, ends: &[u32], index: usize) -> Option<&'a str> {
        let end = *ends.get(index)? as usize;
        let start = if index == 0 {
            0
        } else {
            ends[index - 1] as usize
        };
        text.get(start..end)
    }

    /// The string of `atom`; empty for an atom of another document.
    pub fn resolve(&self, atom: Atom) -> &str {
        let i = atom.0 as usize;
        match STATIC.get(i) {
            Some(s) => s,
            None => Self::dynamic(&self.text, &self.ends, i - STATIC.len()).unwrap_or(""),
        }
    }

    fn find(&self, s: &str, hash: u64) -> Result<Atom, usize> {
        if let Ok(a) = shared().table.find(hash, |a| STATIC[a as usize] == s) {
            return Ok(Atom(a));
        }
        self.table
            .find(hash, |a| self.resolve(Atom(a)) == s)
            .map(Atom)
    }

    pub fn lookup(&self, s: &str) -> Option<Atom> {
        if s.is_empty() {
            return Some(Atom::EMPTY);
        }
        self.find(s, Self::hash(s)).ok()
    }

    /// The hash of a string, for [`Interner::lookup_hashed`].
    pub fn hash(s: &str) -> u64 {
        shared().hasher.hash_one(s)
    }

    /// [`Interner::lookup`] for a string that is not empty.
    pub fn lookup_hashed(&self, s: &str, hash: u64) -> Option<Atom> {
        self.find(s, hash).ok()
    }

    /// The size of all atoms, without what is allocated ahead.
    #[inline]
    pub fn size(&self) -> usize {
        self.text.len() + self.ends.len() * PLACE_BYTES + self.table.used * SLOT_BYTES
    }

    pub fn set_max_bytes(&mut self, bytes: usize) {
        (self.max_bytes, self.sweep_at) = (bytes, bytes);
    }

    #[inline]
    pub fn wants_sweep(&self) -> bool {
        self.size() > self.sweep_at
    }

    /// Those that are pinned; the others in use are to be added.
    pub fn used(&self) -> Used {
        Used(self.pinned.iter().map(|w| w.load(Ordering::Relaxed)).collect())
    }

    /// Forgets the text of all atoms that are not in use. Their places are not
    /// given to others, because there may be tables by place.
    #[cold]
    pub fn sweep(&mut self, used: &Used) {
        let is_used = |i: usize| used.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0);
        let mut text = PageString::default();
        let (mut start, mut kept) = (0, 0usize);
        for i in 0..self.ends.len() {
            let end = self.ends[i] as usize;
            // The text of one that was forgotten before is empty.
            if end > start && is_used(i) {
                text.push_str(self.text.get(start..end).unwrap_or(""));
                kept += 1;
            }
            self.ends[i] = text.len() as u32;
            start = end;
        }
        self.text = text;
        self.table = Table::default();
        self.table.slots.resize(((kept + 1) * 2).next_power_of_two().max(32), 0);
        let mut start = 0;
        for (i, &end) in self.ends.iter().enumerate() {
            let end = end as usize;
            if end > start {
                let s = self.text.get(start..end).unwrap_or("");
                if let Err(slot) = self.table.find(Self::hash(s), |_| false) {
                    self.table.slots[slot] = (STATIC.len() + i) as u32;
                    self.table.used += 1;
                }
            }
            start = end;
        }
        // If nearly all are in use, the next walk is after as many again.
        self.sweep_at = self.max_bytes.max(2 * self.size());
        self.sweeps = self.sweeps.wrapping_add(1);
    }

    /// Makes the atom stay for good.
    #[inline]
    fn pin(&self, a: Atom) {
        let Some(i) = (a.0 as usize).checked_sub(STATIC.len()) else { return };
        if let Some(word) = self.pinned.get(i / 64) {
            let bit = 1 << (i % 64);
            // Threads that style elements look names up as well.
            if word.load(Ordering::Relaxed) & bit == 0 {
                word.fetch_or(bit, Ordering::Relaxed);
            }
        }
    }

    /// [`Interner::lookup`] for somebody who may keep the atom.
    pub fn lookup_pinned(&self, s: &str) -> Option<Atom> {
        let found = self.lookup(s);
        if let Some(a) = found {
            self.pin(a);
        }
        found
    }

    /// Interns `s` for good. If the 32-bit space is exhausted, returns
    /// [`Atom::EMPTY`].
    pub fn intern(&mut self, s: &str) -> Atom {
        let a = self.intern_value(s);
        self.pin(a);
        a
    }

    /// Interns an id, a class or another attribute value, which only stays
    /// while an element has it.
    pub fn intern_value(&mut self, s: &str) -> Atom {
        if s.is_empty() {
            return Atom::EMPTY;
        }
        // It is hashed eight bytes at a time.
        steps::add(s.len() / 8);
        let hash = shared().hasher.hash_one(s);
        let mut slot = match self.find(s, hash) {
            Ok(a) => return a,
            Err(slot) => slot,
        };
        let index = STATIC.len() + self.ends.len();
        if index as u64 >= MAX_ATOMS as u64
            || self.text.len() as u64 + s.len() as u64 > u32::MAX as u64
        {
            return Atom::EMPTY;
        }
        if self.table.needs_growth() {
            let (text, ends) = (&self.text, &self.ends);
            self.table.grow(|a| {
                let s = Self::dynamic(text, ends, a as usize - STATIC.len()).unwrap_or("");
                shared().hasher.hash_one(s)
            });
            slot = match self.table.find(hash, |_| false) {
                Ok(_) => return Atom::EMPTY,
                Err(slot) => slot,
            };
        }
        self.text.push_str(s);
        if self.ends.len() % 64 == 0 {
            self.pinned.push(AtomicU64::new(0));
        }
        self.ends.push(self.text.len() as u32);
        self.table.slots[slot] = index as u32;
        self.table.used += 1;
        Atom(index as u32)
    }

    /// Number of valid atom indices: the static names plus the dynamic ones.
    pub fn len(&self) -> usize {
        STATIC.len() + self.ends.len()
    }

    pub fn bytes(&self) -> usize {
        self.text.bytes_held()
            + self.ends.bytes()
            + self.table.slots.bytes()
            + self.pinned.capacity() * 8
    }

    pub fn shrink(&mut self) {
        self.text.shrink_to_fit();
        self.ends.shrink_to_fit();
        self.pinned.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_names_resolve_to_their_constants() {
        let mut i = Interner::default();
        assert_eq!(i.intern("div"), atoms::DIV);
        assert_eq!(i.lookup("viewBox"), Some(atoms::VIEW_BOX));
        assert_eq!(i.resolve(atoms::ACCEPT_CHARSET), "accept-charset");
        for (n, s) in STATIC.iter().enumerate() {
            assert_eq!(i.lookup(s), Some(Atom(n as u32)), "{s}");
        }
        assert_eq!(i.bytes(), 0);
    }

    #[test]
    fn from_index_checks_the_static_range() {
        assert_eq!(Atom::from_index(atoms::DIV.index()), Some(atoms::DIV));
        assert_eq!(Atom::from_index(0), Some(Atom::EMPTY));
        assert_eq!(Atom::from_index(STATIC.len() as u32), None);
        assert_eq!(Atom::from_index(u32::MAX), None);
        let mut i = Interner::default();
        let a = i.intern("custom-thing");
        assert_eq!(i.len(), STATIC.len() + 1);
        assert_eq!(a.index() as usize, STATIC.len());
    }

    #[test]
    fn dynamic_names_are_unique() {
        let mut i = Interner::default();
        let ids: Vec<Atom> = (0..5000).map(|n| i.intern(&format!("n{n}"))).collect();
        for (n, &a) in ids.iter().enumerate() {
            assert_eq!(i.resolve(a), format!("n{n}"));
            assert_eq!(i.intern(&format!("n{n}")), a);
        }
        assert_eq!(i.lookup("absent"), None);
        assert_eq!(i.intern(""), Atom::EMPTY);
        assert_eq!(i.resolve(Atom(u32::MAX)), "");
    }
}
