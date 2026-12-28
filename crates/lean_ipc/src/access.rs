//! What a page is to someone who does not see it: the accessibility tree, and the
//! words of the field that is being edited, for the spell checker of the system.
//!
//! A page makes a [`Tree`] only after the browser has asked for it, because a program
//! that reads it has asked the browser. It is the whole tree each time, at most
//! [`MAX_NODES`] nodes with [`MAX_TEXT`] bytes of text; what is more is cut off, and
//! [`Tree::cut`] says so. The browser turns it into what the system wants, whose
//! library ends the process if a tree is none. So [`Tree::read`] takes only what is
//! one: each node comes after the one it is in, no number comes twice, and nothing
//! is deeper than [`MAX_LEVELS`].
//!
//! The words of a field ([`Words`]) go to the browser with their places. What is
//! misspelled the page is never told: the browser draws the lines itself, and nothing
//! comes back but a word that the user has chosen in the menu.

use std::collections::HashSet;

use crate::act::cut;
use crate::favor::{area_in, area_out, Area};
use crate::wire::{Fault, Reader, Writer};

/// Most nodes of a tree.
pub const MAX_NODES: usize = 6000;
/// Most text in all nodes together, in bytes.
pub const MAX_TEXT: usize = 512 << 10;
/// Upper bound for character geometry per tree.
pub const MAX_METRICS: usize = 16384;
/// Longest single text.
pub const MAX_LABEL: usize = 8 << 10;
/// Nodes in each other.
pub const MAX_LEVELS: usize = 64;
/// Longest text of a field that is checked at once: what is around the caret.
pub const MAX_CHECKED: usize = 4 << 10;
/// Most words of it.
pub const MAX_WORDS: usize = 1000;
/// Most parts of a word, if it goes over several lines.
const MAX_PARTS: usize = 4;
/// Longest word that the user chooses instead.
pub const MAX_WORD: usize = 256;

macro_rules! roles {
    ($($(#[$($doc:tt)*])* $name:ident,)*) => {
        /// What something is. The names are those of ARIA, more or less.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum Role { $($(#[$($doc)*])* $name,)* }

        /// All of them, by their numbers.
        const ROLES: &[Role] = &[$(Role::$name,)*];
    };
}

roles! {
    /// Things that belong together.
    #[default]
    Group,
    /// Text; it is in [`Node::name`].
    Text,
    /// A page.
    Page,
    /// A heading; see [`Node::level`].
    Heading,
    /// A link.
    Link,
    /// A button.
    Button,
    /// A box that is on, off or neither.
    CheckBox,
    /// The same as a switch.
    Switch,
    /// One of several, of which one is on.
    Radio,
    /// Those.
    RadioGroup,
    /// One line that can be edited.
    TextField,
    /// The same for a password; never with a value.
    PasswordField,
    /// The same to search.
    SearchField,
    /// Several lines that can be edited.
    TextArea,
    /// A field for a number.
    SpinButton,
    /// A slider.
    Slider,
    /// A button with a list of which one is chosen.
    ComboBox,
    /// The same with a field.
    EditableComboBox,
    /// A list of which something is chosen.
    ListBox,
    /// An entry of it.
    Option,
    /// A list.
    List,
    /// An entry of it.
    ListItem,
    /// A list of terms.
    DescriptionList,
    /// A term.
    Term,
    /// What it means.
    Definition,
    /// A table.
    Table,
    /// One whose cells can be used.
    Grid,
    /// A row.
    Row,
    /// A cell.
    Cell,
    /// The head of a column.
    ColumnHeader,
    /// The head of a row.
    RowHeader,
    /// A caption.
    Caption,
    /// A picture.
    Image,
    /// A picture with a caption.
    Figure,
    /// A drawing.
    Canvas,
    /// The main part.
    Main,
    /// Links of the site.
    Navigation,
    /// The head of the page.
    Banner,
    /// The foot of the page.
    ContentInfo,
    /// Something aside.
    Complementary,
    /// Another part with a name.
    Region,
    /// A search.
    Search,
    /// A form.
    Form,
    /// An article.
    Article,
    /// A paragraph.
    Paragraph,
    /// Words of someone else.
    Quote,
    /// Code.
    Code,
    /// Mathematics.
    Math,
    /// A dialog.
    Dialog,
    /// An urgent one.
    AlertDialog,
    /// Something urgent.
    Alert,
    /// How things stand.
    Status,
    /// A log.
    Log,
    /// A clock.
    Timer,
    /// A note.
    Note,
    /// A tooltip.
    Tooltip,
    /// A menu.
    Menu,
    /// A bar of menus.
    MenuBar,
    /// An entry of a menu.
    MenuItem,
    /// One that is on or off.
    MenuItemCheckBox,
    /// One of several, of which one is on.
    MenuItemRadio,
    /// A bar of tabs.
    TabList,
    /// A tab.
    Tab,
    /// What it shows.
    TabPanel,
    /// A bar of buttons.
    ToolBar,
    /// A tree.
    Tree,
    /// An entry of it.
    TreeItem,
    /// How far something is.
    Progress,
    /// A measure.
    Meter,
    /// A scrollbar.
    ScrollBar,
    /// A line between things.
    Separator,
    /// What opens and closes more.
    Disclosure,
    /// A film.
    Video,
    /// A sound.
    Audio,
    /// A frame, of which nothing more is known.
    Frame,
    /// A document in the page.
    Document,
    /// Something that treats keys itself.
    Application,
    /// ARIA feed.
    Feed,
    /// ARIA treegrid.
    TreeGrid,
    /// ARIA gridcell.
    GridCell,
    /// ARIA rowgroup.
    RowGroup,
    /// ARIA marquee.
    Marquee,
    /// ARIA emphasis.
    Emphasis,
    /// ARIA strong.
    Strong,
    /// ARIA insertion.
    Insertion,
    /// ARIA deletion.
    Deletion,
    /// ARIA mark.
    Mark,
    /// ARIA time.
    Time,
    /// ARIA comment.
    Comment,
    /// ARIA suggestion.
    Suggestion,
    /// ARIA subscript.
    Subscript,
    /// ARIA superscript.
    Superscript,

}

impl Role {
    fn of(number: u8) -> Option<Role> {
        ROLES.get(usize::from(number)).copied()
    }
}

/// The bits of [`Node::states`].
pub mod state {
    /// It takes the focus.
    pub const FOCUSABLE: u32 = 1;
    /// It can be pressed.
    pub const PRESSABLE: u32 = 1 << 1;
    /// It cannot be used.
    pub const DISABLED: u32 = 1 << 2;
    /// It must be filled in.
    pub const REQUIRED: u32 = 1 << 3;
    /// It cannot be changed.
    pub const READ_ONLY: u32 = 1 << 4;
    /// What is in it is wrong.
    pub const INVALID: u32 = 1 << 5;
    /// Nothing else can be used.
    pub const MODAL: u32 = 1 << 6;
    /// It is still changing.
    pub const BUSY: u32 = 1 << 7;
    /// More than one can be selected.
    pub const MULTIPLE: u32 = 1 << 8;
    /// It is on or off, and with [`CHECKED`] it is on.
    pub const CHECKABLE: u32 = 1 << 9;
    /// See [`CHECKABLE`].
    pub const CHECKED: u32 = 1 << 10;
    /// It is neither.
    pub const MIXED: u32 = 1 << 11;
    /// It can be selected, and with [`SELECTED`] it is.
    pub const SELECTABLE: u32 = 1 << 12;
    /// See [`SELECTABLE`].
    pub const SELECTED: u32 = 1 << 13;
    /// It opens and closes, and with [`EXPANDED`] it is open.
    pub const EXPANDABLE: u32 = 1 << 14;
    /// See [`EXPANDABLE`].
    pub const EXPANDED: u32 = 1 << 15;
    /// It does not scroll with the page.
    pub const FIXED: u32 = 1 << 16;
    /// It opens a menu or the like.
    pub const POPUP: u32 = 1 << 17;
    /// It is the current one of several.
    pub const CURRENT: u32 = 1 << 18;
    /// Its text or value can be replaced: [`Act::Enter`](crate::act::Act::Enter).
    pub const WRITABLE: u32 = 1 << 19;
    /// Its value goes up and down.
    pub const ADJUSTABLE: u32 = 1 << 20;
    /// Announce the region together.
    pub const ATOMIC: u32 = 1 << 21;
    /// Suppress inherited announcements.
    pub const SILENT: u32 = 1 << 22;
    /// Native field with text selection.
    pub const TEXT: u32 = 1 << 23;
}

/// Whether changes in something are said aloud.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Live {
    /// They are not.
    #[default]
    Off,
    /// When there is a pause.
    Polite,
    /// At once.
    Assertive,
}

/// Enumerated ARIA attributes. Zero means absent, other values are one-based.
pub const TOKENS: [(&str, &[&str]); 6] = [
    ("aria-current", &["page", "step", "location", "date", "time"]),
    ("aria-haspopup", &["listbox", "tree", "grid", "dialog"]),
    ("aria-invalid", &["grammar", "spelling"]),
    ("aria-sort", &["ascending", "descending", "other"]),
    ("aria-orientation", &["horizontal", "vertical"]),
    ("aria-autocomplete", &["inline", "list", "both"]),
];

/// One thing in a [`Tree`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    /// Its number, by which the browser names it. No other has the same.
    pub id: u32,
    /// The place in [`Tree::nodes`] of the one that it is in, which is before its own.
    /// The first node is in none.
    pub parent: u32,
    /// What it is.
    pub role: Role,
    /// See [`state`].
    pub states: u32,
    /// Whether changes in it are said aloud.
    pub live: Live,
    /// Of a heading or an entry of a tree, 0 if there is none.
    pub level: u8,
    /// What it is called; for text all of it.
    pub name: String,
    /// What is in it, if it is a control.
    pub value: String,
    /// More about it.
    pub hint: String,
    /// What it stands at, and the least and the most there.
    pub range: Option<[f32; 3]>,
    /// Anchor and caret in Unicode scalars, in the published value.
    pub selection: Option<[u32; 2]>,
    /// Per scalar, start x, end x, line top and height relative to the node, in CSS pixels.
    pub metrics: Vec<[f32; 4]>,
    /// One-based row, column, row span, column span (counts for a table).
    pub grid: [u16; 4],
    /// ARIA state tokens, in the order of the lists in [`TOKENS`].
    pub tokens: [u8; 6],
    /// First id referenced by active descendant, controls, details, error message
    /// and flow-to respectively. Zero is reserved for the document root.
    pub related: [u32; 5],
    /// One-based position in set and container size.
    pub set: [u16; 2],
    /// Where it is (CSS px).
    pub area: Area,
}

impl Node {
    /// Whether all these bits are set.
    pub fn is(&self, states: u32) -> bool {
        self.states & states == states
    }

    fn weight(&self) -> usize {
        self.name.len() + self.value.len() + self.hint.len()
    }
}

/// The accessibility tree of a page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    /// Everything, each after what it is in.
    pub nodes: Vec<Node>,
    /// The number of the one with the keyboard. It is one of `nodes`.
    pub focus: Option<u32>,
    /// There is more in the page.
    pub cut: bool,
}

impl Tree {
    /// Longest body.
    pub const MAX: usize = MAX_TEXT + MAX_NODES * 116 + 16 * MAX_METRICS + 64;

    /// How many of the nodes there may be, from the first on: up to one that
    /// would make it too much, or that would make it no tree.
    fn sound(&self) -> usize {
        let mut seen = HashSet::new();
        let mut levels: Vec<usize> = Vec::new();
        let mut text = 0;
        let mut metrics = 0;
        for (i, node) in self.nodes.iter().take(MAX_NODES).enumerate() {
            text += node.weight();
            let level = match levels.get(node.parent as usize) {
                _ if i == 0 => 1,
                Some(parent) => parent + 1,
                None => return i,
            };
            let long = [&node.name, &node.value, &node.hint].iter().any(|t| t.len() > MAX_LABEL);
            metrics += node.metrics.len();
            if !node.metrics.is_empty() {
                let value = if node.role == Role::Text {
                    &node.name
                } else {
                    &node.value
                };
                if metrics > MAX_METRICS
                    || node.role == Role::PasswordField
                    || node.metrics.len() != value.chars().count()
                {
                    return i;
                }
            }
            if let Some([a, b]) = node.selection {
                let text = if node.role == Role::Text { &node.name } else { &node.value };
                if node.role == Role::PasswordField || a.max(b) as usize > text.chars().count() {
                    return i;
                }
            }
            if text > MAX_TEXT || level > MAX_LEVELS || long || !seen.insert(node.id) {
                return i;
            }
            levels.push(level);
        }
        levels.len()
    }

    /// Cuts off what is too much, and a focus that is nowhere.
    pub fn trim(&mut self) {
        let sound = self.sound();
        self.cut |= sound < self.nodes.len();
        self.nodes.truncate(sound);
        let nodes = &self.nodes;
        self.focus = self.focus.filter(|f| nodes.iter().any(|n| n.id == *f));
    }

    /// Writes a tree that is [trimmed](Self::trim).
    pub(crate) fn write(&self, to: &mut Writer) {
        to.list(&self.nodes, |to, n| {
            to.u32(n.id);
            to.u32(n.parent);
            to.u8(n.role as u8);
            to.u32(n.states);
            to.u8(n.live as u8);
            to.u8(n.level);
            [&n.name, &n.value, &n.hint].iter().for_each(|t| to.text(t));
            to.option(n.range.as_ref(), |to, r| r.iter().for_each(|v| to.f32(*v)));
            to.option(n.selection, |to, [a, b]| {
                to.u32(a);
                to.u32(b);
            });
            for v in n.grid.into_iter().chain(n.set) {
                to.u16(v);
            }
            for v in n.related {
                to.u32(v);
            }
            for v in n.tokens {
                to.u8(v);
            }
            area_out(to, &n.area);
            to.list(&n.metrics, area_out);
        });
        to.option(self.focus, Writer::u32);
        to.bool(self.cut);
    }

    /// Reads one. What comes out is a tree, whatever has written it.
    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Tree, Fault> {
        let mut left = MAX_METRICS;
        let nodes = from.list(MAX_NODES, "accessibility tree", |from| {
            let text = |from: &mut Reader<'_>| from.text(MAX_LABEL, "label").map(str::to_owned);
            Ok(Node {
                id: from.u32()?,
                parent: from.u32()?,
                role: Role::of(from.u8()?).ok_or(Fault::Value("role"))?,
                states: from.u32()?,
                live: match from.u8()? {
                    0 => Live::Off,
                    1 => Live::Polite,
                    2 => Live::Assertive,
                    _ => return Err(Fault::Value("live region")),
                },
                level: from.u8()?,
                name: text(from)?,
                value: text(from)?,
                hint: text(from)?,
                range: from.option(|from| Ok([from.f32()?, from.f32()?, from.f32()?]))?,
                selection: from.option(|from| Ok([from.u32()?, from.u32()?]))?,
                grid: [from.u16()?, from.u16()?, from.u16()?, from.u16()?],
                set: [from.u16()?, from.u16()?],
                related: [from.u32()?, from.u32()?, from.u32()?, from.u32()?, from.u32()?],
                tokens: [from.u8()?, from.u8()?, from.u8()?, from.u8()?, from.u8()?, from.u8()?],
                area: area_in(from)?,
                metrics: {
                    let metrics = from.list(left.min(MAX_LABEL), "character geometry", |from| {
                        let mut coord = || from.f32().map(|x| x.clamp(-1e7, 1e7));
                        Ok([coord()?, coord()?, coord()?, coord()?.max(0.0)])
                    })?;
                    left -= metrics.len();
                    metrics
                },
            })
        })?;
        let tree = Tree { nodes, focus: from.option(Reader::u32)?, cut: from.bool()? };
        let known = tree.focus.is_none_or(|f| tree.nodes.iter().any(|n| n.id == f));
        if tree.sound() < tree.nodes.len() || !known {
            return Err(Fault::Value("accessibility tree"));
        }
        Ok(tree)
    }
}

/// What the browser wants to be done with a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touch {
    /// As if it was clicked.
    Press,
    /// It gets the keyboard.
    Focus,
    /// It is scrolled into view.
    Show,
    /// Its value goes up a step.
    More,
    /// Its value goes down a step.
    Less,
    /// Anchor and caret in Unicode scalars.
    Select(u32, u32),
}

impl Touch {
    pub(crate) fn write(self, to: &mut Writer) {
        let tag = match self {
            Self::Press => 0,
            Self::Focus => 1,
            Self::Show => 2,
            Self::More => 3,
            Self::Less => 4,
            Self::Select(a, b) => {
                to.u8(5);
                to.u32(a);
                to.u32(b);
                return;
            }
        };
        to.u8(tag);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Touch, Fault> {
        match from.u8()? {
            0 => Ok(Touch::Press),
            1 => Ok(Touch::Focus),
            2 => Ok(Touch::Show),
            3 => Ok(Touch::More),
            4 => Ok(Touch::Less),
            5 => Ok(Touch::Select(from.u32()?, from.u32()?)),
            _ => Err(Fault::Value("touch")),
        }
    }
}

/// A word in the field that the user edits.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    /// Where it begins in the text, in bytes.
    pub from: u32,
    /// And ends.
    pub to: u32,
    /// Where it is seen, in several parts if it goes over lines (CSS px).
    pub areas: Vec<Area>,
}

/// The text of the field that the user edits, and where its words are seen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Words {
    /// The text, or its start.
    pub text: String,
    /// Those that are in sight, in their order.
    pub words: Vec<Word>,
    /// They do not scroll with the page.
    pub fixed: bool,
}

impl Words {
    /// Longest body.
    pub const MAX: usize = MAX_CHECKED + MAX_WORDS * (12 + MAX_PARTS * 16) + 64;

    pub(crate) fn write(&self, to: &mut Writer) {
        let text = cut(&self.text, MAX_CHECKED);
        to.text(text);
        let fit = self.words.iter().take(MAX_WORDS).take_while(|w| w.to as usize <= text.len()).count();
        to.list(&self.words[..fit], |to, w| {
            to.u32(w.from);
            to.u32(w.to);
            to.list(&w.areas[..w.areas.len().min(MAX_PARTS)], area_out);
        });
        to.bool(self.fixed);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Words, Fault> {
        let text = from.text(MAX_CHECKED, "text of a field")?.to_owned();
        let words = from.list(MAX_WORDS, "words", |from| {
            let (start, end) = (from.u32()?, from.u32()?);
            if start >= end || text.get(start as usize..end as usize).is_none() {
                return Err(Fault::Value("word"));
            }
            Ok(Word { from: start, to: end, areas: from.list(MAX_PARTS, "parts of a word", area_in)? })
        })?;
        Ok(Words { text, words, fixed: from.bool()? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u32, parent: u32) -> Node {
        Node { id, parent, name: format!("n{id}"), ..Node::default() }
    }

    fn again(tree: &Tree) -> Result<Tree, Fault> {
        let mut to = Writer::default();
        tree.write(&mut to);
        let bytes = to.finish();
        assert!(bytes.len() <= Tree::MAX);
        let mut from = Reader::new(&bytes);
        let got = Tree::read(&mut from)?;
        from.finish()?;
        Ok(got)
    }

    #[test]
    fn character_geometry_matches_the_value_and_excludes_passwords() {
        let field = Node {
            role: Role::TextField,
            value: "ä".into(),
            metrics: vec![[8., 2., -1., 12.]],
            ..node(1, 0)
        };
        let mut tree = Tree {
            nodes: vec![field],
            ..Tree::default()
        };
        assert_eq!(again(&tree).as_ref(), Ok(&tree));
        tree.nodes[0].role = Role::PasswordField;
        assert!(again(&tree).is_err());
        tree.nodes[0].role = Role::TextField;
        tree.nodes[0].metrics.push([0.; 4]);
        assert!(again(&tree).is_err());
    }

    #[test]
    fn selection_is_in_the_value() {
        let mut tree =
            Tree { nodes: vec![Node { value: "ä🌐".into(), selection: Some([2, 1]), grid: [1, 2, 3, 4], ..node(1, 0) }], ..Tree::default() };
        assert_eq!(again(&tree).as_ref(), Ok(&tree));
        tree.nodes[0].selection = Some([3, 1]);
        assert!(again(&tree).is_err());
    }

    #[test]
    fn trees_come_through_and_nothing_else() {
        let range = Some([1.0, 0.0, 2.0]);
        let last = Node { role: Role::Application, live: Live::Assertive, range, area: [1.0, 2.0, 3.0, 4.0], states: state::CHECKED, level: 3, ..node(9, 1) };
        let tree = Tree { nodes: vec![node(1, 0), node(5, 0), last], focus: Some(9), cut: true };
        assert_eq!(again(&tree).as_ref(), Ok(&tree));
        assert_eq!(again(&Tree::default()), Ok(Tree::default()));
        let bad = |nodes: Vec<Node>, focus| again(&Tree { nodes, focus, cut: false }).is_err();
        assert!(bad(vec![node(1, 0), node(1, 0)], None), "a number twice");
        assert!(bad(vec![node(1, 0), node(2, 1)], None), "in itself");
        assert!(bad(vec![node(1, 0), node(2, 7)], None), "in nothing");
        assert!(bad(vec![node(1, 0)], Some(2)), "the focus is nowhere");
        assert!(bad((0..=MAX_LEVELS as u32).map(|i| node(i + 1, i.saturating_sub(1))).collect(), None), "too deep");
    }

    #[test]
    fn too_much_is_cut_off() {
        let mut tree = Tree { nodes: (0..MAX_NODES as u32 + 5).map(|i| node(i, 0)).collect(), focus: Some(MAX_NODES as u32 + 1), cut: false };
        tree.trim();
        assert_eq!((tree.nodes.len(), tree.focus, tree.cut), (MAX_NODES, None, true));
        assert_eq!(again(&tree).as_ref(), Ok(&tree));
        let long = |id| Node { name: "x".repeat(MAX_LABEL), ..node(id, 0) };
        let mut tree = Tree { nodes: (0..200).map(long).collect(), focus: Some(0), cut: false };
        tree.trim();
        assert_eq!((tree.nodes.len(), tree.focus, tree.cut), (MAX_TEXT / MAX_LABEL, Some(0), true));
        assert_eq!(again(&tree).as_ref(), Ok(&tree));
    }

    #[test]
    fn words_are_parts_of_the_text() {
        let word = |from, to| Word { from, to, areas: vec![[1.0; 4]; 2] };
        let send = |words: Vec<Word>| {
            let mut to = Writer::default();
            Words { text: "\u{e4}b cd".into(), words, fixed: true }.write(&mut to);
            let bytes = to.finish();
            Words::read(&mut Reader::new(&bytes))
        };
        assert_eq!(send(vec![word(0, 3), word(4, 6)]).map(|w| w.words.len()), Ok(2));
        assert!(send(vec![word(1, 3)]).is_err(), "inside of a letter");
        assert!(send(vec![word(3, 3)]).is_err(), "empty");
        // Behind the text there is nothing.
        assert_eq!(send(vec![word(4, 6), word(4, 90)]).map(|w| w.words.len()), Ok(1));
    }
}
