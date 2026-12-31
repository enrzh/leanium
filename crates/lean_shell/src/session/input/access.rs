//! The accessibility tree of the page, for someone who does not see it.
//!
//! It is made only after the browser has asked, and then again when something has
//! happened in the page, at most every [`GAP`], and sent only if it is another one. As
//! long as nobody asks this costs one look at an `Option`.
//!
//! What an element is follows from its `role`, else from what HTML says; its name comes
//! from `aria-labelledby`, `aria-label`, what HTML has for that, and its content, in
//! this order. Elements that are nothing of that kind leave their content to what they
//! are in. The numbers of the nodes are those of the document.
//!
//! SEAM: frames are only named, not entered.

mod geometry;
mod structure;

use std::collections::HashMap;
use std::sync::Arc;

use lean_ipc::access::{state, Live, Node, Role, Touch, Tree, MAX_LABEL, MAX_LEVELS, MAX_NODES, MAX_TEXT};
use lean_js::ScrollAlign;
use lean_style::Visibility;

use super::*;
use crate::session::AgentAction;

/// The least time between two trees, and how many times as long as one took to make.
const GAP: Duration = Duration::from_millis(200);
const SHARE: u32 = 10;
/// Most bytes of a name, and of something said about an element.
const NAME: usize = 1000;
/// Most nodes that are looked at for one name, and for all of them.
const LOOKED: usize = 2000;
const LOOKED_IN_ALL: usize = 400_000;
/// Most nodes of the document that are looked at.
const MOST: usize = 200_000;

/// What the session keeps while someone reads the page.
pub(in crate::session) struct Reading {
    /// No tree is made before that.
    next: Instant,
    /// Something may have happened since the last one.
    stale: bool,
    told: Option<Arc<Tree>>,
    revisions: (u64, u64),
}

fn agent_pressable(node: &Node) -> bool {
    matches!(node.role, Role::Button | Role::Link | Role::CheckBox) && !node.is(state::WRITABLE)
}

fn sample_text(text: &str) -> bool {
    text.len() <= 32 && !text.trim().is_empty() && text.bytes().all(|c| c.is_ascii_alphabetic() || c == b' ')
}

/// Whether a role takes its name from what is in it.
fn named_by_content(role: Role) -> bool {
    use Role::*;
    matches!(
        role,
        Heading | Link | Button | CheckBox | Switch | Radio | Option | GridCell | Cell | ColumnHeader | RowHeader | MenuItem | MenuItemCheckBox | MenuItemRadio
            | Tab | TreeItem | Tooltip | Disclosure
    )
}

/// Whether what is in it is nothing by itself.
fn is_whole(role: Role) -> bool {
    use Role::*;
    matches!(
        role,
        Button | CheckBox | Switch | Radio | Option | MenuItemCheckBox | MenuItemRadio | Tab | Image | Canvas | Slider | SpinButton | Progress | Meter
            | ScrollBar | Separator | TextField | PasswordField | SearchField | TextArea | ComboBox | Video | Audio | Frame | Math
    )
}

/// Whether it can be on or off.
fn is_checked(role: Role) -> bool {
    matches!(role, Role::CheckBox | Role::Switch | Role::Radio | Role::MenuItemCheckBox | Role::MenuItemRadio)
}

/// The role of this name, `Some(None)` for one that is none.
fn role_named(name: &str) -> Option<Option<Role>> {
    use Role::*;
    Some(Some(match name {
        "feed" => Feed,
        "treegrid" => TreeGrid,
        "gridcell" => GridCell,
        "rowgroup" => RowGroup,
        "marquee" => Marquee,
        "emphasis" => Emphasis,
        "strong" => Strong,
        "insertion" => Insertion,
        "deletion" => Deletion,
        "mark" => Mark,
        "time" => Time,
        "comment" => Comment,
        "suggestion" => Suggestion,
        "subscript" => Subscript,
        "superscript" => Superscript,
        "alert" => Alert,
        "alertdialog" => AlertDialog,
        "application" => Application,
        "article" => Article,
        "banner" => Banner,
        "blockquote" => Quote,
        "button" => Button,
        "caption" => Caption,
        "cell" => Cell,
        "checkbox" => CheckBox,
        "code" => Code,
        "columnheader" => ColumnHeader,
        "combobox" => EditableComboBox,
        "complementary" => Complementary,
        "contentinfo" => ContentInfo,
        "definition" => Definition,
        "dialog" => Dialog,
        "document" => Document,
        "group" | "generic" => Group,
        "figure" => Figure,
        "form" => Form,
        "grid" => Grid,
        "heading" => Heading,
        "img" | "image" => Image,
        "link" => Link,
        "list" | "directory" => List,
        "listbox" => ListBox,
        "listitem" => ListItem,
        "log" => Log,
        "main" => Main,
        "math" => Math,
        "menu" => Menu,
        "menubar" => MenuBar,
        "menuitem" => MenuItem,
        "menuitemcheckbox" => MenuItemCheckBox,
        "menuitemradio" => MenuItemRadio,
        "meter" => Meter,
        "navigation" => Navigation,
        "note" => Note,
        "option" => Option,
        "paragraph" => Paragraph,
        "progressbar" => Progress,
        "radio" => Radio,
        "radiogroup" => RadioGroup,
        "region" => Region,
        "row" => Row,
        "rowheader" => RowHeader,
        "scrollbar" => ScrollBar,
        "search" => Search,
        "searchbox" => SearchField,
        "separator" => Separator,
        "slider" => Slider,
        "spinbutton" => SpinButton,
        "status" => Status,
        "switch" => Switch,
        "tab" => Tab,
        "table" => Table,
        "tablist" => TabList,
        "tabpanel" => TabPanel,
        "term" => Term,
        "textbox" => TextField,
        "timer" => Timer,
        "toolbar" => ToolBar,
        "tooltip" => Tooltip,
        "tree" => Tree,
        "treeitem" => TreeItem,
        "none" | "presentation" => return Some(None),
        _ => return None,
    }))
}

/// Puts a text behind another one, with single spaces.
fn put(out: &mut String, text: &str, most: usize) {
    for word in text.split_whitespace() {
        if out.len() >= most {
            return;
        }
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&word[..word.floor_char_boundary(most.saturating_sub(out.len()))]);
    }
}

/// What a tree is made from.
struct Maker<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    focus: Option<NodeId>,
    /// Elements by their `id`, and the labels of controls. Made when first needed.
    ids: Option<HashMap<&'a str, NodeId>>,
    labels: Option<HashMap<NodeId, Vec<NodeId>>>,
    /// Nodes that may still be looked at for names.
    looks: usize,
    /// The control that a label is read for: what stands in it is not its name.
    named: Option<NodeId>,
}

impl<'a> Maker<'a> {
    fn attr(&self, node: NodeId, name: &str) -> Option<&'a str> {
        self.doc.attr_by_name(node, name)
    }

    fn is_true(&self, node: NodeId, name: &str) -> bool {
        self.attr(node, name).is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    }

    /// The name of an HTML element, else an empty one.
    fn tag(&self, node: NodeId) -> &'a str {
        self.doc.tag_name(node).filter(|_| self.doc.is_html_element(node)).unwrap_or("")
    }

    /// Whether nothing is seen of a node and what is in it.
    fn is_gone(&self, node: NodeId) -> bool {
        self.styles.get(node).is_none_or(|s| s.layout.display == Display::None)
    }

    fn is_visible(&self, node: NodeId) -> bool {
        self.styles.get(node).is_some_and(|s| s.text.visibility == Visibility::Visible)
    }

    /// Whether the text right in an element is seen. That of a closed `<details>` has no
    /// style of its own that would hide it.
    fn shows_text(&self, node: NodeId) -> bool {
        self.is_visible(node) && (self.tag(node) != "details" || self.attr(node, "open").is_some())
    }

    /// Whether the header or footer is that of the page.
    fn is_of_page(&self, node: NodeId) -> bool {
        !self.doc.ancestors(node).any(|n| matches!(self.tag(n), "article" | "aside" | "main" | "nav" | "section"))
    }

    fn has_label(&self, node: NodeId) -> bool {
        ["aria-label", "aria-labelledby", "title"].iter().any(|a| self.attr(node, a).is_some_and(|v| !v.trim().is_empty()))
    }

    /// What an element is. `None`: nothing by itself.
    fn role(&self, node: NodeId) -> Option<Role> {
        let doc = self.doc;
        let given = self.attr(node, "role").and_then(|v| v.split_ascii_whitespace().find_map(|w| role_named(&w.to_ascii_lowercase())));
        let own = self.native(node);
        match given {
            // What takes the keyboard is something, whatever the page says.
            Some(None) if !forms::is_focusable(doc, node) => None,
            Some(None) => own.or(Some(Role::Group)),
            // A field stays one for whoever types there.
            Some(Some(Role::TextField)) if own == Some(Role::TextArea) || own == Some(Role::PasswordField) => own,
            Some(Some(Role::TextField)) if self.is_true(node, "aria-multiline") => Some(Role::TextArea),
            Some(Some(Role::EditableComboBox)) if !forms::takes_text(doc, node) => Some(Role::ComboBox),
            Some(Some(Role::Region | Role::Form)) if !self.has_label(node) => own,
            Some(role) => role,
            None => own.or_else(|| {
                if forms::is_editable(doc, node) {
                    return Some(Role::TextArea);
                }
                (forms::is_focusable(doc, node)
                    || self.has_label(node)
                    || ["aria-live", "aria-owns", "aria-busy", "aria-atomic"].iter().any(|a| self.attr(node, a).is_some()))
                .then_some(Role::Group)
            }),
        }
    }

    /// The same by HTML alone.
    fn native(&self, node: NodeId) -> Option<Role> {
        let doc = self.doc;
        if !doc.is_html_element(node) {
            return match doc.tag_name(node) {
                Some("svg") => Some(Role::Image),
                Some("math") => Some(Role::Math),
                Some("a") if self.attr(node, "href").is_some() => Some(Role::Link),
                _ => None,
            };
        }
        Some(match self.tag(node) {
            "a" | "area" if self.attr(node, "href").is_some() => Role::Link,
            "em" => Role::Emphasis,
            "strong" => Role::Strong,
            "del" => Role::Deletion,
            "ins" => Role::Insertion,
            "mark" => Role::Mark,
            "time" => Role::Time,
            "sub" => Role::Subscript,
            "sup" => Role::Superscript,
            "article" => Role::Article,
            "aside" => Role::Complementary,
            "audio" if self.attr(node, "controls").is_some() => Role::Audio,
            "blockquote" => Role::Quote,
            "button" => Role::Button,
            "canvas" => Role::Canvas,
            "caption" | "figcaption" | "legend" => Role::Caption,
            "code" | "pre" => Role::Code,
            "dd" => Role::Definition,
            "details" | "fieldset" | "address" | "hgroup" | "optgroup" => Role::Group,
            "dialog" => Role::Dialog,
            "dl" => Role::DescriptionList,
            "dt" | "dfn" => Role::Term,
            "figure" => Role::Figure,
            "footer" if self.is_of_page(node) => Role::ContentInfo,
            "form" if self.has_label(node) => Role::Form,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Role::Heading,
            "header" if self.is_of_page(node) => Role::Banner,
            "hr" => Role::Separator,
            "iframe" | "frame" | "embed" | "object" => Role::Frame,
            // One with an empty text is there for the eye only.
            "img" => match self.attr(node, "alt") {
                Some("") if !self.has_label(node) => return None,
                _ => Role::Image,
            },
            "input" => match forms::input_type(doc, node).as_deref() {
                Some("hidden") | None => return None,
                Some("checkbox") if self.attr(node, "switch").is_some() => Role::Switch,
                Some("checkbox") => Role::CheckBox,
                Some("radio") => Role::Radio,
                Some("submit" | "reset" | "button" | "file" | "image" | "color") => Role::Button,
                Some("range") => Role::Slider,
                Some("number") => Role::SpinButton,
                Some("password") => Role::PasswordField,
                // The page shows it.
                Some("text" | "") if doc.holds_password(node) => Role::PasswordField,
                Some("search") => Role::SearchField,
                Some(_) => Role::TextField,
            },
            "li" => Role::ListItem,
            "main" => Role::Main,
            "menu" | "ol" | "ul" => Role::List,
            "meter" => Role::Meter,
            "nav" => Role::Navigation,
            "option" => Role::Option,
            "output" => Role::Status,
            "p" => Role::Paragraph,
            "progress" => Role::Progress,
            "search" => Role::Search,
            "section" if self.has_label(node) => Role::Region,
            "select" if self.is_list(node) => Role::ListBox,
            "select" => Role::ComboBox,
            "summary" => Role::Disclosure,
            // Those that only arrange things have no borders and no heads.
            "table" if self.is_table(node) => Role::Table,
            "thead" | "tbody" | "tfoot" if self.in_table(node) => Role::RowGroup,
            "tr" if self.in_table(node) => Role::Row,
            "td" if self.in_table(node) => Role::Cell,
            "th" if self.in_table(node) => {
                let of_row = self.attr(node, "scope").is_some_and(|s| s.eq_ignore_ascii_case("row"));
                if of_row { Role::RowHeader } else { Role::ColumnHeader }
            }
            "textarea" => Role::TextArea,
            "video" => Role::Video,
            _ => return None,
        })
    }

    fn is_list(&self, select: NodeId) -> bool {
        self.attr(select, "multiple").is_some() || self.attr(select, "size").and_then(|s| s.trim().parse::<u32>().ok()).is_some_and(|n| n > 1)
    }

    fn is_table(&self, table: NodeId) -> bool {
        self.has_label(table) || self.attr(table, "border").is_some_and(|b| b.trim() != "0")
            || self.doc.descendants(table).take(200).any(|n| matches!(self.tag(n), "th" | "caption" | "thead"))
    }

    fn in_table(&self, node: NodeId) -> bool {
        let table = self.doc.ancestors(node).take(8).find(|&n| self.tag(n) == "table");
        table.is_some_and(|t| matches!(self.role(t), Some(Role::Table | Role::Grid | Role::TreeGrid)))
    }

    /// The element of an `id`.
    fn by_id(&mut self, id: &str) -> Option<NodeId> {
        let doc = self.doc;
        let all = self.ids.get_or_insert_with(|| {
            let mut all = HashMap::new();
            for n in doc.descendants(doc.root()).take(MOST) {
                if let Some(id) = doc.attr_by_name(n, "id") {
                    all.entry(id).or_insert(n);
                }
            }
            all
        });
        all.get(id).copied()
    }

    fn labels_of(&mut self, control: NodeId) -> Vec<NodeId> {
        if self.labels.is_none() {
            let doc = self.doc;
            let all: Vec<NodeId> = doc.descendants(doc.root()).take(MOST).filter(|&n| self.tag(n) == "label").take(MAX_NODES).collect();
            let mut labels: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
            for label in all {
                let target = match self.attr(label, "for") {
                    Some(id) => self.by_id(id),
                    None => forms::label_target(doc, label),
                };
                if let Some(target) = target {
                    labels.entry(target).or_default().push(label);
                }
            }
            self.labels = Some(labels);
        }
        self.labels.as_ref().and_then(|l| l.get(&control)).cloned().unwrap_or_default()
    }

    /// The text in an element, with the names of what is in it. `all`: also of what is
    /// hidden, if a page names something with that.
    fn content(&mut self, node: NodeId, all: bool, out: &mut String) {
        let doc = self.doc;
        let mut open = vec![node];
        let mut left = LOOKED;
        while let Some(n) = open.pop() {
            if left == 0 || self.looks == 0 || out.len() >= NAME {
                return;
            }
            left -= 1;
            self.looks -= 1;
            if let Some(text) = doc.text(n).filter(|_| doc.is_text(n)) {
                let seen = all || doc.flat_parent(n).is_some_and(|p| self.shows_text(p));
                if seen {
                    // Words go on over elements within a line.
                    if text.starts_with(char::is_whitespace) && !out.is_empty() && !out.ends_with(' ') {
                        out.push(' ');
                    }
                    let mut first = true;
                    for word in text.split_whitespace() {
                        if !std::mem::take(&mut first) {
                            out.push(' ');
                        }
                        out.push_str(&word[..word.floor_char_boundary(NAME)]);
                        if out.len() >= NAME {
                            return;
                        }
                    }
                    if !first && text.ends_with(char::is_whitespace) {
                        out.push(' ');
                    }
                }
                continue;
            }
            if n != node {
                if self.named == Some(n) {
                    continue;
                }
                if !all && self.is_gone(n) || self.is_true(n, "aria-hidden") || matches!(self.tag(n), "script" | "style" | "template") {
                    continue;
                }
                let own = self.attr(n, "aria-label").or_else(|| match self.tag(n) {
                    "img" | "area" => self.attr(n, "alt"),
                    _ => None,
                });
                if let Some(own) = own.filter(|l| !l.trim().is_empty()) {
                    put(out, own, NAME);
                    continue;
                }
                match self.tag(n) {
                    // What is typed or chosen there belongs to the name.
                    "input" if forms::text_kind(doc, n) == Some(TextKind::Line) => {
                        if !doc.holds_password(n) {
                            put(out, &forms::value(doc, n), NAME);
                        }
                        continue;
                    }
                    "select" => {
                        if let Some(o) = forms::chosen(doc, n) {
                            put(out, &forms::option_label(doc, o), NAME);
                        }
                        continue;
                    }
                    "textarea" => continue,
                    _ => {}
                }
                let inline = self.styles.get(n).is_some_and(|s| matches!(s.layout.display, Display::Inline | Display::Contents));
                if !inline && !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            let first = open.len();
            open.extend(doc.flat_children(n).take(left));
            open[first..].reverse();
        }
    }

    /// The texts of the elements that an attribute names.
    fn named_there(&mut self, node: NodeId, attr: &str) -> String {
        let mut out = String::new();
        for id in self.attr(node, attr).unwrap_or("").split_ascii_whitespace().take(20) {
            let Some(there) = self.by_id(id) else { continue };
            let mut text = String::new();
            match self.attr(there, "aria-label").filter(|l| !l.trim().is_empty()) {
                Some(label) => text.push_str(&label[..label.floor_char_boundary(NAME)]),
                None => self.content(there, true, &mut text),
            }
            put(&mut out, &text, NAME);
        }
        out
    }

    /// What an element is called, and more about it if that is not the same.
    fn name(&mut self, node: NodeId, role: Role) -> (String, String) {
        let mut name = self.named_there(node, "aria-labelledby");
        if name.is_empty() {
            put(&mut name, self.attr(node, "aria-label").unwrap_or(""), NAME);
        }
        if name.is_empty() {
            self.native_name(node, role, &mut name);
        }
        if name.is_empty() && named_by_content(role) {
            self.content(node, false, &mut name);
            name = name.trim().to_owned();
        }
        let mut hint = self.named_there(node, "aria-describedby");
        if self.attr(node, "aria-invalid").is_some_and(|s| !s.eq_ignore_ascii_case("false")) {
            put(&mut hint, &self.named_there(node, "aria-errormessage"), NAME);
        }
        if hint.is_empty() {
            put(&mut hint, self.attr(node, "aria-description").unwrap_or(""), NAME);
        }
        for attr in ["title", "placeholder", "aria-placeholder"] {
            let text = self.attr(node, attr).unwrap_or("");
            if name.is_empty() {
                put(&mut name, text, NAME);
            } else if hint.is_empty() && !text.trim().is_empty() && text.trim() != name {
                put(&mut hint, text, NAME);
            }
        }
        (name, hint)
    }

    /// What HTML has to name something.
    fn native_name(&mut self, node: NodeId, role: Role, out: &mut String) {
        let doc = self.doc;
        let tag = self.tag(node);
        if matches!(tag, "input" | "select" | "textarea" | "button" | "meter" | "progress" | "output") {
            self.named = Some(node);
            for label in self.labels_of(node) {
                let mut text = String::new();
                self.content(label, false, &mut text);
                put(out, &text, NAME);
            }
            self.named = None;
        }
        if !out.is_empty() {
            return;
        }
        let child = |tags: &[&str]| doc.children(node).find(|&n| doc.tag_name(n).is_some_and(|t| tags.contains(&t)));
        match tag {
            "img" | "area" => put(out, self.attr(node, "alt").unwrap_or(""), NAME),
            "input" if role == Role::Button => {
                let kind = forms::input_type(doc, node).unwrap_or_default();
                let fallback = match kind.as_str() {
                    "submit" => "Submit",
                    "reset" => "Reset",
                    "file" => "Choose File",
                    "color" => "Color",
                    _ => "",
                };
                let own = if kind == "image" { self.attr(node, "alt") } else { doc.attr_by_name(node, "value") };
                let own = own.filter(|_| !doc.holds_password(node));
                put(out, own.filter(|v| !v.trim().is_empty()).unwrap_or(fallback), NAME);
            }
            "option" | "optgroup" => put(out, &forms::option_label(doc, node), NAME),
            "fieldset" | "figure" | "table" => {
                if let Some(n) = child(&["legend", "figcaption", "caption"]) {
                    self.content(n, false, out);
                    *out = out.trim().to_owned();
                }
            }
            "" => {
                if let Some(title) = child(&["title"]) {
                    self.content(title, true, out);
                    *out = out.trim().to_owned();
                }
            }
            _ => {}
        }
    }

    /// The number in an attribute.
    fn number(&self, node: NodeId, names: [&str; 2]) -> Option<f32> {
        names.iter().find_map(|n| self.attr(node, n)?.trim().parse::<f32>().ok()).filter(|v| v.is_finite())
    }

    /// What stands in a control, and the numbers of it.
    fn value(&self, node: NodeId, role: Role) -> (String, Option<[f32; 3]>) {
        let doc = self.doc;
        // Whatever the page says that it is.
        if doc.holds_password(node) || forms::text_kind(doc, node) == Some(TextKind::Password) {
            return Default::default();
        }
        let mut text = String::new();
        let mut set = |t: &str| text.push_str(&t[..t.floor_char_boundary(MAX_LABEL)]);
        let mut range = None;
        match role {
            Role::TextField | Role::SearchField | Role::EditableComboBox | Role::TextArea | Role::SpinButton => {
                match forms::text_kind(doc, node) {
                    Some(_) => set(&forms::value(doc, node)),
                    None => set(&doc.text_content(node)),
                }
            }
            Role::ComboBox if self.tag(node) == "select" => {
                if let Some(o) = forms::chosen(doc, node) {
                    set(&forms::option_label(doc, o));
                }
            }
            Role::ComboBox => set(doc.text_content(node).trim()),
            _ => {}
        }
        if matches!(role, Role::Slider | Role::SpinButton | Role::Progress | Role::Meter | Role::ScrollBar) {
            let native = matches!(self.tag(node), "input" | "progress" | "meter");
            let whole = if matches!(self.tag(node), "progress" | "meter") { 1.0 } else { 100.0 };
            let least = self.number(node, ["aria-valuemin", "min"]).unwrap_or(0.0);
            let most = self.number(node, ["aria-valuemax", "max"]).unwrap_or(whole);
            let typed = (self.tag(node) == "input").then(|| forms::value(doc, node).trim().parse::<f32>().ok()).flatten();
            let now = typed.or_else(|| self.number(node, ["aria-valuenow", if native { "value" } else { "aria-valuenow" }]));
            let now = now.or((self.tag(node) == "input" && role == Role::Slider).then_some((least + most) / 2.0));
            range = now.filter(|n| n.is_finite()).map(|now| [now, least, most.max(least)]);
            if let Some(said) = self.attr(node, "aria-valuetext") {
                set(said);
            }
        }
        (text, range)
    }

    fn states(&self, node: NodeId, role: Role) -> u32 {
        let doc = self.doc;
        let mut all = 0;
        let mut set = |on: bool, bits: u32| all |= if on { bits } else { 0 };
        let has = |name: &str| self.attr(node, name).is_some();
        let says = |name: &str| self.attr(node, name).map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty() && v != "undefined");
        let off = forms::is_disabled(doc, node) || self.is_true(node, "aria-disabled");
        let field = forms::takes_text(doc, node);
        set(
            matches!(role, Role::TextField | Role::TextArea | Role::SearchField | Role::EditableComboBox)
                && matches!(forms::text_kind(doc, node), Some(TextKind::Line | TextKind::Area))
                && !doc.holds_password(node),
            state::TEXT,
        );
        set(self.is_true(node, "aria-atomic") || !has("aria-atomic") && matches!(role, Role::Status | Role::Alert), state::ATOMIC);
        set(self.attr(node, "aria-live").is_some_and(|s| s.trim().eq_ignore_ascii_case("off")), state::SILENT);
        set(off, state::DISABLED);
        set(forms::is_focusable(doc, node), state::FOCUSABLE);
        let acts = matches!(
            role,
            Role::Link | Role::Button | Role::ComboBox | Role::Option | Role::MenuItem | Role::Tab | Role::TreeItem | Role::Disclosure
        );
        set(!off && !field && (acts || is_checked(role)), state::PRESSABLE);
        set(has("required") || self.is_true(node, "aria-required"), state::REQUIRED);
        let fixed = field && has("readonly") || self.is_true(node, "aria-readonly");
        set(fixed, state::READ_ONLY);
        set(!off && !fixed && (field || slider::is_slider(doc, node)), state::WRITABLE);
        set(!off && !fixed && matches!(role, Role::Slider | Role::SpinButton) && forms::is_focusable(doc, node), state::ADJUSTABLE);
        set(says("aria-invalid").is_some_and(|v| v != "false"), state::INVALID);
        set(self.is_true(node, "aria-modal"), state::MODAL);
        set(self.is_true(node, "aria-busy"), state::BUSY);
        set(has("multiple") || self.is_true(node, "aria-multiselectable"), state::MULTIPLE);
        set(says("aria-haspopup").is_some_and(|v| v != "false"), state::POPUP);
        set(says("aria-current").is_some_and(|v| v != "false"), state::CURRENT);
        if is_checked(role) || role == Role::Button || has("aria-checked") {
            // A button that stays down.
            let given = says(if role == Role::Button { "aria-pressed" } else { "aria-checked" });
            let native = forms::is_checkable(doc, node);
            set(native || is_checked(role) || given.is_some(), state::CHECKABLE);
            let on = if native { doc.attr(node, a::CHECKED).is_some() } else { given.as_deref() == Some("true") };
            set(on, state::CHECKED);
            set(!native && given.as_deref() == Some("mixed") && !matches!(role, Role::Switch | Role::Radio | Role::MenuItemRadio), state::MIXED);
        }
        if matches!(
            role,
            Role::Option | Role::Tab | Role::Row | Role::Cell | Role::GridCell | Role::RowHeader | Role::ColumnHeader | Role::TreeItem
        ) {
            let given = says("aria-selected");
            let native = self.tag(node) == "option";
            set(native || given.is_some() || role == Role::Tab, state::SELECTABLE);
            set(if native { doc.attr(node, a::SELECTED).is_some() } else { given.as_deref() == Some("true") }, state::SELECTED);
        }
        let open = match self.tag(node) {
            "summary" => doc.parent(node).filter(|&p| self.tag(p) == "details").map(|p| self.attr(p, "open").is_some()),
            _ => says("aria-expanded").map(|v| v == "true"),
        };
        set(open.is_some(), state::EXPANDABLE);
        set(open == Some(true), state::EXPANDED);
        all
    }

    fn live(&self, node: NodeId, role: Role) -> Live {
        match self.attr(node, "aria-live").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("polite") => Live::Polite,
            Some("assertive") => Live::Assertive,
            Some(_) => Live::Off,
            None => match role {
                Role::Alert => Live::Assertive,
                Role::Status | Role::Log => Live::Polite,
                _ => Live::Off,
            },
        }
    }

    fn level(&self, node: NodeId, role: Role) -> u8 {
        let given = self.attr(node, "aria-level").and_then(|l| l.trim().parse::<u8>().ok()).filter(|l| *l > 0);
        match role {
            Role::Heading => given.or_else(|| self.tag(node).strip_prefix('h')?.parse().ok()).unwrap_or(2),
            Role::TreeItem => given.unwrap_or(0),
            _ => 0,
        }
    }

    /// The tree. `rect` says where something is, and whether that scrolls with the page.
    fn tree(&mut self, title: &str, usable: Option<&[NodeId]>, rect: impl Fn(NodeId) -> Option<(Rect, bool)>) -> Tree {
        let doc = self.doc;
        let mut nodes = Vec::new();
        let area = |r: &Rect| [r.x, r.y, r.width, r.height];
        let mut name = String::new();
        put(&mut name, title, NAME);
        let page = Node { id: doc.root().index() as u32, role: Role::Page, name, states: state::FOCUSABLE, ..Node::default() };
        let mut weight = page.name.len();
        nodes.push(page);
        // With what each is in, and how deep that is.
        let mut open: Vec<(NodeId, u32, usize)> = vec![(doc.root(), 0, 1)];
        let (mut left, mut cut) = (MOST, false);
        while let Some((node, parent, depth)) = open.pop() {
            if nodes.len() >= MAX_NODES || weight >= MAX_TEXT - 3 * MAX_LABEL || left == 0 {
                cut = true;
                break;
            }
            left -= 1;
            let (mut within, mut deep) = (parent, depth);
            if let Some(text) = doc.text(node).filter(|_| doc.is_text(node)) {
                let seen = |p: NodeId| self.shows_text(p) && !is_blocked(doc, usable, p);
                if text.trim().is_empty() || !doc.flat_parent(node).is_some_and(seen) {
                    continue;
                }
                let mut name = String::new();
                put(&mut name, text, MAX_LABEL);
                weight += name.len();
                let (r, fixed) = rect(node).unwrap_or_default();
                let states = if fixed { state::FIXED } else { 0 };
                nodes.push(Node { id: node.index() as u32, parent, role: Role::Text, name, area: area(&r), states, ..Node::default() });
                continue;
            }
            if doc.is_element(node) {
                let focused = self.focus == Some(node);
                if self.is_gone(node) || !focused && self.is_true(node, "aria-hidden") {
                    continue;
                }
                let role = self.role(node).or(focused.then_some(Role::Group));
                // What the user cannot come to may still have a dialog in it.
                let there = |n: NodeId| self.is_visible(n) && (focused || !is_blocked(doc, usable, n));
                if let Some(role) = role.filter(|_| there(node)) {
                    let ((name, hint), (value, range)) = (self.name(node, role), self.value(node, role));
                    let (r, fixed) = rect(node).unwrap_or_default();
                    let mut states = self.states(node, role) | if fixed { state::FIXED } else { 0 };
                    if usable.is_some_and(|u| u.first() == Some(&node)) {
                        states |= state::MODAL;
                    }
                    let (live, level) = (self.live(node, role), self.level(node, role));
                    let mut new = Node {
                        id: node.index() as u32,
                        parent,
                        role,
                        states,
                        live,
                        level,
                        name,
                        value,
                        hint,
                        range,
                        area: area(&r),
                        ..Node::default()
                    };
                    self.describe(node, &mut new);
                    weight += new.name.len() + new.value.len() + new.hint.len();
                    let whole = is_whole(role) && !forms::is_editable(doc, node);
                    // Deeper ones are next to those in which they are.
                    if depth < MAX_LEVELS - 1 {
                        (within, deep) = (nodes.len() as u32, depth + 1);
                    }
                    nodes.push(new);
                    if whole {
                        continue;
                    }
                }
            }
            let first = open.len();
            open.extend(doc.flat_children(node).take(left).map(|n| (n, within, deep)));
            open[first..].reverse();
        }
        let id = |n: NodeId| n.index() as u32;
        let known = |f: &u32| nodes.iter().any(|n| n.id == *f);
        let focus = self.focus.map(id).filter(known);
        let mut tree = Tree { nodes, focus, cut };
        tree.trim();
        self.ownership(&mut tree.nodes);
        structure::sets(&mut tree.nodes);
        structure::tables(&mut tree.nodes);
        tree
    }
}

impl PageSession<'_> {
    /// Someone reads the page, or not any more. The tree comes with the next updates.
    pub(in crate::session) fn read_aloud(&mut self, on: bool) {
        self.input.reading = on.then(|| Reading { next: Instant::now(), stale: true, told: None, revisions: (0, 0) });
    }

    /// When a tree is to be made.
    pub(in crate::session) fn read_at(&self) -> Option<Instant> {
        self.input.reading.as_ref().filter(|r| r.stale && self.visible).map(|r| r.next)
    }

    /// Before the browser gets the updates: makes the tree if it is time.
    pub(in crate::session) fn follow_reading(&mut self) {
        let Some(reading) = &mut self.input.reading else { return };
        if self.frozen || !self.visible {
            // It is sent again when someone is there.
            (reading.told, reading.stale) = (None, true);
            return;
        }
        let now = Instant::now();
        reading.stale = true;
        if now < reading.next {
            return;
        }
        reading.next = now + GAP;
        let Some(tree) = self.reading_tree() else { return };
        let took = now.elapsed();
        let Some(reading) = &mut self.input.reading else { return };
        (reading.next, reading.stale) = (Instant::now() + GAP.max(took * SHARE), false);
        let revisions = self.engine.doc(|d| d.revisions());
        // A driver reference can outlive a change that restores identical markup.
        let referenced = reading.told.as_ref().is_some_and(|t| Arc::weak_count(t) != 0);
        if reading.told.as_deref() != Some(&tree) || (referenced && reading.revisions != revisions) {
            let tree = Arc::new(tree);
            reading.told = Some(tree.clone());
            self.updates.push(Update::Access(tree));
        }
        reading.revisions = revisions;
    }

    fn reading_tree(&self) -> Option<Tree> {
        let usable = self.usable();
        let v = self.view.borrow();
        let (layout, styles) = (v.layout.as_ref()?, v.styles.as_ref()?);
        // Texts have no boxes of their own, only pieces of lines.
        let texts = layout.text_boxes();
        self.engine.doc(|doc| {
            let rect = |node: NodeId| {
                let r = match doc.is_text(node) {
                    true => *texts.get(&(node.index() as u32))?,
                    false => layout.node_rect_with(node, &mut v.index.borrow_mut())?,
                };
                // A text is where the element around it is.
                let carrier = if doc.is_text(node) { doc.flat_parent_element(node)? } else { node };
                let ((mut dx, mut dy), fixed) = crate::places::shift(doc, styles, &v.scrolls, carrier);
                if let Some(p) = v.scrolls.get(&carrier).filter(|_| carrier != node) {
                    (dx, dy) = (dx + p.x, dy + p.y);
                }
                let (sx, sy) = v.stuck(carrier);
                Some((Rect::new(r.x - dx + sx, r.y - dy + sy, r.width, r.height), fixed))
            };
            let focus = self.input.focus.filter(|&n| connected(doc, n));
            let mut maker = Maker { doc, styles, focus, ids: None, labels: None, looks: LOOKED_IN_ALL, named: None };
            let mut tree = maker.tree(&self.title, usable.as_deref(), rect);
            if let Some(e) = self.input.edit.as_ref().filter(|e| focus == Some(e.node)) {
                if let Some(n) = tree.nodes.iter_mut().find(|n| n.id as usize == e.node.index() && n.is(state::TEXT) && n.value == e.text.text())
                {
                    n.selection = Some(e.text.access_selection());
                }
            }
            self.label_selection(&mut tree, doc);
            if let Some(fonts) = v.fonts.as_ref() {
                self.run_geometry(&mut tree, doc, layout, fonts, &texts);
            }
            Some(tree)
        })
    }

    /// The element of this number, if someone who reads the page can come to it.
    fn read_element(&self, number: u32) -> Option<NodeId> {
        let node = NodeId::from_index(number as usize)?;
        let usable = self.usable();
        let there = self.engine.doc(|d| d.is_alive(node) && connected(d, node) && !is_blocked(d, usable.as_deref(), node));
        if !there || self.input.reading.is_none() {
            return None;
        }
        let element = self.engine.doc(|d| if d.is_element(node) { Some(node) } else { d.flat_parent_element(node) });
        element.filter(|&n| self.is_shown(n))
    }

    /// Someone writes this into a field in place of what is there, or gives a slider this
    /// value. The page hears the same as if the user had typed it.
    pub(in crate::session) fn enter_text(&mut self, number: u32, text: &str) {
        let Some(element) = self.read_element(number) else { return };
        if self.engine.doc(|d| slider::is_slider(d, element)) {
            if let Some(value) = text.trim().parse().ok().filter(|v: &f64| v.is_finite()) {
                self.slide_to(element, value);
            }
            return;
        }
        let writes = self.engine.doc(|d| {
            forms::takes_text(d, element) && !forms::is_disabled(d, element) && d.attr_by_name(element, "readonly").is_none()
        });
        if !writes {
            return;
        }
        self.set_focus(Some(element));
        // Script may have moved it on.
        if self.input.focus != Some(element) {
            return;
        }
        self.led_to(Some(element));
        self.sync_edit();
        if let Some(host) = self.host_now() {
            self.replace_host(host, text);
            return;
        }
        if self.input.composing.is_some() || self.input.edit.as_ref().is_none_or(|e| e.node != element) {
            return;
        }
        // As much of it as fits; more would be refused as a whole.
        let most = self.engine.doc(|d| d.attr_by_name(element, "maxlength").and_then(|m| m.trim().parse::<usize>().ok()));
        let text = &text[..most.map_or(text.len(), |most| from_utf16(text, most))];
        self.change_text("insertReplacementText", Some(text), |t| {
            t.select_all();
            t.insert(text);
        });
    }

    /// Local controls only. A queued operation must still refer to the tree we published.
    /// Check the live document too, since accessibility updates are rate limited.
    /// Acceptance commits the operation before a synchronous handler can block on a dialog.
    pub fn agent_action(&mut self, action: AgentAction, number: u32, tree: std::sync::Weak<Tree>, accept: impl FnOnce() -> bool) -> bool {
        if self.frozen || !self.visible || self.is_gone()
            || self.view.borrow().transition.as_ref().is_some_and(|t| t.suppressed) {
            return false;
        }
        self.refresh_now();
        let Some(element) = self.agent_element(&action, number, &tree) else { return false };
        // Dispatch directly to that element. No focus handler or hit test can retarget it.
        if !accept() { return false; }
        match action {
            AgentAction::Press => self.click(element, Mods::default(), 1),
            AgentAction::Focus => self.touch_node(number, Touch::Focus),
            AgentAction::Fill(text) => self.enter_text(number, &text),
        }
        true
    }

    fn agent_element(&self, action: &AgentAction, number: u32, tree: &std::sync::Weak<Tree>) -> Option<NodeId> {
        let reading = self.input.reading.as_ref()?;
        let told = reading.told.as_ref()?;
        if !tree.ptr_eq(&Arc::downgrade(told)) || reading.revisions != self.engine.doc(|d| d.revisions())
            || self.reading_tree().as_ref() != Some(told.as_ref()) {
            return None;
        }
        let node = told.nodes.iter().find(|n| n.id == number)?;
        if node.is(state::DISABLED) { return None; }
        let element = self.read_element(number)?;
        let allowed = match action {
            AgentAction::Press => agent_pressable(node),
            AgentAction::Focus => (agent_pressable(node) || self.sample_field(node, element))
                && self.engine.doc(|d| forms::is_focusable(d, element)),
            AgentAction::Fill(text) => self.sample_field(node, element) && sample_text(text),
        };
        if !allowed { return None; }
        let disabled = self.engine.doc(|d| std::iter::once(element).chain(around(d, element)).any(|n| forms::is_disabled(d, n)));
        (element.index() == number as usize && !disabled).then_some(element)
    }

    fn sample_field(&self, node: &Node, element: NodeId) -> bool {
        node.role == Role::TextField && node.is(state::WRITABLE) && self.engine.doc(|d| {
            d.tag(element) == Some(a::INPUT) && d.attr_by_name(element, "type") == Some("text")
                && matches!(d.attr_by_name(element, "data-sample"), Some("colour" | "shape" | "animal"))
                && d.attr_by_name(element, "autocomplete") == Some("off") && !d.holds_password(element)
        })
    }

    /// Does what someone wants with an element of the tree, as if the user did it there.
    pub(in crate::session) fn touch_node(&mut self, number: u32, touch: Touch) {
        let Some(element) = self.read_element(number) else { return };
        let focusable = self.engine.doc(|d| forms::is_focusable(d, element));
        match touch {
            Touch::Select(anchor, caret) => {
                if self.select_label(number, anchor, caret) {
                    return;
                }
                let Some(old) = self
                    .input
                    .reading
                    .as_ref()
                    .and_then(|r| r.told.as_ref())
                    .and_then(|t| t.nodes.iter().find(|n| n.id == number && n.is(state::TEXT) && !n.is(state::DISABLED)))
                    .map(|n| n.value.clone())
                else {
                    return;
                };
                if !focusable || element.index() != number as usize {
                    return;
                }
                self.set_focus(Some(element));
                self.sync_edit();
                if self.input.composing.is_none()
                    && self.input.focus == Some(element)
                    && self.input.edit.as_ref().is_some_and(|e| e.node == element && e.kind != TextKind::Password && e.text.text() == old)
                    && self.engine.doc(|d| !d.holds_password(element))
                {
                    self.edit_caret(|t| t.access_select(anchor, caret));
                }
            }
            Touch::Show => {
                self.refresh_now();
                self.scroll_into_view(element, ScrollAlign::Nearest);
            }
            Touch::Focus if focusable => {
                self.input.by_key = true;
                self.set_focus(Some(element));
                self.input.by_key = false;
                self.show = Some(element);
            }
            Touch::Focus => {}
            Touch::More | Touch::Less if focusable => {
                self.set_focus(Some(element));
                if self.input.focus == Some(element) {
                    // Sliders that a page has made itself know the arrow keys as well.
                    let key = if touch == Touch::More { Key::Up } else { Key::Down };
                    self.key(key.clone(), Mods::default(), true, None);
                    self.key(key, Mods::default(), false, None);
                }
            }
            Touch::More | Touch::Less => {}
            Touch::Press => {
                if focusable {
                    self.set_focus(Some(element));
                    self.led_to(Some(element));
                }
                if self.engine.doc(|d| d.tag(element) == Some(a::SELECT)) {
                    self.open_popup(element);
                } else if self.engine.doc(|d| d.is_alive(element) && connected(d, element)) {
                    self.click(element, Mods::default(), 1);
                }
            }
        }
    }
}
