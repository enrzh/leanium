//! Geometry of small documents. Text sizes come from the same font context;
//! everything else is exact.

use std::cell::OnceCell;

use lean_dom::{Document, NodeId};
use lean_paint::{Command, FontContext};

use crate::boxes::{Dots, FragKind};
use crate::*;

thread_local! {
    pub(crate) static SHAPES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FONTS: OnceCell<Rc<FontContext>> = const { OnceCell::new() };
}

pub fn fonts() -> Rc<FontContext> {
    FONTS.with(|f| f.get_or_init(|| Rc::new(FontContext::new())).clone())
}

pub struct Page {
    pub doc: Document,
    pub out: LayoutResult,
}

pub struct Pictures;

thread_local! {
    /// What `NAME-WxHr.png` (only a ratio) and `NAME-WxHn.png` (nothing) lack.
    static PARTIAL: std::cell::RefCell<Vec<(ImageId, IntrinsicSize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl ImageResolver for Pictures {
    fn intrinsic_size(&self, id: ImageId) -> Option<IntrinsicSize> {
        PARTIAL.with_borrow(|p| p.iter().rfind(|p| p.0 == id).map(|p| p.1))
    }
    fn element_image(&self, doc: &Document, node: NodeId) -> Option<ResolvedImage> {
        let img = doc.tag(node) == Some(lean_dom::atoms::IMG);
        let store = lean_paint::ImageStore::new(1024);
        let id = store.add_rgba(1, 1, vec![0; 4]).ok()?;
        img.then_some(ResolvedImage {
            id,
            size: Size::new(200.0, 100.0),
        })
    }
    /// `NAME-30x20.png` is a picture of that size.
    fn url_image(&self, url: &str) -> Option<ResolvedImage> {
        let size = url.rsplit_once('-')?.1.strip_suffix(".png")?;
        let known = size.trim_end_matches(['r', 'n']);
        let (w, h) = known.split_once('x')?;
        let store = lean_paint::ImageStore::new(1024);
        let id = store.add_rgba(1, 1, vec![0; 4]).ok()?;
        let (w, h) = (w.parse::<f32>().ok()?, h.parse::<f32>().ok()?);
        let part = IntrinsicSize {
            width: (known == size).then_some(w),
            height: (known == size).then_some(h),
            ratio: (!size.ends_with('n')).then_some(w / h),
        };
        // Every store counts from one.
        PARTIAL.with_borrow_mut(|p| p.push((id, part)));
        Some(ResolvedImage {
            id,
            size: Size::new(w, h),
        })
    }
}

/// Lays out in standards mode at 800 x 600 without body margins.
pub fn page(html: &str) -> Page {
    raw(&format!(
        "<!DOCTYPE html><style>body{{margin:0;font:16px/20px sans-serif}}</style><body>{html}"
    ))
}

pub fn raw(html: &str) -> Page {
    lay_out(lean_dom::parse_html(html.as_bytes(), None))
}

/// Like [`page`], with shadow trees from `<template shadowrootmode>`.
pub fn shadow_page(html: &str) -> Page {
    lay_out(crate::random::with_shadow_trees(&format!(
        "<!DOCTYPE html><style>body{{margin:0;font:16px/20px sans-serif}}</style><body>{html}"
    )))
}

pub(crate) fn lay_out(doc: Document) -> Page {
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
    let size = Size::new(800.0, 600.0);
    let out = layout_document(&doc, &styles, &fonts(), &Pictures, size);
    Page { doc, out }
}

impl Page {
    fn node(&self, id: &str) -> NodeId {
        let named = |n: &NodeId| self.doc.attr(*n, lean_dom::atoms::ID) == Some(id);
        let mut trees = vec![self.doc.root()];
        while let Some(tree) = trees.pop() {
            if let Some(n) = self.doc.descendants(tree).find(named) {
                return n;
            }
            trees.extend(
                self.doc
                    .descendants(tree)
                    .filter_map(|n| self.doc.shadow_root(n)),
            );
        }
        panic!("no element {id}")
    }
    pub fn rect(&self, id: &str) -> Rect {
        self.out
            .node_rect(self.node(id))
            .unwrap_or_else(|| panic!("no box for {id}"))
    }
    /// x, y, width, height
    #[track_caller]
    fn at(&self, id: &str, want: [f32; 4]) {
        let r = self.rect(id);
        let got = [r.x, r.y, r.width, r.height];
        let same = got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 0.06);
        assert!(same, "{id}: got {got:?}, want {want:?}");
    }
    /// Text of each line in document order.
    fn lines(&self) -> Vec<String> {
        let t = &self.out.tree;
        let text = |l: &boxes::Line| {
            t.frags[l.frag_start as usize..l.frag_end as usize]
                .iter()
                .filter(|f| f.kind == FragKind::Text)
                .map(|f| &t.text[f.a as usize..(f.a + f.b) as usize])
                .collect()
        };
        t.lines.iter().map(text).collect()
    }
    pub fn paint(&self) -> DisplayList {
        let s = self.out.content_size();
        self.out
            .display_list(&fonts(), Rect::new(0.0, 0.0, s.width, s.height))
    }
    /// Colors of plain rectangles in painting order.
    fn fills(&self) -> Vec<(u8, u8, u8)> {
        let list = self.paint();
        let fill = |c: &Command| match c {
            Command::FillRect(_, color) => Some((color.r, color.g, color.b)),
            _ => None,
        };
        list.commands().iter().filter_map(fill).collect()
    }
}

fn width(text: &str) -> f32 {
    let p = page(&format!("<span id=a>{text}</span>"));
    p.rect("a").width
}

const RED: (u8, u8, u8) = (255, 0, 0);
const LIME: (u8, u8, u8) = (0, 255, 0);
const BLUE: (u8, u8, u8) = (0, 0, 255);

// ----- blocks -----

#[test]
fn block_widths_and_box_sizing() {
    let p = page(
        "<div id=a style='margin:0 10px;padding:0 5px;border:1px solid'>
           <div id=b style='height:10px'></div></div>
         <div id=c style='width:200px;padding:10px;height:30px'></div>
         <div id=d style='width:200px;padding:10px;height:30px;box-sizing:border-box'></div>
         <div id=e style='width:50%;min-width:500px;height:25%'></div>
         <div id=f style='width:90%;max-width:300px'></div>
         <div id=g style='width:calc(100% - 60px)'></div>",
    );
    p.at("a", [10.0, 0.0, 780.0, 12.0]);
    p.at("b", [16.0, 1.0, 768.0, 10.0]);
    p.at("c", [0.0, 12.0, 220.0, 50.0]);
    p.at("d", [0.0, 62.0, 200.0, 30.0]);
    p.at("e", [0.0, 92.0, 500.0, 0.0]);
    p.at("f", [0.0, 92.0, 300.0, 0.0]);
    p.at("g", [0.0, 92.0, 740.0, 0.0]);
}

#[test]
fn auto_margins_and_legacy_alignment() {
    let p = page(
        "<div id=a style='width:200px;margin:0 auto'></div>
         <div id=b style='width:200px;margin-left:auto'></div>
         <center><div id=c style='width:100px'></div><table id=t cellspacing=0 cellpadding=0><td width=60></table></center>
         <div align=right><div id=d style='width:100px'></div></div>
         <div style='text-align:center'><div id=e style='width:100px'></div></div>
         <div dir=rtl><div id=f style='width:100px'></div></div>",
    );
    p.at("a", [300.0, 0.0, 200.0, 0.0]);
    p.at("b", [600.0, 0.0, 200.0, 0.0]);
    p.at("c", [350.0, 0.0, 100.0, 0.0]);
    p.at("t", [370.0, 0.0, 60.0, 0.0]);
    p.at("d", [700.0, 0.0, 100.0, 0.0]);
    p.at("e", [0.0, 0.0, 100.0, 0.0]);
    p.at("f", [700.0, 0.0, 100.0, 0.0]);
}

#[test]
fn margins_collapse() {
    // Siblings: the larger one counts; negative ones are added.
    let p = page(
        "<div style='height:10px;margin-bottom:20px'></div><div id=a style='height:10px;margin-top:30px;margin-bottom:20px'></div>
         <div id=b style='height:10px;margin-top:-5px'></div>",
    );
    p.at("a", [0.0, 40.0, 800.0, 10.0]);
    p.at("b", [0.0, 65.0, 800.0, 10.0]);
    // Parent and first child; stopped by padding.
    let p = page(
        "<div id=a style='margin-top:10px'><div id=b style='margin-top:25px;height:5px'></div></div>
         <div id=c style='padding-top:1px'><div id=d style='margin-top:25px;height:5px'></div></div>",
    );
    p.at("a", [0.0, 25.0, 800.0, 5.0]);
    p.at("b", [0.0, 25.0, 800.0, 5.0]);
    p.at("c", [0.0, 30.0, 800.0, 31.0]);
    p.at("d", [0.0, 56.0, 800.0, 5.0]);
    // Parent and last child, through an empty box.
    let p = page(
        "<div id=a><div style='height:5px;margin-bottom:12px'></div><div id=e style='margin:30px 0'></div></div>
         <div id=b style='height:5px;margin-top:8px'></div>",
    );
    p.at("a", [0.0, 0.0, 800.0, 5.0]);
    p.at("b", [0.0, 35.0, 800.0, 5.0]);
    p.at("e", [0.0, 35.0, 800.0, 0.0]);
    // A new formatting context keeps margins inside.
    let p = page(
        "<div id=a style='overflow:hidden'><div style='margin:10px 0;height:5px'></div></div>",
    );
    p.at("a", [0.0, 0.0, 800.0, 25.0]);
}

#[test]
fn heights() {
    let p = page(
        "<div style='height:200px'><div id=a style='height:50%'></div></div>
         <div id=b style='min-height:40px'><div style='height:10px;margin-bottom:9px'></div></div>
         <div id=c style='max-height:15px'><div id=d style='height:60px'></div></div>
         <div id=e style='height:10px'></div>
         <div id=f style='width:160px;aspect-ratio:16/9'></div>",
    );
    p.at("a", [0.0, 0.0, 800.0, 100.0]);
    p.at("b", [0.0, 200.0, 800.0, 40.0]);
    p.at("c", [0.0, 240.0, 800.0, 15.0]);
    p.at("d", [0.0, 240.0, 800.0, 60.0]);
    p.at("e", [0.0, 255.0, 800.0, 10.0]);
    p.at("f", [0.0, 265.0, 160.0, 90.0]);
}

#[test]
fn display_none_and_contents() {
    let p = page(
        "<div id=n style='display:none'>x</div>
         <div style='display:contents;padding:50px'><div id=a style='height:10px'></div></div>",
    );
    assert!(p.out.node_rect(p.node("n")).is_none());
    p.at("a", [0.0, 0.0, 800.0, 10.0]);
}

#[test]
fn block_inside_inline_splits_it() {
    let p = page("<span id=s>one<div id=d style='height:30px'></div>two</span>");
    p.at("d", [0.0, 20.0, 800.0, 30.0]);
    assert_eq!(p.lines(), ["one", "two"]);
    assert_eq!(p.out.content_size().height, 600.0);
}

#[test]
fn inline_elements_reach_around_their_blocks() {
    let html = "<div style='padding:0 5px'><span id=a>one<div style='height:30px;width:9px'></div>two</span>\
        <span id=b><i><div style='height:10px'></div></i></span><span id=c>x</span></div>";
    let p = page(html);
    let styles = lean_style::compute_styles(&p.doc, &lean_style::StyleContext::new(800.0, 600.0));
    let rect = |id| {
        let r = p
            .out
            .element_rect(
                &p.doc,
                &styles,
                &fonts(),
                p.node(id),
                &mut BoxIndex::default(),
            )
            .unwrap();
        [r.x, r.y, r.width, r.height]
    };
    // Text is 18px high in lines of 20px.
    assert_eq!(rect("a"), [5.0, 1.0, 790.0, 68.0]);
    assert_eq!(rect("b"), [5.0, 70.0, 790.0, 10.0]);
    let c = p.rect("c");
    assert_eq!(rect("c"), [c.x, c.y, c.width, c.height]);
}

#[test]
fn content_size_covers_overflow() {
    let p = page("<div style='width:1000px;height:700px'></div><p style='margin:0 0 50px'>x</p>");
    assert_eq!(p.out.content_size(), Size::new(1000.0, 770.0));
    let p =
        page("<div style='position:absolute;left:900px;top:900px;width:10px;height:10px'></div>");
    assert_eq!(p.out.content_size(), Size::new(910.0, 910.0));
    let p = page("<div style='overflow:hidden;width:50px;height:50px'><div style='width:2000px;height:2000px'></div></div>");
    assert_eq!(p.out.content_size(), Size::new(800.0, 600.0));
}

// ----- inline -----

#[test]
fn lines_break_at_words() {
    let w = width("aaa bbb");
    let p = page(&format!(
        "<p style='margin:0;width:{}px' id=a>aaa bbb ccc ddd eee</p>",
        w + 1.0
    ));
    assert_eq!(p.lines(), ["aaa bbb", "ccc ddd", "eee"]);
    p.at("a", [0.0, 0.0, w + 1.0, 60.0]);
    let p = page("<div style='width:1px'>a b<br>c&nbsp;d e-f</div>");
    assert_eq!(p.lines(), ["a", "b", "c\u{a0}d", "e-", "f"]);
}

#[test]
fn ascii_slashes_do_not_split_words() {
    let lines = |text: &str, fit: &str| {
        let w = width(fit) + 1.0;
        page(&format!("<div style='width:{w}px'>{text}</div>")).lines()
    };
    let text = "npx skills add htmlstreamofficial/preline";
    assert_eq!(
        lines(text, "npx skills add htmlstreamofficial/"),
        ["npx skills add", "htmlstreamofficial/preline"]
    );
    assert_eq!(lines("abc/def", "abc/"), ["abc/def"]);
    assert_eq!(lines("a b//ccc", "a b//"), ["a", "b//ccc"]);
    assert_eq!(lines("1/2", "1/"), ["1/2"]);
}

#[test]
fn atomic_inlines_wrap_on_either_side() {
    let w = width("aaaa bbbb\u{a0}") + 1.0;
    for atom in [
        "<span style='display:inline-block;width:24px;height:10px'></span>",
        "<img width=24 height=10>",
        "<svg width='24' height='10'></svg>",
    ] {
        for gap in ["", " ", "\u{a0}"] {
            let p = page(&format!(
                "<div style='width:{w}px'>aaaa <span>bbbb</span>{gap}{atom}</div>"
            ));
            let first = if gap == "\u{a0}" {
                "aaaa bbbb\u{a0}"
            } else {
                "aaaa bbbb"
            };
            assert_eq!(p.lines(), [first, ""], "{gap:?} {atom}");
        }
        let p = page(&format!("<div style='width:1px'>a{atom}b</div>"));
        assert_eq!(p.lines(), ["a", "", "b"], "{atom}");
        let p = page(&format!(
            "<div style='width:1px;white-space:nowrap'>a{atom}b</div>"
        ));
        assert_eq!(p.lines(), ["ab"], "{atom}");
    }
}

#[test]
fn white_space_modes() {
    let p = page("<div>  a \n  b  </div>");
    assert_eq!(p.lines(), ["a b"]);
    let p = page("<pre style='margin:0;width:1px'>a  b\n c</pre>");
    assert_eq!(p.lines(), ["a  b", " c"]);
    let p = page("<div style='white-space:nowrap;width:1px'>a  b c</div>");
    assert_eq!(p.lines(), ["a b c"]);
    let p = page("<div style='white-space:pre-line;width:500px'>a   b\nc</div>");
    assert_eq!(p.lines(), ["a b", "c"]);
    let p = page("<div style='white-space:pre-wrap;width:1px'>a b\n\nc</div>");
    assert_eq!(p.lines().len(), 4);
    // Collapsing works across elements.
    let p = page("a <b> b</b> <i>c</i>");
    assert_eq!(p.lines(), ["a b c"]);
}

#[test]
fn long_words() {
    let w = width("mmm");
    let style = |s: &str| {
        page(&format!(
            "<div style='width:{}px;{s}'>mmmmm xx</div>",
            w + 1.0
        ))
    };
    assert_eq!(style("").lines(), ["mmmmm", "xx"]);
    assert_eq!(style("overflow-wrap:anywhere").lines()[0], "mmm");
    assert_eq!(style("overflow-wrap:break-word").lines()[0], "mmm");
    assert_eq!(style("word-break:break-all").lines()[0], "mmm");
}

/// Where `word-break`, `line-break` and `overflow-wrap` allow breaks.
#[test]
fn breaks_between_letters() {
    let lines = |style: &str, text: &str| {
        page(&format!(
            "<div style='width:min-content;{style}'>{text}</div>"
        ))
        .lines()
    };
    let one = |style: &str, text: &str| lines(&format!("width:1px;{style}"), text).join("|");
    assert_eq!(one("word-break:break-all", "a/b"), "a/|b");
    assert_eq!(one("overflow-wrap:anywhere", "a/b"), "a|/|b");
    assert_eq!(one("white-space:nowrap", "a?b-c"), "a?b-c");
    assert_eq!(
        one("word-break:break-all", "ab(c, d\u{A0}e"),
        "a|b|(c,|d\u{A0}e"
    );
    assert_eq!(one("line-break:anywhere", "a(b"), "a|(|b");
    assert_eq!(one("word-break:keep-all", "東京へ、行く"), "東京へ、|行く");
    assert_eq!(one("line-break:strict", "東ョ京"), "東ョ|京");
    assert_eq!(one("line-break:normal", "東ョ京"), "東|ョ|京");
    assert_eq!(one("line-break:loose", "東々京"), "東|々|京");
    assert_eq!(one("line-break:normal", "東々京"), "東々|京");
    // Only the element inside can be broken, and it makes the minimum smaller.
    let some = "aaaa<span style='overflow-wrap:anywhere'>bb</span>";
    assert_eq!(lines("", some), ["aaaab", "b"]);
}

/// Spaces at the end of lines, and those from line ends in the source.
#[test]
fn spaces_that_hang_or_vanish() {
    let w = width("ab");
    let right = |text: &str| {
        let p = page(&format!(
            "<div style='width:{}px;text-align:right;white-space:pre-wrap'>{text}</div>",
            w * 2.0
        ));
        p.out.tree.frags[0].x
    };
    // They count at the end of a paragraph but not where a line is broken.
    assert!((right("ab   abab") - w).abs() < 0.1);
    assert!((right("ab abab") - w).abs() < 0.1);
    assert!((right("ab ") - (w - (width("a b") - width("ab")))).abs() < 0.2);
    let p = page("<div id=a style='width:max-content'>東京\n京都 a\nb 東\nb\u{3000}</div>");
    assert_eq!(p.lines(), ["東京京都 a b 東 b\u{3000}"]);
    assert!((p.rect("a").width - width("東京京都 a b 東 b")).abs() < 0.1);
}

/// Tabs end at stops from the edge of the block, wherever they begin.
#[test]
fn tab_stops() {
    let at = |style: &str, text: &str| {
        let html = format!("<pre style='margin:0;{style}'>{text}<b id=a>x</b></pre>");
        page(&html).rect("a").x
    };
    assert_eq!(at("tab-size:30px", "\t"), 30.0);
    assert_eq!(at("tab-size:30px;text-indent:10px", "\t"), 30.0);
    assert_eq!(at("tab-size:30px;letter-spacing:3px", "\t\t"), 60.0);
    // Too close to the next one.
    assert_eq!(at("tab-size:30px;text-indent:29px", "\t"), 60.0);
}

/// `text-box-trim` on a block, through blocks inside, and on inline boxes.
#[test]
fn lines_that_end_at_their_letters() {
    let sheet = "<style>div{font:20px/60px sans-serif}</style>";
    let plain = page(&format!("{sheet}<div><span id=a>x</span></div>")).rect("a");
    let p = page(&format!(
        "{sheet}<div id=o style='text-box:text'><div id=i><span id=a>x</span></div></div><p id=n>"
    ));
    let h = plain.height;
    for id in ["o", "i", "a"] {
        assert_eq!([p.rect(id).y, p.rect(id).height], [0.0, h], "{id}");
    }
    let p = page(&format!(
        "{sheet}<div id=o style='text-box:trim-end cap alphabetic'>x<br><span id=a>x</span></div>"
    ));
    let end = p.rect("a").bottom();
    assert!(p.rect("o").height < end && p.rect("o").height > end - h / 2.0);
    let p = page(&format!(
        "{sheet}<div><span id=a style='text-box:ex alphabetic'>x</span></div>"
    ));
    let r = p.rect("a");
    assert!(r.y > plain.y && r.height < h * 0.6 && r.bottom() < plain.bottom());
    // Not through borders and padding.
    for inside in [
        "<div style='padding:1px'><span id=a>x</span></div>",
        "<div style='border:1px solid'><span id=a>x</span></div>",
    ] {
        let p = page(&format!(
            "{sheet}<div id=o style='text-box:text'>{inside}</div>"
        ));
        assert!(
            p.rect("o").height >= 60.0,
            "{inside}: {}",
            p.rect("o").height
        );
    }
}

#[test]
fn text_alignment() {
    let p = page(
        "<div style='text-align:center;width:300px'><i id=a style='display:inline-block;width:100px;height:9px'></i></div>
         <div style='text-align:right;width:300px'><i id=b style='display:inline-block;width:100px;height:9px'></i></div>
         <div style='text-indent:50px;width:300px'><i id=c style='display:inline-block;width:100px;height:9px'></i></div>",
    );
    assert_eq!(
        [p.rect("a").x, p.rect("b").x, p.rect("c").x],
        [100.0, 200.0, 50.0]
    );
    // The last line by itself, and lines from right to left.
    let last = |style: &str| {
        let html = format!("<div style='width:300px;{style}'><i id=a>aa</i> <i id=b>bb</i></div>");
        let p = page(&html);
        [p.rect("a").x, p.rect("b").right()]
    };
    assert_eq!(last("text-align-last:justify"), [0.0, 300.0]);
    assert_eq!(last("text-align:justify-all"), [0.0, 300.0]);
    assert_eq!(last("text-align-last:end;text-align:center")[1], 300.0);
    let p = page(&format!(
        "<div style='direction:rtl;text-align:justify;width:{}px'>\u{5D0}\u{5D1} \u{5D0} \u{5D1}</div>",
        width("\u{5D0}\u{5D1} \u{5D0}") + 9.0
    ));
    assert!(p.out.tree.frags[0].h > 8.0 && p.out.tree.frags[0].x.abs() < 0.1);
    // Justified lines reach the edge, the last one does not.
    let w = width("aa bb") + 13.0;
    let p = page(&format!(
        "<div style='text-align:justify;width:{w}px'>aa bb cc<span id=z> dd</span></div>"
    ));
    let f: Vec<_> = p
        .out
        .tree
        .frags
        .iter()
        .filter(|f| f.kind == FragKind::Text)
        .collect();
    assert!((f[0].x + f[0].w - w).abs() < 0.1, "{f:?}");
    assert!(f[0].h > 12.0);
    assert_eq!(f[1].h, 0.0);
}

/// Chinese has no spaces to spread: every character gets a share.
#[test]
fn justified_chinese() {
    let html = |mode: &str| {
        format!(
            "<div style='font:20px sans-serif;text-align:justify;{mode}'>\
             中文字很多很多ab中文字很多很多很多</div>"
        )
    };
    for mode in ["width:110px", "writing-mode:vertical-rl;height:110px"] {
        let p = page(&html(mode));
        let f: Vec<_> = p.out.tree.frags.iter().collect();
        let f: Vec<_> = f.iter().filter(|f| f.kind == FragKind::Text).collect();
        // Five of 20 px and four places between them.
        assert!((f[0].h - 2.5).abs() < 0.01, "{f:?}");
        assert!((f[0].w - 110.0).abs() < 0.01, "{f:?}");
        assert_eq!(f.last().unwrap().h, 0.0);
    }
    // The last glyph is painted where the line ends.
    let p = page(&html("width:110px"));
    let list = p.paint();
    let glyphs = list.glyphs(&list.text_runs()[0]);
    let first: Vec<_> = glyphs.iter().map(|g| g.x).collect();
    assert_eq!(first, [0.0, 22.5, 45.0, 67.5, 90.0]);
}

/// `text-underline-position: under` puts the line below the letters.
#[test]
fn underlines_below() {
    let lines = |css: &str| {
        let list = page(&format!("<u style='font:20px sans-serif;{css}'>agy</u>")).paint();
        let all = list.text_runs().iter();
        let all = all.filter_map(|r| Some((r.origin.y, list.decoration(r)?)));
        let all = all.filter(|(_, d)| d.lines != lean_paint::DecorationLines::NONE);
        // Without an offset the font says where the line is: close to 2 px.
        all.map(|(y, d)| y + d.offset.unwrap_or(2.0))
            .collect::<Vec<_>>()
    };
    let (usual, under) = (lines(""), lines("text-underline-position:under"));
    assert_eq!((usual.len(), under.len()), (1, 1));
    assert!(under[0] > usual[0] + 1.0, "{usual:?} {under:?}");
    assert_eq!(lines("text-underline-position:left"), usual);
}

#[test]
fn line_height_and_vertical_align() {
    let p = page(
        "<div id=a style='line-height:30px'>x</div><div id=b style='line-height:2'>x</div>
         <div id=c>x<i id=i style='display:inline-block;width:10px;height:50px'></i></div>
         <div id=d>x<i id=j style='display:inline-block;width:10px;height:50px;vertical-align:top'></i></div>",
    );
    assert_eq!([p.rect("a").height, p.rect("b").height], [30.0, 32.0]);
    // On the baseline: the line's part below the baseline is added.
    let c = p.rect("c");
    assert!(c.height > 50.0 && c.height < 60.0, "{c:?}");
    assert_eq!(p.rect("i").y, c.y);
    p.at("d", [0.0, c.bottom(), 800.0, 50.0]);
    p.at("j", [p.rect("j").x, c.bottom(), 10.0, 50.0]);
}

#[test]
fn inline_boxes_have_edges() {
    let w = width("ab");
    let p = page("x<span id=a style='margin:0 7px;padding:3px 5px;border:1px solid'>ab</span>y");
    let r = p.rect("a");
    assert!((r.width - w - 12.0).abs() < 0.06, "{r:?}");
    assert!((r.x - width("x") - 7.0).abs() < 0.06);
    assert_eq!(p.rect("a").height, p.rect("a").height.round());
}

#[test]
fn inline_block_baseline_and_shrink_to_fit() {
    let p = page("<div id=l><span id=a style='display:inline-block;padding:4px'>ab</span></div>");
    assert!((p.rect("a").width - width("ab") - 8.0).abs() < 0.06);
    assert_eq!(p.rect("a").height, 28.0);
    assert_eq!(p.rect("l").height, 28.0);
}

#[test]
fn bidi_order() {
    let p = page("<div>abc \u{5d0}\u{5d1} \u{5d2} def</div><div dir=rtl id=r>\u{5d0} abc</div>");
    let f: Vec<_> = p
        .out
        .tree
        .frags
        .iter()
        .filter(|f| f.kind == FragKind::Text)
        .collect();
    assert!(f.len() >= 5);
    assert!(f[0].x < f[1].x && f[1].x < f[2].x);
    assert!(f[1].rtl && !f[2].rtl);
    // Right to left: the Hebrew letter comes last and touches the right edge.
    let r: Vec<_> = f.iter().filter(|f| f.y > 20.0 || f.x > 400.0).collect();
    let right = r.iter().map(|f| f.x + f.w).fold(0.0, f32::max);
    assert!((right - 800.0).abs() < 0.1, "{r:?}");
}

#[test]
fn ellipsis_and_clamp() {
    // A line that would have gone on is as wide as the others.
    let p = page("<div style='width:100px;line-clamp:1;text-align:justify'>a b cccccccccccccccccccccccccc</div>");
    let f = p
        .out
        .tree
        .frags
        .iter()
        .rev()
        .find(|f| f.ellipsis != Dots::No)
        .unwrap();
    assert!(f.x + f.w > 60.0, "{f:?}");
    let p = page("<div style='width:60px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis'>a long line of text</div>");
    let f = p.out.tree.frags[0];
    assert!(f.ellipsis == Dots::Right && f.w < 60.0);
    let p = page("<div id=a style='width:60px;overflow:hidden;display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2'>one two three four five six seven</div>");
    p.at("a", [0.0, 0.0, 60.0, 40.0]);
    assert_eq!(p.lines().len(), 2);
}

#[test]
fn an_ellipsis_leaves_what_is_first_in_a_line() {
    let first = |style: &str, inside: &str| {
        let p = page(&format!(
            "<div style='font:100px serif;width:30px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis;{style}'>{inside}</div>"
        ));
        let tree = &p.out.tree;
        let shown = tree
            .frags
            .iter()
            .filter(|f| f.kind == FragKind::Text && f.w > 0.0);
        let shown: Vec<_> = shown.map(|f| (f.x, f.w)).collect();
        let dots = tree
            .frags
            .iter()
            .find(|f| f.ellipsis != Dots::No)
            .map(|f| f.x + f.w);
        (shown, dots.unwrap())
    };
    let (one, dots) = first("", "<b>Wab</b>");
    assert!(one.len() == 1 && one[0].0 == 0.0 && (60.0..130.0).contains(&one[0].1));
    assert_eq!(dots, one[0].1);
    let (one, _) = first("direction:rtl", "<b>\u{5E9}\u{5DC}\u{5D5}\u{5DD}</b>");
    assert!(one.len() == 1 && one[0].1 > 30.0, "{one:?}");
    assert!((one[0].0 + one[0].1 - 30.0).abs() < 0.1, "{one:?}");
    let (none, dots) = first("", "<i style='display:inline-block;width:50px'></i>text");
    assert_eq!((none.len(), dots), (0, 50.0));
}

/// The letters that fit exactly stay, a letter of several characters stays or
/// goes as one, and the string for the rest has no lines of its own.
#[test]
fn an_ellipsis_comes_between_whole_letters() {
    // The first line, and what stands for the rest.
    let cut = |style: &str, inside: &str| {
        let p = page(&format!(
            "<div style='font:20px Menlo,monospace;overflow:hidden;white-space:nowrap;{style}'>{inside}</div>"
        ));
        let dots = p.out.tree.dots.values().next().map(|d| d.to_string());
        (p.lines()[0].clone(), dots)
    };
    let one = {
        let p = page("<span id=a style='font:20px Menlo,monospace'>aaaaaaaaaa</span>");
        p.rect("a").width / 10.0
    };
    // Room for five letters and one more, to the hundredth.
    for more in [0.0, 0.01] {
        let room = one * 6.0 + more;
        let style = format!("width:{room}px;text-overflow:\".\"");
        assert_eq!(cut(&style, "abcdefghij").0, "abcde", "{more}");
    }
    // `e` and what is on it, though both alone have a width of their own.
    let letters = "e\u{301}\u{308}".repeat(20);
    let (line, _) = cut(
        &format!("width:{}px;text-overflow:ellipsis", one * 6.5),
        &letters,
    );
    assert!(!line.is_empty() && line.len() % 5 == 0, "{line:?}");
    for (text, want) in [
        ("Hi\\A Hi", "Hi Hi"),
        ("Hi\\A \\2028\\2029Hi", "Hi Hi"),
        ("Hi \\D  \\9 Hi", "Hi Hi"),
        ("Hi Hi", "Hi Hi"),
        ("\u{4f60}\\A \u{597d}", "\u{4f60}\u{597d}"),
        ("\u{4f60} \\9 \u{597d}", "\u{4f60} \u{597d}"),
        ("\u{4f60}\\A x", "\u{4f60} x"),
    ] {
        let style = format!("width:{}px;text-overflow:\"{text}\"", one * 8.5);
        let (line, dots) = cut(&style, "abcdefghij");
        assert_eq!(dots.as_deref(), Some(want), "{text}");
        assert!(!text.is_ascii() || line == "abc", "{text}: {line}");
    }
}

/// Where the text of the last line ends for each kind of line limit: the old
/// one cuts between letters as other browsers do, the new one at the last
/// opportunity (CSS Overflow 4 section 5.2 and its tests).
#[test]
fn the_last_line_makes_room() {
    let old =
        "display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden";
    // The last line, the side of the ellipsis, and whether it is inside.
    let last = |style: &str, inside: &str| {
        let p = page(&format!(
            "<div id=a style='width:300px;font:16px Helvetica;{style}'>{inside}</div>"
        ));
        let f = *p
            .out
            .tree
            .frags
            .iter()
            .rev()
            .find(|f| f.kind == FragKind::Text)
            .unwrap();
        assert!(f.x >= 0.0 && f.x + f.w <= 300.5, "{style}: {f:?}");
        (p.lines().last().unwrap().trim_end().to_owned(), f)
    };
    let words = "The quick brown fox jumps over the lazy dog and the five wizards box and packed all my jugs with liquor";
    let part = |line: &str| {
        let after = words.split(line).nth(1).unwrap();
        after.starts_with(|c: char| c.is_alphabetic())
    };
    for more in [
        "",
        ";text-overflow:clip",
        ";text-align:center",
        ";text-align:justify",
    ] {
        let (line, f) = last(&format!("{old}{more}"), words);
        assert!(part(&line) && f.ellipsis == Dots::Right, "{more}: {line}");
    }
    let (line, f) = last("line-clamp:2", words);
    assert!(!part(&line) && f.ellipsis == Dots::Right, "{line}");
    // Without anything in its place all of the line stays.
    let (line, _) = last(&format!("{old};block-ellipsis:no-ellipsis"), words);
    assert!(line.ends_with("packed"), "{line}");
    // A text of its own takes more room.
    let (short, _) = last(
        &format!("{old};block-ellipsis:&quot; and more&quot;"),
        words,
    );
    assert!(
        line.starts_with(&short) && short.len() + 3 < line.len(),
        "{short}"
    );
    // One long word, on the only line.
    let word = "Donaudampfschifffahrtsgesellschaftskapit\u{e4}n ist da";
    let (line, f) = last(&format!("{old};-webkit-line-clamp:1"), word);
    assert!(
        word.starts_with(&line) && line.len() < 40 && f.ellipsis == Dots::Right,
        "{line}"
    );
    // From right to left the ellipsis is on the left, whatever the letters.
    let hebrew = "\u{5d4}\u{5e9}\u{5d5}\u{5e2}\u{5dc} ".repeat(30);
    for text in [words, &hebrew] {
        for style in [old, "line-clamp:2"] {
            let (_, f) = last(&format!("{style};direction:rtl"), text);
            assert!(
                f.ellipsis == Dots::Left && f.x > 5.0 && f.x + f.w > 299.0,
                "{f:?}"
            );
        }
    }
    let one = "white-space:nowrap;overflow:hidden;text-overflow:ellipsis;direction:rtl";
    let (_, f) = last(one, &hebrew);
    assert!(
        f.ellipsis == Dots::Left && f.x > 5.0 && f.x + f.w > 299.0,
        "{f:?}"
    );
    // After a box, not under it.
    let boxes = "x <i style='display:inline-block;width:200px;height:9px'></i> <i style='display:inline-block;width:90px;height:9px'></i>";
    let (_, f) = last("line-clamp:1", boxes);
    assert!(
        f.ellipsis == Dots::Right && f.b == 0 && f.x > 200.0,
        "{f:?}"
    );
}

/// `line-clamp` counts lines in all blocks of a flow, and what comes later is
/// nowhere.
#[test]
fn blocks_with_some_of_their_lines() {
    let sheet = "<style>p{margin:0 0 10px}div{line-height:20px}</style>";
    let clamp = |style: &str, inside: &str| {
        page(&format!("{sheet}<div id=a style='{style}'>{inside}</div>"))
    };
    let some = "<p id=p>one<br>two</p><p id=q>three<br>four</p><p id=r>five</p>";
    let p = clamp("line-clamp:3", some);
    p.at("a", [0.0, 0.0, 800.0, 80.0]);
    assert_eq!(p.lines(), ["one", "two", "three"]);
    assert!(
        p.out
            .tree
            .frags
            .iter()
            .filter(|f| f.ellipsis != Dots::No)
            .count()
            == 1
    );
    assert_eq!(p.rect("r").height, 0.0);
    // Enough for all.
    let p = clamp("line-clamp:5", some);
    assert_eq!(p.lines().len(), 5);
    assert!(!p.out.tree.frags.iter().any(|f| f.ellipsis != Dots::No));
    // As many as fit, with the edges below.
    let p = clamp("max-height:75px;padding-bottom:5px;line-clamp:auto", some);
    assert_eq!(p.lines(), ["one", "two"]);
    // A number alone does not look at the height.
    let p = clamp("max-height:70px;line-clamp:3", some);
    assert_eq!(p.lines(), ["one", "two", "three"]);
    let p = clamp("max-height:70px;line-clamp:auto 3", some);
    assert_eq!(p.lines(), ["one", "two"]);
    // Not in blocks that keep their content together.
    let inner = "<section style='overflow:hidden'>x<br>y</section>one<br>two<br>three";
    let p = clamp("line-clamp:2", inner);
    assert_eq!(p.lines(), ["x", "y", "one", "two"]);
    // The text on the last line ends where a line can.
    let w = width("aaa bbb") + width("\u{2026}") + 1.0;
    let p = clamp(&format!("width:{w}px;line-clamp:1"), "aaa bbb ccc");
    assert_eq!(p.lines(), ["aaa bbb"]);
    let p = clamp(
        &format!("width:{w}px;line-clamp:1 &quot;\u{2026}\u{2026}&quot;"),
        "aaa bbb ccc",
    );
    assert!(p.lines()[0].starts_with("aaa") && !p.lines()[0].contains("bbb"));
    // Positioned boxes after it show if what holds them does.
    let i = "<i id=i style='position:absolute;width:9px;height:9px'></i>";
    let after = |rest: &str| {
        clamp("line-clamp:1", &format!("one<br>{rest}"))
            .rect("i")
            .width
    };
    assert_eq!(after(&format!("{i}two")), 9.0);
    assert_eq!(after(&format!("<p>two{i}</p>")), 9.0);
    assert_eq!(
        after(&format!("<p style='position:relative'>two{i}</p>")),
        0.0
    );
    // Floats before it do not make it higher, and end with it.
    let float = "<i id=f style='float:left;width:9px;height:200px;background:red'></i>";
    let p = clamp("line-clamp:2", &format!("{float}one<br>two<br>three"));
    let (box_, f) = (p.rect("a"), p.rect("f"));
    assert!(box_.height < 100.0 && f.height == 200.0);
    let ends = |c: &Command| match c {
        Command::PushClipRect(r) => (r.bottom() - box_.bottom()).abs() < 0.1,
        _ => false,
    };
    assert_eq!(p.paint().commands().iter().filter(|c| ends(c)).count(), 1);
}

#[test]
fn text_transform_and_generated_content() {
    let p = raw(
        "<!DOCTYPE html><style>#a::before{content:'<' counter(n) '>';counter-increment:n} #a::after{content:'!'}</style>
         <body><div id=a style='text-transform:uppercase'>stra\u{df}e</div>",
    );
    assert_eq!(p.lines(), ["<1>STRASSE!"]);
}

#[test]
fn text_that_is_hidden_from_others() {
    let p = raw(
        "<!DOCTYPE html><style>div{-webkit-text-security:disc;text-transform:uppercase}</style>
         <body><div>stra\u{df}e  1</div><div style='white-space:pre;-webkit-text-security:square'>a b</div>
         <div><b style='-webkit-text-security:none'>x</b><i style='-webkit-text-security:circle'>y</i></div>",
    );
    let dots = "\u{2022}".repeat(6) + " \u{2022}";
    assert_eq!(p.lines(), [dots.as_str(), "\u{25A0}\u{25A0}\u{25A0}", "X\u{25E6}"]);
}

// ----- floats -----

#[test]
fn floats_and_clear() {
    let p = page(
        "<div id=a style='float:left;width:100px;height:50px'></div>
         <div id=b style='float:right;width:100px;height:30px'></div>
         <div id=c style='float:left;width:650px;height:10px'></div>
         <div id=t style='clear:both'>x</div>",
    );
    p.at("a", [0.0, 0.0, 100.0, 50.0]);
    p.at("b", [700.0, 0.0, 100.0, 30.0]);
    p.at("c", [100.0, 30.0, 650.0, 10.0]);
    p.at("t", [0.0, 50.0, 800.0, 20.0]);
}

#[test]
fn text_runs_around_floats() {
    let p = page(
        "<div style='width:200px'><div style='float:left;width:150px;height:30px'></div>
         <span id=a>aaaa</span> <span id=b>bbbb</span> <span id=c>cccc</span></div>",
    );
    assert_eq!((p.rect("a").x, p.lines()[0].as_str()), (150.0, "aaaa"));
    assert_eq!(p.rect("b").x, 150.0);
    assert_eq!(p.rect("c").x, 0.0);
}

#[test]
fn formatting_contexts_avoid_floats() {
    let p = page(
        "<div style='float:left;width:100px;height:50px'></div>
         <div id=a style='overflow:hidden;height:10px'></div>
         <div id=b style='overflow:hidden;height:10px;width:750px'></div>
         <div id=c style='height:5px'></div>",
    );
    p.at("a", [100.0, 0.0, 700.0, 10.0]);
    p.at("b", [0.0, 50.0, 750.0, 10.0]);
    p.at("c", [0.0, 60.0, 800.0, 5.0]);
}

#[test]
fn containers_and_floats() {
    // Only formatting contexts grow around floats.
    let p = page(
        "<div id=a><div style='float:left;height:40px;width:9px'></div></div>
         <div id=b style='overflow:auto;clear:left'><div style='float:left;height:40px;width:9px'></div></div>",
    );
    p.at("a", [0.0, 0.0, 800.0, 0.0]);
    p.at("b", [0.0, 40.0, 800.0, 40.0]);
    // A float before the first line starts where the collapsed margin ends.
    let p = page("<div><div id=f style='float:left;width:9px;height:9px'></div><p style='margin:15px 0'>x</p></div>");
    assert_eq!(p.rect("f").y, 15.0);
}

// ----- positioned -----

#[test]
fn absolute_positions() {
    let p = page(
        "<div style='position:relative;margin:10px;border:5px solid;width:300px;height:200px'>
           <div id=a style='position:absolute;left:10px;top:20px;width:30px;height:40px'></div>
           <div id=b style='position:absolute;right:10px;bottom:20px;width:30px;height:40px'></div>
           <div id=c style='position:absolute;left:10px;right:20px;top:0;bottom:10%'></div>
           <div id=d style='position:absolute;inset:0;margin:auto;width:100px;height:50px'></div>
           <div style='height:33px'></div><div id=e style='position:absolute;width:50%;height:1px'></div>
         </div><div id=f style='position:fixed;right:0;bottom:0;width:10px;height:10px'></div>",
    );
    p.at("a", [25.0, 35.0, 30.0, 40.0]);
    p.at("b", [275.0, 155.0, 30.0, 40.0]);
    p.at("c", [25.0, 15.0, 270.0, 180.0]);
    p.at("d", [115.0, 90.0, 100.0, 50.0]);
    p.at("e", [15.0, 48.0, 150.0, 1.0]);
    p.at("f", [790.0, 590.0, 10.0, 10.0]);
}

#[test]
fn relative_positions() {
    let p = page(
        "<div id=a style='position:relative;left:10px;top:5px;height:20px'></div>
         <div id=b style='height:1px'></div>
         x<span id=s style='position:relative;top:7px'>y</span>",
    );
    p.at("a", [10.0, 5.0, 800.0, 20.0]);
    p.at("b", [0.0, 20.0, 800.0, 1.0]);
    let plain = page("<div style='height:21px'></div>x<span id=s>y</span>");
    assert_eq!(p.rect("s").y, plain.rect("s").y + 7.0);
}

#[test]
fn absolute_shrinks_to_fit() {
    let p = page("<div id=a style='position:absolute'>ab</div><div id=b style='position:absolute;left:780px'>ab cd</div>");
    assert!((p.rect("a").width - width("ab")).abs() < 0.06);
    // Between the longest word and the whole text, as far as there is room.
    assert_eq!(p.rect("b").width, 20.0);
}

// ----- tables -----

#[test]
fn table_columns() {
    let p = page(
        "<table id=t style='width:400px;border-spacing:10px'>
         <tr><td id=a style='width:100px;padding:0;height:20px'><td id=b style='padding:0'><tr><td colspan=2 id=c style='padding:0;height:30px'></table>",
    );
    p.at("t", [0.0, 0.0, 400.0, 80.0]);
    p.at("a", [10.0, 10.0, 100.0, 20.0]);
    p.at("b", [120.0, 10.0, 270.0, 20.0]);
    p.at("c", [10.0, 40.0, 380.0, 30.0]);
}

#[test]
fn table_edges_follow_direction_and_physical_spacing() {
    let p = page(
        "<table id=t style='direction:rtl;width:200px;border-spacing:0;padding:0 20px 0 5px'>
        <tr><td id=c style='padding:0;height:20px'></table>",
    );
    p.at("c", [5.0, 0.0, 175.0, 20.0]);
    let p = page("<div style='writing-mode:vertical-rl;width:200px;height:200px'>
        <table id=t style='border-spacing:4px 12px'><tr><td id=c style='padding:0;width:30px;height:40px'></table></div>");
    let (t, c) = (p.rect("t"), p.rect("c"));
    assert_eq!((c.x - t.x, c.y - t.y), (4.0, 12.0));
}

#[test]
fn table_percent_and_auto_width() {
    let p = page(
        "<table id=t cellspacing=0 cellpadding=0 width=100%><tr><td id=a width=25%><td id=b><td id=c width=200></table>
         <table id=u cellspacing=0 cellpadding=3><tr><td id=d>ab<td id=e>abcd</table>",
    );
    p.at("a", [0.0, 0.0, 200.0, 0.0]);
    p.at("b", [200.0, 0.0, 400.0, 0.0]);
    p.at("c", [600.0, 0.0, 200.0, 0.0]);
    let (d, e) = (width("ab") + 6.0, width("abcd") + 6.0);
    p.at("u", [0.0, 0.0, d + e, 26.0]);
    p.at("e", [d, 0.0, e, 26.0]);
}

#[test]
fn table_spans_and_valign() {
    let p = page(
        "<table cellspacing=0 cellpadding=0><tr><td id=a rowspan=2 valign=bottom><div id=x style='width:10px;height:10px'></div>
         <td id=b height=30 width=50><tr><td id=c height=50><div id=y style='height:10px'></div></table>",
    );
    p.at("a", [0.0, 0.0, 10.0, 80.0]);
    p.at("x", [0.0, 70.0, 10.0, 10.0]);
    p.at("b", [10.0, 0.0, 50.0, 30.0]);
    p.at("c", [10.0, 30.0, 50.0, 50.0]);
    p.at("y", [10.0, 50.0, 50.0, 10.0]);
}

#[test]
fn table_spans_end_with_their_group() {
    let p = page(
        "<table cellspacing=0 cellpadding=0><tr><td rowspan=9 width=10 height=5><td height=5 width=20><tbody><tr><td id=a height=5 width=30>
         <tbody><tr><td rowspan=5 height=5><td id=b height=5><tbody><tr><td id=c height=5></table>",
    );
    assert_eq!(
        (p.rect("a").x, p.rect("b").x, p.rect("c").x),
        (0.0, 30.0, 0.0)
    );
}

/// One wide row, and then many groups.
#[test]
fn many_row_groups_after_a_wide_row() {
    let start = std::time::Instant::now();
    let html = format!(
        "<table cellspacing=0 cellpadding=0><tr>{}{}</table>",
        "<td rowspan=2>".repeat(3000),
        "<tbody><tr><td>".repeat(20_000)
    );
    page(&html);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn table_borders_captions_and_fixed_layout() {
    let p = page(
        "<table id=t style='border-collapse:collapse'><caption id=k>c</caption>
         <tr><td id=a style='border:2px solid;padding:0;width:50px;height:20px'><td id=b style='border:6px solid;padding:0;width:50px;height:20px'></table>",
    );
    // Each cell owns its right and bottom line, the first ones also the others.
    p.at("k", [0.0, 0.0, 114.0, 20.0]);
    p.at("a", [0.0, 20.0, 58.0, 32.0]);
    p.at("b", [58.0, 20.0, 56.0, 32.0]);
    let p = page(
        "<table style='table-layout:fixed;width:300px;border-spacing:0'><tr><td id=a style='width:100px;padding:0'>x<td id=b style='padding:0'>wwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwww</table>",
    );
    assert_eq!((p.rect("a").width, p.rect("b").width), (100.0, 200.0));
}

#[test]
fn nested_table_layout_of_a_link_list() {
    let mut rows = String::new();
    for i in 0..30 {
        rows.push_str(&format!(
            "<tr><td align=right valign=top>{i}.<td valign=top><center><div style='width:10px;height:10px;margin:3px 2px 6px'></div></center><td id=t{i}>Title {i}<tr><td colspan=2><td id=s{i}>sub"
        ));
    }
    let p = raw(&format!(
        "<style>td{{font:10pt/14px sans-serif}}</style><center><table id=m width='85%' cellpadding=0 cellspacing=0><tr><td><table cellpadding=0 cellspacing=0>{rows}</table></table></center>"
    ));
    let m = p.rect("m");
    assert!((m.width - 784.0 * 0.85).abs() < 0.1 && (m.x - (800.0 - m.width) / 2.0).abs() < 0.1);
    for i in 0..30 {
        let (t, s) = (p.rect(&format!("t{i}")), p.rect(&format!("s{i}")));
        assert_eq!((t.x, t.width), (s.x, s.width));
        assert_eq!((t.height, s.height), (19.0, 14.0));
        assert!((t.y - (m.y + 33.0 * i as f32)).abs() < 0.1);
    }
}

#[test]
fn anonymous_table_parts() {
    let p = page("<div style='display:table-cell;width:40px;height:10px' id=a></div><div style='display:table-cell;width:30px' id=b></div>");
    p.at("a", [0.0, 0.0, 40.0, 10.0]);
    p.at("b", [40.0, 0.0, 30.0, 10.0]);
}

/// What has no box for its children is no part of a table, but stands in a line.
#[test]
fn pictures_and_fields_as_parts_of_a_table() {
    for display in ["table-cell", "table-row", "table-row-group", "table-column", "table-caption"] {
        let p = page(&format!(
            "<style>img,input,canvas{{display:{display};box-sizing:border-box;margin:0;border:0;padding:0;width:40px;height:20px;vertical-align:top}}</style>\
             <img id=a src=a.png><input id=b><canvas id=c></canvas><div style='display:table'><div style='display:table-row'><img id=d src=a.png><div id=e style='display:table-cell;width:30px'></div></div></div>"
        ));
        p.at("a", [0.0, 0.0, 40.0, 20.0]);
        p.at("b", [40.0, 0.0, 40.0, 20.0]);
        p.at("c", [80.0, 0.0, 40.0, 20.0]);
        p.at("d", [0.0, 20.0, 40.0, 20.0]);
        p.at("e", [40.0, 20.0, 30.0, 20.0]);
    }
}

// ----- flex and grid -----

#[test]
fn flex_rows() {
    let p = page(
        "<div style='display:flex;width:600px;gap:10px;height:50px'><div id=a style='width:100px'></div><div id=b style='flex:1'></div><div id=c style='flex:2 0 0;height:20px;align-self:center'></div></div>
         <div style='display:flex;justify-content:space-between'><i id=d style='width:50px;height:5px'></i><i id=e style='width:50px'></i></div>
         <div id=w style='display:flex;flex-wrap:wrap;width:100px'><i id=f style='width:60px;height:5px'></i><i id=g style='width:60px;height:5px'></i></div>",
    );
    p.at("a", [0.0, 0.0, 100.0, 50.0]);
    p.at("b", [110.0, 0.0, 160.0, 50.0]);
    p.at("c", [280.0, 15.0, 320.0, 20.0]);
    p.at("d", [0.0, 50.0, 50.0, 5.0]);
    p.at("e", [750.0, 50.0, 50.0, 5.0]);
    p.at("w", [0.0, 55.0, 100.0, 10.0]);
    p.at("g", [0.0, 60.0, 60.0, 5.0]);
}

#[test]
fn flex_items_do_not_float() {
    let p = page("<div id=a style='display:flex'><div id=b style='float:right;width:9px;height:9px;background:red'></div></div>");
    p.at("a", [0.0, 0.0, 800.0, 9.0]);
    p.at("b", [0.0, 0.0, 9.0, 9.0]);
    assert_eq!(p.fills(), [RED]);
}

#[test]
fn flex_columns_and_shrinking() {
    let p = page(
        "<div style='display:flex;flex-direction:column;height:100px;width:200px'><div id=a style='height:20px'></div><div id=b style='flex:1'></div><div id=c style='margin-top:auto'>x</div></div>
         <div style='display:flex;width:100px'><div id=d style='width:100px'></div><div id=e style='width:300px'></div></div>
         <div style='display:flex'><div id=f>ab</div><img id=i style='width:50px'></div>
         <div style='display:flex;flex-direction:row-reverse;width:100px'><p id=g style='width:10px;order:1'></p><p id=h style='width:10px'></p></div>",
    );
    p.at("a", [0.0, 0.0, 200.0, 20.0]);
    p.at("b", [0.0, 20.0, 200.0, 60.0]);
    p.at("c", [0.0, 80.0, 200.0, 20.0]);
    p.at("d", [0.0, 100.0, 25.0, 0.0]);
    p.at("e", [25.0, 100.0, 75.0, 0.0]);
    p.at("f", [0.0, 100.0, width("ab"), 25.0]);
    p.at("i", [width("ab"), 100.0, 50.0, 25.0]);
    assert_eq!((p.rect("h").x, p.rect("g").x), (90.0, 80.0));
}

#[test]
fn flex_grows_to_min_height() {
    let p = page(
        "<div id=a style='display:flex;flex-direction:column;min-height:100vh'><div style='height:50px'></div><div id=m style='flex:1 0 auto;margin:20px 0'>x</div><div id=f style='height:50px'></div></div>",
    );
    p.at("a", [0.0, 0.0, 800.0, 600.0]);
    p.at("m", [0.0, 70.0, 800.0, 460.0]);
    p.at("f", [0.0, 550.0, 800.0, 50.0]);
}

#[test]
fn body_as_flex_container() {
    let p = page("<style>body{display:flex}</style><p id=a style='width:10px'></p><p id=b style='width:10px'></p>");
    assert_eq!((p.rect("a").x, p.rect("b").x), (0.0, 10.0));
}

#[test]
fn tables_take_loose_content() {
    let p = page("<div style='display:table'><div id=a style='height:7px;width:9px'></div>text<div id=b style='display:table-row;height:5px'></div></div>");
    p.at("a", [0.0, 0.0, 9.0, 7.0]);
    p.at("b", [0.0, 27.0, width("text"), 5.0]);
}

#[test]
fn grid_tracks() {
    let p = page(
        "<div style='display:grid;grid-template-columns:100px 1fr 2fr;gap:10px;width:420px'><p id=a style='margin:0;height:30px'></p><p id=b style='margin:0'></p><p id=c></p><p id=d style='margin:0;grid-column:2/4;height:5px'></p></div>
         <div style='display:grid;grid-template-columns:repeat(auto-fill,minmax(150px,1fr));width:500px'><p id=e style='margin:0;height:9px'></p><p></p><p></p><p id=f style='margin:0'></p></div>",
    );
    p.at("a", [0.0, 0.0, 100.0, 30.0]);
    // Row one is as tall as the default margins of `c`.
    assert_eq!((p.rect("b").x, p.rect("b").width), (110.0, 100.0));
    assert_eq!((p.rect("c").x, p.rect("c").width), (220.0, 200.0));
    p.at("d", [110.0, 42.0, 310.0, 5.0]);
    assert_eq!(p.rect("e").width, 500.0 / 3.0);
    assert_eq!(p.rect("f").x, 0.0);
}

#[test]
fn grid_areas() {
    let p = page(
        "<div style=\"display:grid;width:300px;grid-template:'h h' 20px 's m' 30px / 100px 1fr\"><b id=m style='grid-area:m'></b><b id=h style='grid-area:h'></b><b id=s style='grid-area:s'></b></div>",
    );
    p.at("h", [0.0, 0.0, 300.0, 20.0]);
    p.at("s", [0.0, 20.0, 100.0, 30.0]);
    p.at("m", [100.0, 20.0, 200.0, 30.0]);
}

// ----- replaced content, controls, lists -----

#[test]
fn empty_video_only_paints_a_play_button_with_controls() {
    let html = "<!doctype html><style>body{margin:0}div{background:lime;height:150px}
                video{position:absolute;left:0;top:0;border-bottom:4px solid blue}</style>
                <div>Visible under the video</div>";
    let mut live = crate::random::Live::new(&format!(
        "{html}<video muted preload=none playsinline aria-hidden=true></video>"
    ));
    let node = live
        .doc
        .descendants(live.doc.root())
        .find(|&n| live.doc.tag(n) == Some(lean_dom::atoms::VIDEO))
        .unwrap();
    let images = lean_paint::ImageStore::default();
    let draw = |out: &LayoutResult| {
        let list = out.display_list(&fonts(), Rect::new(0.0, 0.0, 300.0, 154.0));
        lean_paint::render(&list, &images, &fonts(), 300, 154, 1.0, Color::WHITE).unwrap()
    };
    let reference = draw(&raw(&format!("{html}<div style='height:4px;background:blue'></div>")).out);
    let initial = draw(&live.page);
    for controls in [true, false] {
        live.change(|doc| {
            let change = lean_style::StyleChange::attribute(doc, node, "controls");
            if controls {
                doc.set_attr(node, "controls", "").unwrap();
            } else {
                drop(doc.remove_attr(node, "controls"));
            }
            vec![change]
        });
        assert_eq!(
            live.page.node_rect(node),
            Some(Rect::new(0.0, 0.0, 300.0, 154.0))
        );
        if controls {
            let screen = draw(&live.page);
            assert_eq!(screen.pixel(5, 5).unwrap().red(), 32);
            assert!(screen.pixel(150, 75).unwrap().red() > 200);
        }
    }
    assert!(
        initial.data() == reference.data(),
        "empty video obscured the page"
    );
    assert!(
        draw(&live.page).data() == reference.data(),
        "controls survived removal"
    );
}

#[test]
fn video_without_controls_paints_its_poster() {
    struct Poster(ImageId);
    impl ImageResolver for Poster {
        fn element_image(&self, doc: &Document, node: NodeId) -> Option<ResolvedImage> {
            doc.attr(node, lean_dom::atoms::POSTER)?;
            Some(ResolvedImage {
                id: self.0,
                size: Size::new(1.0, 1.0),
            })
        }
        fn url_image(&self, _: &str) -> Option<ResolvedImage> {
            None
        }
    }
    let images = lean_paint::ImageStore::default();
    let poster = Poster(images.add_rgba(1, 1, vec![255, 0, 128, 255]).unwrap());
    let doc = lean_dom::parse_html(
        b"<!doctype html><body style='margin:0'><video poster='cover.png' width=80 height=80></video>",
        None,
    );
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
    let out = layout_document(&doc, &styles, &fonts(), &poster, Size::new(800.0, 600.0));
    let list = out.display_list(&fonts(), Rect::new(0.0, 0.0, 80.0, 80.0));
    let pixels = lean_paint::render(&list, &images, &fonts(), 80, 80, 1.0, Color::WHITE).unwrap();
    let pixel = pixels.pixel(40, 40).unwrap();
    assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (255, 0, 128));
}

#[test]
fn images() {
    let p = page(
        "<img id=a><br><img id=b width=100><br><img id=c style='max-width:50px;display:block'>
         <img id=d style='display:block;height:20px'><img id=e style='display:block;width:100%'>",
    );
    assert_eq!((p.rect("a").width, p.rect("a").height), (200.0, 100.0));
    assert_eq!((p.rect("b").width, p.rect("b").height), (100.0, 50.0));
    assert_eq!((p.rect("c").width, p.rect("c").height), (50.0, 25.0));
    assert_eq!((p.rect("d").width, p.rect("d").height), (40.0, 20.0));
    assert_eq!((p.rect("e").width, p.rect("e").height), (800.0, 400.0));
}

#[test]
fn counter_styles_of_the_page() {
    let texts = |css: &str| {
        let p = page(&format!(
            "<style>{css}</style><ol style='list-style:x'><li>a<li>b<li>c</ol>"
        ));
        let t = &p.out.tree;
        let one = |m: &boxes::Marker| match m.kind {
            boxes::MarkerKind::Text(a, n) => t.text[a as usize..(a + n) as usize].to_string(),
            _ => String::new(),
        };
        t.markers.iter().map(one).collect::<Vec<_>>().join("|")
    };
    assert_eq!(
        texts("@counter-style x{symbols:'*';suffix:' '}"),
        "* |** |*** "
    );
    assert_eq!(
        texts(
            "@counter-style x{system:fixed;symbols:A;prefix:'<';suffix:'>';fallback:upper-roman}"
        ),
        "<A>|<II>|<III>"
    );
    assert_eq!(
        texts("@counter-style x{system:extends y;pad:2 '0'} @counter-style y{system:extends hiragana;suffix:')'}"),
        "0あ)|0い)|0う)"
    );
    // The last one counts; circles end; without a rule it is decimal.
    assert_eq!(
        texts("@counter-style x{symbols:a} @counter-style x{symbols:b;suffix:''} @media print{@counter-style x{symbols:c}}"),
        "b|bb|bbb"
    );
    assert_eq!(texts("@counter-style x{system:extends x}"), "1. |2. |3. ");
    assert_eq!(texts(""), "1. |2. |3. ");
}

#[test]
fn controls_have_a_size_and_text() {
    let p = page("<input id=a value=hello><button id=b>Go</button><select id=c><option>x<option selected>chosen</select><input id=d type=hidden>");
    assert!(p.rect("a").width > 100.0 && p.rect("a").height > 15.0);
    assert!(p.rect("b").width > 20.0);
    assert!(p.out.node_rect(p.node("d")).is_none());
    let text = p.lines().join("|");
    assert!(text.contains("hello") && text.contains("chosen"), "{text}");
}

#[test]
fn list_markers() {
    let p = page("<ol style='margin:0' start=4><li id=a>x<li>y<li value=9>z</ol><ul style='margin:0'><li></ul>");
    p.at("a", [40.0, 0.0, 760.0, 20.0]);
    let t = &p.out.tree;
    let label = |m: &boxes::Marker| match m.kind {
        boxes::MarkerKind::Text(a, n) => t.text[a as usize..(a + n) as usize].trim().to_string(),
        boxes::MarkerKind::Disc => "disc".into(),
        _ => "?".into(),
    };
    let labels: Vec<_> = t.markers.iter().map(label).collect();
    assert_eq!(labels, ["4.", "5.", "9.", "disc"]);
}

// ----- painting -----

const BOX: &str = "width:20px;height:20px;background:";

#[test]
fn painting_order() {
    // Negative layers, blocks, floats, positioned, then higher layers.
    let p = page(&format!(
        "<div style='position:absolute;z-index:1;{BOX}rgb(6,0,0)'></div>
         <div style='position:relative;{BOX}rgb(4,0,0)'></div>
         <div style='float:left;{BOX}rgb(3,0,0)'></div>
         <div style='{BOX}rgb(2,0,0)'></div>
         <div style='position:absolute;z-index:-1;{BOX}rgb(1,0,0)'></div>
         <div style='opacity:.5;{BOX}rgb(5,0,0)'></div>"
    ));
    let order: Vec<u8> = p.fills().iter().map(|c| c.0).collect();
    assert_eq!(order, [1, 2, 3, 4, 5, 6]);
}

#[test]
fn stacking_contexts_contain_their_layers() {
    let p = page(&format!(
        "<div style='position:relative;z-index:1'><div style='position:relative;z-index:99;{BOX}red'></div></div>
         <div style='position:relative;z-index:2;{BOX}blue'></div>
         <div style='position:relative'><div style='position:relative;z-index:3;{BOX}lime'></div></div>"
    ));
    assert_eq!(p.fills(), [RED, BLUE, LIME]);
}

#[test]
fn boxes_that_are_not_positioned_have_no_z_index() {
    let of = |style: &str| {
        let p = page(&format!(
            "<div style='height:0'><div style='z-index:10;will-change:z-index;{style};{BOX}red'></div></div>
             <div style='position:relative;{BOX}blue'></div>"
        ));
        p.fills()
    };
    assert_eq!(of(""), [RED, BLUE]);
    assert_eq!(of("position:relative"), [BLUE, RED]);
}

#[test]
fn paddings_in_percent_go_by_the_content_around() {
    let p = page(
        "<div style='width:200px'><div style='padding:0 10%'>
         <div style='padding-left:10%;height:10px;background:red content-box'></div></div></div>",
    );
    let list = p.paint();
    let commands = list.commands();
    let Command::FillRect(r, _) = commands[0] else {
        panic!("{commands:?}")
    };
    assert_eq!(r, Rect::new(36.0, 0.0, 144.0, 10.0));
}

#[test]
fn local_face_line_height() {
    let name = if cfg!(target_os = "macos") {
        "Arial"
    } else {
        "DejaVu Sans"
    };
    let request = lean_paint::FontRequest::new([lean_paint::FontFamily::Named(name.into())]);
    let Some(id) = fonts().primary_font(&request, 20.0) else {
        return;
    };
    if fonts().family_name(id).as_deref() != Some(name) {
        return;
    }
    let p = page(&format!(
        "<style>@font-face{{font-family:Fallback;src:local('{name}');
        size-adjust:125%;ascent-override:80%;descent-override:20%;line-gap-override:20%}}</style>
        <div id=x style='font:20px Fallback'>Hello</div>"
    ));
    assert_eq!(p.rect("x").height, 30.0);
}

#[test]
fn local_face_changes_without_element_changes() {
    let mut p = page(
        "<style>@media (min-width:900px) { @font-face { font-family:Alias;
        src:local(Arial);size-adjust:125% } }</style><div style='font:20px Alias'>Hello</div>",
    );
    let mut cx = lean_style::StyleContext::new(800.0, 600.0);
    let sheets = lean_style::collect_sheets(&p.doc, &cx);
    let mut styles = lean_style::compute_styles_with(&p.doc, &cx, &sheets);
    for width in [950.0, 800.0] {
        cx.viewport.0 = width;
        let result = styles.restyle(&p.doc, &cx, &sheets, &[]);
        assert!(!result.changed.is_empty());
        assert_eq!(styles.font_faces().len(), usize::from(width > 900.0));
        assert_eq!(
            p.out.update(&p.doc, &styles, &fonts(), &Pictures, &[]),
            Updated::Rebuilt
        );
        assert_eq!(
            p.out.update(&p.doc, &styles, &fonts(), &Pictures, &[]),
            Updated::Nothing
        );
    }
}

#[test]
fn dark_canvas() {
    let p = page("<style>html{color-scheme:dark}</style>Hello<input type=checkbox>");
    assert_eq!(p.out.canvas_color(), Color::rgb(18, 18, 18));
    assert!(p.fills().contains(&(18, 18, 18)));
    let list = p.paint();
    assert_eq!(list.text_runs()[0].color, Color::WHITE);
    assert!(list.commands().iter().any(|c| matches!(c,
        Command::FillRoundedRect(_, ink) if *ink == Color::rgb(48, 48, 48))));
    let p = page("<style>html{color-scheme:dark;background:#fff8}</style>");
    assert_eq!(p.out.canvas_color(), Color::rgb(144, 144, 144));
}

#[test]
fn frame_canvas_uses_a_base_only_across_schemes() {
    let fill = |html: &str, dark| {
        let p = page(html);
        let list = p
            .out
            .frame_display_list(&fonts(), Rect::new(0.0, 0.0, 100.0, 100.0), dark);
        list.commands().iter().find_map(|c| match c {
            Command::FillRect(_, ink) => Some(*ink),
            _ => None,
        })
    };
    let dark = "<style>html{color-scheme:dark}</style>";
    assert_eq!(fill("", false), None);
    assert_eq!(fill(dark, true), None);
    assert_eq!(fill("", true), Some(Color::WHITE));
    assert_eq!(fill(dark, false), Some(Color::rgb(18, 18, 18)));
    assert_eq!(
        fill("<style>body{background:#fff8}</style>", false),
        Some(Color::rgba(255, 255, 255, 136))
    );
}

#[test]
fn canvas_background() {
    let p = page("<style>body{background:red}</style>");
    assert_eq!(p.fills(), [RED]);
    assert_eq!(p.out.canvas_color(), Color::rgb(255, 0, 0));
    let p = page("<style>html{background:lime} body{background:blue;height:10px}</style>");
    assert_eq!(p.fills(), [LIME, BLUE]);
}

#[test]
fn list_marker_uses_image_set_density() {
    for position in ["inside", "outside"] {
        let p = page(&format!(
            "<ul><li id=item style='list-style:{position} image-set(url(http://x/a-24x16.png) 2x)'>item</li></ul>"
        ));
        let dest = p.paint().images()[0].dest;
        assert_eq!((dest.width, dest.height), (12.0, 8.0));
        assert_eq!(dest.x >= p.rect("item").x, position == "inside");
    }
}

#[test]
fn image_set_density_is_per_layer() {
    let list = page("<div style='height:80px;background:image-set(url(http://x/a-60x40.png) 2x),url(http://x/a-60x40.png)'></div>").paint();
    let tiles = list.tiled_images();
    assert_eq!(tiles[0].tiling.tile, Rect::new(0.0, 0.0, 60.0, 40.0));
    assert_eq!(tiles[1].tiling.tile, Rect::new(0.0, 0.0, 30.0, 20.0));
    let mask = page("<div style='height:80px;background:red;mask-image:image-set(url(http://x/a-60x40.png) 2x)'></div>").paint();
    assert_eq!(mask.tiled_images()[0].tiling.tile, tiles[1].tiling.tile);
}

#[test]
fn background_tiles() {
    let p = page(
        "<div style='width:100px;height:50px;background:url(http://x/a-30x20.png) space'></div>
         <div style='width:100px;height:50px;background:url(http://x/a-30x20.png) round'></div>
         <div style='width:100px;height:50px;background:url(http://x/a-30x20.png) round no-repeat;background-size:30px auto'></div>
         <div style='width:100px;height:50px;background:url(http://x/a-30x20.png) no-repeat right 5px bottom 10%/60px'></div>",
    );
    let list = p.paint();
    let t: Vec<_> = list.tiled_images().iter().map(|t| t.tiling).collect();
    assert_eq!(t.len(), 3);
    assert_eq!(t[0].tile, Rect::new(0.0, 0.0, 30.0, 20.0));
    assert_eq!((t[0].spacing.x, t[0].spacing.y), (5.0, 10.0));
    assert_eq!(t[1].tile, Rect::new(0.0, 50.0, 100.0 / 3.0, 50.0 / 3.0));
    let h = t[2].tile.height;
    assert!(
        (h - 100.0 / 3.0 / 1.5).abs() < 0.01 && !t[2].repeat_y,
        "{h}"
    );
    // One copy is a plain image.
    assert_eq!(list.images()[0].dest, Rect::new(35.0, 159.0, 60.0, 40.0));
}

#[test]
fn gradients_and_inset_shadows() {
    let p = page(
        "<div style='width:100px;height:50px;background:radial-gradient(circle 20px at 10px 50%,red 10px,blue)'></div>
         <div style='width:100px;height:50px;background:conic-gradient(from 90deg,red,lime 25%,blue) 0 0/50px 50px'></div>
         <div style='width:100px;height:50px;background:repeating-linear-gradient(90deg,red 0 5px,blue 5px 10px)'></div>
         <div style='width:100px;height:50px;border:5px solid;box-shadow:inset 1px 2px 3px 4px red,0 0 2px blue'></div>",
    );
    use lean_paint::GradientKind as G;
    let list = p.paint();
    let g = list.any_gradients();
    let Some(G::Radial { center, radii }) = g.first().map(|g| g.kind) else {
        panic!("{g:?}")
    };
    assert_eq!((center.x, center.y, radii), (10.0, 25.0, (20.0, 20.0)));
    let offsets = |i: usize| list.gradient_stops(&g[i]).iter().map(|s| s.offset);
    assert!(offsets(0).eq([0.5, 1.0]));
    assert!(matches!(g[1].kind, G::Conic { from_degrees, .. } if from_degrees == 90.0));
    assert_eq!(g[1].tile.map(|t| t.tile.width), Some(50.0));
    assert!(offsets(1).eq([0.0, 0.25, 1.0]));
    assert!(g[2].repeating && g[2].tile.is_none());
    assert_eq!((list.inset_shadows().len(), list.shadows().len()), (1, 1));
    assert_eq!(
        list.inset_shadows()[0].rect,
        Rect::new(5.0, 155.0, 100.0, 50.0)
    );
}

#[test]
fn gradients_bend_at_the_middle_that_is_given() {
    let p = page(
        "<div style='width:100px;height:50px;background:linear-gradient(90deg,red,25%,blue)'></div>
         <div style='width:100px;height:50px;background:linear-gradient(90deg in oklab,red 20px,blue 60px)'></div>
         <div style='width:100px;height:50px;background:linear-gradient(90deg,red,0%,blue)'></div>",
    );
    let list = p.paint();
    let g = list.any_gradients();
    let stops = |i: usize| list.gradient_stops(&g[i]);
    // Half of the way is where the hint says.
    let near = |a: f32, b: f32| (a - b).abs() < 0.001;
    assert_eq!(stops(0).len(), 17);
    assert!(near(stops(0)[8].offset, 0.25), "{:?}", stops(0));
    assert!(near(stops(1)[0].offset, 0.2) && near(stops(1)[8].offset, 0.4) && near(stops(1)[16].offset, 0.6));
    // At the start it is the end of the way, and never anything that is no number.
    for i in 0..3 {
        assert!(stops(i).windows(2).all(|w| w[0].offset <= w[1].offset), "{:?}", stops(i));
    }
    assert!(near(stops(2)[15].offset, 0.0));
}

#[test]
fn masked_icons_are_no_squares() {
    let style = "width:40px;height:40px;background:red;border:1px solid blue";
    let p = page(&format!(
        "<div style='{style};-webkit-mask:url(http://x/i-20x20.png) center/contain no-repeat content-box'></div>
         <div style='{style};mask-image:url(http://x/missing.png)'>text</div>
         <div style='{style};border:0;mask-image:linear-gradient(red,transparent)'></div>"
    ));
    let list = p.paint();
    // Each box is painted through its mask, which may have nothing in it.
    assert_eq!(p.fills(), [RED; 3]);
    let masks = list.commands().iter().filter_map(|c| match c {
        Command::PushMask(i) => Some(list.mask_parts(*i).len()),
        _ => None,
    });
    assert_eq!(masks.collect::<Vec<_>>(), [1, 0, 1]);
    let icon = list.tiled_images()[0];
    assert_eq!(icon.tiling.tile, Rect::new(1.0, 1.0, 40.0, 40.0));
}

#[test]
fn controls_without_appearance_paint_their_parts() {
    let p = page(
        "<style>input,progress{appearance:none;display:block;width:100px;height:20px}
         ::-webkit-slider-runnable-track{background:red;height:6px}
         ::-webkit-slider-thumb{background:lime;width:12px;height:14px;border-radius:4px}
         ::-webkit-progress-bar{background:blue}
         ::-webkit-progress-value{background:red;border-radius:2px}</style>
         <input type=range value=50><progress value=25 max=100></progress>",
    );
    assert_eq!(p.fills(), [RED, BLUE]);
    let list = p.paint();
    let rounded = list.rounded_rects();
    assert!(rounded
        .iter()
        .any(|r| (r.rect.width, r.rect.height) == (12.0, 14.0)));
    assert!(rounded.iter().any(|r| r.rect.width == 25.0));

    let plain = page("<input type=range style='appearance:none'><progress value=1 style='appearance:none'></progress>");
    assert!(plain.paint().rounded_rects().is_empty());
    let native = page("<style>::-webkit-slider-thumb{cursor:pointer}
        ::-webkit-progress-value{background:lime}</style><input type=range><progress value=1></progress>");
    assert_eq!(native.paint().rounded_rects().len(), 5);
    assert!(native.fills().is_empty());
}

#[test]
fn slider_parts_have_their_own_opacity() {
    let p = page(
        "<style>input{appearance:none;width:200px;height:20px}
        ::-webkit-slider-thumb{opacity:0;background:red}
        ::-webkit-slider-runnable-track{opacity:.5;background:blue}</style><input type=range>",
    );
    assert_eq!(p.fills(), [BLUE]);
    assert!(p
        .paint()
        .commands()
        .iter()
        .any(|c| matches!(c, Command::PushOpacity(0.5))));
}

#[test]
fn hidden_progress_bar_hides_its_value() {
    for hide in ["display:none", "opacity:0"] {
        let p = page(&format!(
            "<style>progress{{appearance:none}}
            ::-webkit-progress-bar{{{hide}}}
            ::-webkit-progress-value{{background:red}}</style><progress value=1></progress>"
        ));
        assert!(!p.fills().contains(&RED));
    }
}

#[test]
fn custom_parts_use_box_decoration() {
    let list = page(
        "<style>input,progress{appearance:none;width:100px;height:20px}
        ::-webkit-slider-runnable-track{background:linear-gradient(red,blue)}
        ::-webkit-slider-thumb{width:40px;border:2px solid red;box-shadow:1px 2px blue}
        ::-webkit-progress-value{background:url(http://x/a-10x10.png)}</style>
        <input type=range><progress value=0.5></progress>",
    )
    .paint();
    assert!(!list.any_gradients().is_empty());
    assert_eq!(list.borders()[0].rect.width, 40.0);
    assert_eq!(list.shadows()[0].rect.width, 40.0);
    assert_eq!(list.tiled_images()[0].tiling.tile.width, 10.0);
    assert!(list.rounded_rects().is_empty());
}

#[test]
fn file_button_has_its_own_box() {
    for selector in ["file-selector-button", "-webkit-file-upload-button"] {
        let p = page(&format!(
            "<style>input::{selector}{{background:red;border:0;border-radius:0;padding:8px}}</style>
             <input id=f type=file value=ignored>"
        ));
        assert!(p.fills().contains(&RED));
        assert!(p.rect("f").height > 25.0);
        let lines = p.lines();
        assert!(lines.iter().any(|s| s == "Choose File"));
        assert!(lines.iter().any(|s| s == "No file chosen"));
    }
    let mut doc = lean_dom::parse_html(b"<!doctype html><input type=file>", None);
    let file = doc
        .descendants(doc.root())
        .find(|&n| doc.tag_name(n) == Some("input"))
        .unwrap();
    doc.set_typed_value(file, Some("report.txt")).unwrap();
    assert!(lay_out(doc).lines().iter().any(|s| s == "report.txt"));
}

#[test]
fn perspective_changes_the_visible_face() {
    for (z, visible) in [(0, true), (100, false)] {
        let p = page(&format!("<div style='width:80px;height:80px;background:red;backface-visibility:hidden;transform:perspective(400px) rotateY(80deg) translateZ({z}px)'></div>"));
        assert_eq!(p.fills().contains(&RED), visible);
    }
}

#[test]
fn parent_perspective_uses_the_offset_and_both_origins() {
    for (left, pivot, eye, visible) in [
        (0, "0 0", 0, true),
        (100, "0 0", 0, false),
        (100, "0 0", 100, true),
        (0, "100% 0", 0, false),
        (0, "100% 0 100px", 0, true),
    ] {
        let p = page(&format!("<section style='perspective:400px;perspective-origin:{eye}px 0'>
            <div id=face style='margin-left:{left}px;width:100px;height:80px;background:red;
            backface-visibility:hidden;transform-origin:{pivot};transform:rotateY(80deg)'></div></section>"));
        assert_eq!(p.fills().contains(&RED), visible, "{left} {pivot} {eye}");
        if left == 100 {
            let view = Rect::new(0.0, 0.0, 800.0, 600.0);
            let hit = p
                .out
                .hit_test(&p.doc, &fonts(), view, Point::new(105.0, 40.0));
            assert_eq!(hit.map(|h| h.node) == Some(p.node("face")), visible);
        }
    }
}

#[test]
fn uncertain_backface_reference_box_stays_visible() {
    let p = page(
        "<div style='height:20px;background:red;transform-box:content-box;
        padding:10px;transform:rotateY(180deg);backface-visibility:hidden'></div>",
    );
    assert_eq!(p.fills(), [RED]);
}

#[test]
fn grouping_flattens_a_turned_parent() {
    for group in [
        "overflow:hidden",
        "opacity:.5",
        "filter:blur(1px)",
        "contain:paint",
    ] {
        let p = page(&format!("<section style='transform-style:preserve-3d;transform:rotateY(180deg);{group}'><div style='height:20px;background:red;backface-visibility:hidden'></div></section>"));
        assert_eq!(p.fills(), [RED], "{group}");
    }
}

#[test]
fn hidden_backfaces_follow_preserve_3d() {
    let card = |angle| {
        page(&format!(
            "<style>section,div{{width:80px;height:80px}}
         section{{transform-style:preserve-3d;transform:rotateY({angle}deg)}}
         div{{position:absolute;backface-visibility:hidden;background:red}}
         #back{{transform:rotateY(180deg);background:blue}}</style>
         <section><div id=front></div><div id=back></div></section>"
        ))
    };
    for (angle, face, color) in [(0, "front", RED), (180, "back", BLUE)] {
        let p = card(angle);
        assert_eq!(p.fills(), [color]);
        let view = Rect::new(0.0, 0.0, 800.0, 600.0);
        let hit = p
            .out
            .hit_test(&p.doc, &fonts(), view, Point::new(40.0, 40.0));
        assert_eq!(hit.map(|h| h.node), Some(p.node(face)));
    }
    let flat = page("<div style='transform:rotateX(180deg)'><div style='height:20px;background:red;backface-visibility:hidden'></div></div>");
    assert_eq!(flat.fills(), [RED]);
}

#[test]
fn controls_look_modern() {
    let p = page(
        "<input><input style='border:1px solid red'><video controls></video><hr>
         <p style='accent-color:lime'><progress value=1></progress>",
    );
    let list = p.paint();
    let borders: Vec<_> = list
        .commands()
        .iter()
        .filter(|c| matches!(c, Command::Border(_)))
        .collect();
    assert!(borders.len() >= 3);
    let round = |c: &Command| matches!(c, Command::FillRoundedRect(..));
    assert!(list.commands().iter().any(round));
    let red = page("<input style='border:1px solid red'>").paint();
    assert!(!red.commands().iter().any(round));
    // The dark screen and the triangle.
    assert!(p.fills().len() > 5);
}

#[test]
fn see_through_text_shows_its_background() {
    let p = page("<div style='background:linear-gradient(red,red);-webkit-background-clip:text;color:transparent'>x</div>");
    let list = p.paint();
    assert!(list.any_gradients().is_empty());
    assert_eq!(list.text_runs()[0].color, Color::rgb(255, 0, 0));
}

#[test]
fn clips_are_balanced_and_skip_escaping_boxes() {
    let p = page(&format!(
        "<div style='overflow:hidden;width:10px;height:10px'><div style='position:absolute;{BOX}red'></div>
         <div style='position:relative;{BOX}blue'></div></div>"
    ));
    let list = p.paint();
    let mut depth = 0;
    let mut seen = Vec::new();
    for c in list.commands() {
        match c {
            Command::PushClipRect(_) | Command::PushClipRoundedRect(_) => depth += 1,
            Command::PopClip => depth -= 1,
            Command::FillRect(..) => seen.push(depth),
            _ => {}
        }
    }
    // The absolute box is not inside its containing block's clip.
    assert_eq!((depth, seen), (0, vec![0, 1]));
}

#[test]
fn only_the_visible_part_is_recorded() {
    let p = page(&"<p>word</p>".repeat(1000));
    let list = p
        .out
        .display_list(&fonts(), Rect::new(0.0, 5000.0, 800.0, 600.0));
    let n = list.text_runs().len();
    assert!((15..30).contains(&n), "{n}");
    assert!(list
        .text_runs()
        .iter()
        .all(|t| t.origin.y > -100.0 && t.origin.y < 700.0));
}

#[test]
fn fixed_boxes_stay_in_view() {
    let p = page("<div style='position:fixed;top:0;width:9px;height:9px;background:red'></div><div style='height:5000px'></div>");
    let list = p
        .out
        .display_list(&fonts(), Rect::new(0.0, 3000.0, 800.0, 600.0));
    let y = list.commands().iter().find_map(|c| match c {
        Command::FillRect(rect, _) => Some(rect.y),
        _ => None,
    });
    assert_eq!(y, Some(0.0));
}

// ----- shadow trees -----

#[test]
fn boxes_follow_the_flat_tree() {
    for mode in ["open", "closed"] {
        let p = shadow_page(&format!(
            "<div id=h><template shadowrootmode={mode}><style>p{{margin:0}} ::slotted(b){{display:block;height:30px}}</style>
             <p id=top>top</p><slot name=n></slot><p id=mid>mid</p><slot><i id=none>fallback</i></slot><slot name=empty><i id=some>fallback</i></slot></template>
             <u>light</u><b slot=n id=n>named</b><b slot=missing id=lost>lost</b></div>"
        ));
        assert_eq!(
            p.lines(),
            ["top", "named", "mid", "lightfallback"],
            "{mode}"
        );
        p.at("top", [0.0, 0.0, 800.0, 20.0]);
        p.at("n", [0.0, 20.0, 800.0, 30.0]);
        p.at("mid", [0.0, 50.0, 800.0, 20.0]);
        assert!(p.out.node_rect(p.node("lost")).is_none());
        assert!(p.out.node_rect(p.node("none")).is_none());
        assert!(p.out.node_rect(p.node("some")).is_some());
    }
}

#[test]
fn hosts_and_slots_without_boxes() {
    // The items of the flexible box come from three trees.
    let p = shadow_page(
        "<div style='display:flex'><x-a style='display:contents'><template shadowrootmode=open>
         <div id=a style='width:10px'></div><slot></slot></template><x-b id=b style='width:20px'></x-b>
         <x-c style='display:contents'><template shadowrootmode=open><div id=c style='width:30px'></div></template></x-c></x-a></div>
         <x-d><template shadowrootmode=open><slot id=s style='display:block;padding:5px'></slot></template><div id=d></div></x-d>",
    );
    p.at("a", [0.0, 0.0, 10.0, 0.0]);
    p.at("b", [10.0, 0.0, 20.0, 0.0]);
    p.at("c", [30.0, 0.0, 30.0, 0.0]);
    p.at("s", [0.0, 0.0, 800.0, 10.0]);
    p.at("d", [5.0, 5.0, 790.0, 0.0]);
}

#[test]
fn counters_and_list_numbers_follow_the_flat_tree() {
    // The slot turns the light children around.
    let p = shadow_page(
        "<style>i{counter-increment:x} i::before{content:counter(x)}</style>
         <div style='counter-reset:x'><template shadowrootmode=open><slot name=b></slot><slot></slot></template><i>a</i><i slot=b>b</i></div>",
    );
    assert_eq!(p.lines(), ["1b2a"]);
    let p = shadow_page(
        "<div><template shadowrootmode=open><ol style='list-style-position:inside'><li>x</li><slot name=b></slot><slot></slot></ol></template><li>a</li><li slot=b>b</li></div>",
    );
    assert_eq!(p.lines(), ["1. x", "2. b", "3. a"]);
}

/// Shadow roots in each other's trees: every flat answer is deep.
#[test]
fn hosts_nested_10000_deep() {
    let mut doc = lean_dom::parse_html(b"<!DOCTYPE html><body>", None);
    let mut at = doc.last_child(doc.document_element().unwrap()).unwrap();
    let mut last = at;
    for _ in 0..10_000 {
        let host = doc.create_element("div");
        doc.append_child(at, host).unwrap();
        last = host;
        at = doc.attach_shadow(host, Default::default()).unwrap();
    }
    doc.update_slots();
    let cx = lean_style::StyleContext::new(800.0, 600.0);
    let sheets = lean_style::collect_sheets(&doc, &cx);
    let mut scoped = lean_style::ScopedSheets::new();
    scoped.collect(&doc, &cx, None);
    let mut styles =
        lean_style::compute_styles_with(&doc, &cx.clone().with_shadow(&scoped), &sheets);
    let size = Size::new(800.0, 600.0);
    let mut out = layout_document(&doc, &styles, &fonts(), &Pictures, size);
    let all = Rect::new(0.0, 0.0, 800.0, 600.0);
    out.display_list(&fonts(), all);
    out.hit_test(&doc, &fonts(), all, lean_paint::Point::new(9.0, 9.0));

    let text = doc.create_text("text");
    doc.append_child(last, text).unwrap();
    let inside = doc.shadow_root(last).unwrap();
    let new = doc.create_element("slot");
    doc.append_child(inside, new).unwrap();
    doc.update_slots();
    let changes = [
        lean_style::StyleChange::Inserted { node: text },
        lean_style::StyleChange::Inserted { node: new },
    ];
    scoped.update(&doc, &cx, &changes, None);
    let result = styles.restyle(&doc, &cx.clone().with_shadow(&scoped), &sheets, &changes);
    out.update(
        &doc,
        &styles,
        &fonts(),
        &Pictures,
        &Change::list(&changes, &result),
    );
    out.display_list(&fonts(), all);
}

// ----- robustness -----

pub fn survives(html: &str) -> Page {
    let p = raw(html);
    p.paint();
    p
}

#[test]
fn deep_trees() {
    for tag in [
        "div",
        "span",
        "table><tr><td",
        "div style=display:flex",
        "div style=display:grid",
        "div style=float:left",
        "ul><li",
        "div style=display:inline-block",
        "div style=position:absolute",
    ] {
        survives(&format!(
            "<!DOCTYPE html>{}x",
            format!("<{tag}>").repeat(5000)
        ));
    }
}

/// Elements that no page nests so deep are plain blocks, but each has its box.
#[test]
fn deep_elements_have_boxes() {
    for kind in ["", "display:flex", "display:grid", "float:left", "position:absolute", "display:table-cell", "overflow:auto;opacity:0.5"] {
        let mut doc = lean_dom::parse_html(b"<!DOCTYPE html><body style='margin:0'><p id=after>after", None);
        let body = doc.last_child(doc.document_element().unwrap()).unwrap();
        let after = doc.first_child(body).unwrap();
        let mut at = doc.create_element("div");
        doc.insert_before(body, at, Some(after)).unwrap();
        let mut all = vec![at];
        for i in 1..3000 {
            let next = doc.create_element("div");
            if i > 600 {
                doc.set_attr(next, "style", kind).unwrap();
            }
            doc.append_child(at, next).unwrap();
            all.push(next);
            at = next;
        }
        doc.set_attr(at, "style", "width:50px;height:40px;padding:3px;background:rgb(1,2,3)").unwrap();
        let out = lay_out(doc).out;
        let r = out.node_rect(at).unwrap();
        assert_eq!((r.width, r.height), (56.0, 46.0), "{kind}");
        for i in [100, 511, 512, 700, 2000, 2998] {
            let r = out.node_rect(all[i]).unwrap_or_else(|| panic!("{kind}: {i}"));
            assert_eq!((r.width, r.height), (800.0, 46.0), "{kind}: {i}");
        }
        let list = out.display_list(&fonts(), Rect::new(0.0, 0.0, 800.0, 600.0));
        let own = |c: &lean_paint::Command| matches!(c, lean_paint::Command::FillRect(_, c) if (c.r, c.g, c.b) == (1, 2, 3));
        assert!(list.commands().iter().any(own), "{kind}");
        // And it is known which styles are those of such blocks.
        let plain: Vec<bool> = out.derived.iter().filter(|(_, v)| **v != u32::MAX).map(|(k, v)| {
            let is = crate::build::is_plain(&out.derived, *v);
            assert_eq!(is, matches!(k.1, 13 | 14), "{kind}: {k:?}");
            is
        }).collect();
        assert!(plain.contains(&true), "{kind}");
    }
}

#[test]
fn nesting_is_not_exponential() {
    let start = std::time::Instant::now();
    for style in [
        "display:flex",
        "display:flex;flex-direction:column",
        "display:grid",
        "display:inline-flex;padding:1px",
        "display:table;height:100%",
        "display:grid;height:50%",
    ] {
        let open = format!("<div style='{style}'>").repeat(60);
        survives(&format!(
            "<!DOCTYPE html>{open}text {}",
            "</div>x".repeat(60)
        ));
    }
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn odd_documents() {
    for html in [
        "", "<", "<html>", "<body style='display:none'>x", "<html style='display:none'>x", "<html style='position:absolute;float:left'>x",
        "<table><tr><td colspan=999999999 rowspan=999999999>x<td></table>", "<table><caption>x</table>", "<table></table>", "<td>x",
        "<div style='width:1e30px;height:1e30px;margin:-1e30px;padding:1e30px'>x</div>",
        "<div style='font-size:0'>x y</div><div style='font-size:1e9px'>x</div><div style='line-height:-5;letter-spacing:-99px'>x y z</div>",
        "<div style='display:grid;grid-template-columns:repeat(9999,1px);grid-auto-rows:0'><p style='grid-row:9999/span 9999;grid-column:-9999'>x</div>",
        "<div style='display:grid;grid-template-columns:repeat(auto-fill,0px)'><p>x</div>",
        "<div style='display:flex;aspect-ratio:0;gap:1e30px'><p>x<p>y</div>",
        "<img style='aspect-ratio:1/0;width:1px'><img width=0 height=0><svg><g><text>x</svg><canvas></canvas><iframe></iframe><video></video>",
        "<div style='transform:scale(0)'>x</div><div style='transform:matrix(1e30,0,0,1e30,0,0)'>x</div>",
        "<div style='background:repeating-linear-gradient(1deg,red 0,blue 0) 0/0.001px 0.001px;height:99px'>x</div>",
        "<p style='text-indent:-9999px'>\u{202e}a\u{5d0}\u{0}\u{fffc}\u{ad}\t\u{2028}b</p><pre>\r\n\n\t\t</pre>",
        "<ol start=99999999999><li>x<li value=-2147483648>y</ol><ol reversed style='list-style:upper-roman'><li>x</ol>",
        "<span style='float:left'><span style='position:absolute'><td><br clear=all>x", "<select><optgroup><option></select><textarea>\n\n</textarea><fieldset><legend>x</fieldset>",
        "<div style='columns:3'>x</div><div style='position:sticky;top:0'>x</div>", "<tr style='position:relative'><td style='position:absolute'>x",
        "<div style='border-collapse:collapse;display:table'><div style='display:table-row;border:9px solid'></div></div>",
        "<span style='padding:9px'><div>x</div></span><span style='padding:9px'></span>",
    ] {
        survives(html);
        survives(&format!("<!DOCTYPE html>{html}"));
    }
}

#[test]
fn many_grid_items_and_floats() {
    survives(&format!(
        "<!DOCTYPE html><div style='display:grid'>{}</div>",
        "<p>x</p>".repeat(12_000)
    ));
    survives(&format!(
        "<!DOCTYPE html>{}",
        "<i style='float:left;width:9px;height:9px'></i>".repeat(20_000)
    ));
}

// ----- quotes, directions, small capitals, hyphens, legends, columns -----

#[test]
fn quotes_follow_depth_language_and_style() {
    let text = |html: &str| page(html).lines().concat();
    assert_eq!(
        text("<q>a<q>b</q></q>"),
        "\u{201C}a\u{2018}b\u{2019}\u{201D}"
    );
    assert_eq!(
        text("<p lang=de-AT><q>a<q>b</q></q>"),
        "\u{201E}a\u{201A}b\u{2018}\u{201C}"
    );
    // The last pair is used for everything deeper.
    let deep = "<p style=\"quotes:'<' '>' '(' ')'\"><q>a<q>b<q>c</q></q></q>";
    assert_eq!(text(deep), "<a(b(c))>");
    assert_eq!(text("<p style='quotes:none'><q>a</q>"), "a");
    // Switches of bahn.de have such a one to be there at all.
    let stray = "<style>p::before{content:close-quote}</style><p>a<p><q>b</q>";
    assert_eq!(text(stray), "a\u{201C}b\u{201D}");
}

#[test]
fn bdo_turns_letters_around() {
    // Where the parts of the text start, from left to right.
    let order = |html: &str| {
        let p = page(html);
        let t = &p.out.tree;
        let mut all: Vec<_> = t
            .frags
            .iter()
            .filter(|f| f.kind == FragKind::Text)
            .collect();
        all.sort_by(|a, b| a.x.total_cmp(&b.x));
        let text = |f: &&boxes::Frag| t.text[f.a as usize..(f.a + f.b) as usize].to_owned();
        all.iter().map(text).collect::<Vec<_>>()
    };
    assert_eq!(
        order("<bdo dir=rtl><i>one</i><b>two</b></bdo>"),
        ["two", "one"]
    );
    assert_eq!(
        order("<bdo dir=ltr><i>\u{5d0}</i><b>\u{5d1}</b></bdo>"),
        ["\u{5d0}", "\u{5d1}"]
    );
    // Glyphs of one run are turned, too: "i" is now right of "W".
    let first = |html: &str| {
        let list = page(html).paint();
        let run = &list.text_runs()[0];
        list.glyphs(run)[0].id
    };
    assert_eq!(first("<bdo dir=rtl>iW</bdo>"), first("W"));
    // An isolated part does not reorder what is around it.
    let isolated = "<span>\u{5d0}</span><bdi><i>1</i></bdi><b>\u{5d1}</b>";
    assert_eq!(order(isolated).len(), 3);
}

#[test]
fn small_capitals_are_smaller_capitals() {
    let w = |t: &str, s: &str| {
        let p = page(&format!("<span id=a style='{s}'>{t}</span>"));
        p.rect("a").width
    };
    let small = "font-variant:small-caps";
    assert!((w("abc", small) - w("ABC", "font-size:12.8px")).abs() < 0.3);
    assert!((w("ABC 12", small) - w("ABC 12", "")).abs() < 0.1);
    let mixed = w("A", "") + w("BC", "font-size:12.8px");
    assert!((w("Abc", small) - mixed).abs() < 1.0);
    let all = w("ABC", "font-size:12.8px");
    assert!((w("Abc", "font-variant-caps:all-small-caps") - all).abs() < 0.3);
    let mixed = w("A", "font-size:12.8px") + w("bc", "");
    assert!((w("Abc", "font-variant-caps:unicase") - mixed).abs() < 1.0);
}

#[test]
fn soft_hyphens_show_only_at_line_ends() {
    let p = page("<span id=a>co&shy;op</span>");
    assert!((p.rect("a").width - width("coop")).abs() < 0.6);
    let hyphens = |html: &str| {
        let p = page(html);
        let t = &p.out.tree;
        (t.lines.len(), t.frags.iter().filter(|f| f.hyphen).count())
    };
    let wide = width("extra-") + 1.0;
    let at = |w: f32, s: &str| hyphens(&format!("<p style='width:{w}px;{s}'>extra&shy;ordinary"));
    assert_eq!(at(wide.max(width("ordinary") + 1.0), ""), (2, 1));
    assert_eq!(at(700.0, ""), (1, 0));
    assert_eq!(at(wide, "hyphens:none").1, 0);
    // The narrowest width has room for the hyphen.
    let p = page("<div id=a style='width:min-content'>mmmm&shy;i</div>");
    assert!((p.rect("a").width - width("mmmm-")).abs() < 0.6);
}

#[test]
fn legends_sit_on_the_border() {
    let field = "margin:0;padding:5px;border:2px solid;width:300px";
    let p = page(&format!(
        "<fieldset id=f style='{field}'><legend id=l style='padding:0;width:80px'>x</legend>
         <div id=d style='height:10px'></div></fieldset>"
    ));
    p.at("l", [7.0, 0.0, 80.0, 20.0]);
    // Border, the rest of the legend, padding.
    p.at("d", [7.0, 25.0, 300.0, 10.0]);
    p.at("f", [0.0, 0.0, 314.0, 42.0]);
    // Only a first legend, and only in a fieldset, is special.
    let p = page("<div><legend id=l style='padding:0'>x</legend></div>");
    p.at("l", [0.0, 0.0, 800.0, 20.0]);
}

#[test]
fn columns_are_balanced() {
    // Empty blocks could be cut anywhere, which is for another test.
    let block = |id: &str| format!("<div id={id} style='height:40px;break-inside:avoid'></div>");
    let all: String = ["a", "b", "c", "d", "e"].map(block).concat();
    let p = page(&format!(
        "<div id=m style='column-count:3;column-gap:10px;width:320px'>{all}</div><p id=n style='margin:0'>x"
    ));
    p.at("a", [0.0, 0.0, 100.0, 40.0]);
    p.at("b", [0.0, 40.0, 100.0, 40.0]);
    p.at("c", [110.0, 0.0, 100.0, 40.0]);
    p.at("e", [220.0, 0.0, 100.0, 40.0]);
    p.at("m", [0.0, 0.0, 320.0, 80.0]);
    p.at("n", [0.0, 80.0, 800.0, 20.0]);
    // A width makes as many as fit.
    let p = page(&format!(
        "<div style='column-width:150px;column-gap:10px;width:320px'>{all}</div>"
    ));
    p.at("d", [165.0, 0.0, 155.0, 40.0]);
    // From right to left.
    let p = page(&format!(
        "<div style='columns:2;column-gap:10px;width:210px;direction:rtl'>{all}</div>"
    ));
    p.at("a", [110.0, 0.0, 100.0, 40.0]);
    p.at("d", [0.0, 0.0, 100.0, 40.0]);
}

#[test]
fn columns_cut_paragraphs_between_lines() {
    let p = page(
        "<div id=m style='columns:2;column-gap:10px;width:210px'><p id=p style='margin:0'>
         a<br>b<br>c<br><img id=i style='width:9px;height:9px'></div>",
    );
    p.at("m", [0.0, 0.0, 210.0, 40.0]);
    let i = p.rect("i");
    assert!(i.x == 110.0 && i.y >= 20.0 && i.y < 40.0, "{i:?}");
    let list = p.paint();
    let at: Vec<_> = list.text_runs().iter().map(|r| r.origin.x).collect();
    assert_eq!(at, [0.0, 0.0, 110.0]);
}

#[test]
fn pictures_of_split_inline_boxes_are_painted_once() {
    let w = width("wwww") + 25.0;
    let p = page(&format!(
        "<div style='width:{w}px'><a style='background:url(a-10x10.png) no-repeat right;padding-right:20px'>wwww wwww</a></div>"
    ));
    let list = p.paint();
    let mut clips = Vec::new();
    let mut seen = Vec::new();
    let mut add = |r: Rect, clips: &[Rect]| {
        let shown = clips
            .iter()
            .try_fold(r, |r, c| crate::paint_box::intersect(r, *c));
        seen.extend(shown.filter(|r| r.width > 0.1 && r.height > 0.1));
    };
    for c in list.commands() {
        match c {
            Command::PushClipRect(r) => clips.push(*r),
            Command::PopClip => drop(clips.pop()),
            Command::Image(i) => add(list.images()[*i as usize].dest, &clips),
            _ => {}
        }
    }
    assert!(seen.len() == 1 && seen[0].y >= 20.0, "{seen:?}");
}

#[test]
fn legends_in_columns_are_content() {
    let p = page(
        "<fieldset style='columns:2;margin:0;border:0;padding:0'><legend id=l>some words</legend>x</fieldset>",
    );
    assert!(p.rect("l").width > 100.0);
}

// ----- quirks mode -----

/// Lays out in quirks mode.
fn quirky(html: &str) -> Page {
    raw(&format!(
        "<style>body,td{{font:16px/20px sans-serif}}</style>{html}"
    ))
}

#[test]
fn quirky_margins_vanish_at_the_start() {
    let p = quirky(
        "<body id=b><div><p id=p>x</p></div><p id=q>y</p><table cellspacing=0 cellpadding=0><tr><td id=c><p id=r>z</td>
         <td id=d><p id=s style='margin:5px 0'>z</table>",
    );
    p.at("p", [8.0, 8.0, 784.0, 20.0]);
    p.at("q", [8.0, 44.0, 784.0, 20.0]);
    // Neither above nor below the paragraph, unless the page says so.
    assert_eq!(p.rect("c").height, 30.0);
    assert_eq!(p.rect("r").y, p.rect("c").y + 5.0);
    assert_eq!(p.rect("s").y, p.rect("d").y + 5.0);
    let p = page("<div style='overflow:hidden'><p id=p>x</p></div>");
    p.at("p", [0.0, 16.0, 800.0, 20.0]);
}

#[test]
fn quirky_heights() {
    // The body fills the window, and percentages see through `auto`.
    let p = quirky("<body id=b><div><div id=d style='height:50%'>x</div></div>");
    p.at("b", [8.0, 8.0, 784.0, 584.0]);
    assert_eq!(p.rect("d").height, 292.0);
    let p = page("<div id=b><div id=d style='height:50%'>x</div></div>");
    assert_eq!(p.rect("d").height, 20.0);
    let p = quirky("<body style='margin:0'><table id=t height=100% cellspacing=0><tr height=50><td id=a>x<tr><td id=c>y</table>");
    assert_eq!(p.rect("t").height, 600.0);
    assert_eq!(p.rect("a").height, 50.0);
    assert_eq!(p.rect("c").height, 550.0);
}

#[test]
fn quirky_lines_are_as_high_as_their_content() {
    let html = "<style>*{margin:0}td{padding:0;font-size:40px;line-height:50px}</style>
        <table cellspacing=0><tr><td id=c><img style='height:10px;width:10px'></table>";
    assert_eq!(quirky(html).rect("c").height, 10.0);
    assert!(page(html).rect("c").height >= 50.0);
}

#[test]
fn quirky_pictures_stick_together_in_cells() {
    let html = "<table width=1 cellspacing=0 cellpadding=0><tr><td id=a><img width=30 height=9><img width=30 height=9>
        <td id=b style='width:1px'><img width=30 height=9><img width=30 height=9></table>";
    let p = quirky(html);
    assert_eq!(p.rect("a").width, 60.0);
    assert_eq!(p.rect("b").width, 30.0);
    assert_eq!(page(html).rect("a").width, 30.0);
}

#[test]
fn body_margin_attributes() {
    let p = quirky("<body leftmargin=0 topmargin=3><div id=d>x");
    p.at("d", [0.0, 3.0, 800.0, 20.0]);
}

// ----- items, ratios, columns -----

#[test]
fn boxes_out_of_flow_end_anonymous_items() {
    let p = page(
        "<div style='display:grid;grid-template-columns:100px 1fr'><i>a</i>txt<b id=a style='position:absolute;right:3px'>x</b></div>
         <div style='display:flex;height:60px;align-items:center;justify-content:flex-end;position:relative'>text<b id=c style='position:absolute;width:10px;height:20px'></b></div>",
    );
    assert_eq!(p.rect("a").y, 0.0);
    p.at("c", [790.0, 40.0, 10.0, 20.0]);
}

#[test]
fn aspect_ratio_gives_a_width() {
    let p = page(
        "<style>.r{position:relative;width:400px;height:200px}.a{position:absolute}</style>
         <div id=a style='height:100px;aspect-ratio:2'>x</div>
         <div id=b style='float:left;height:50px;aspect-ratio:2'>x</div><div style='clear:both'></div>
         <div class=r><div class=a id=c style='top:0;bottom:0;aspect-ratio:1'>x</div></div>
         <div class=r><div class=a id=d style='inset:0;aspect-ratio:1'>x</div></div>
         <div class=r><div class=a id=e style='left:0;right:0;height:50px;aspect-ratio:1'>x</div></div>
         <div class=r><div class=a id=f style='top:0;bottom:0;width:50px;aspect-ratio:var(--none,1)'>x</div></div>",
    );
    p.at("a", [0.0, 0.0, 200.0, 100.0]);
    p.at("b", [0.0, 100.0, 100.0, 50.0]);
    p.at("c", [0.0, 150.0, 200.0, 200.0]);
    p.at("d", [0.0, 350.0, 400.0, 400.0]);
    p.at("e", [0.0, 550.0, 50.0, 50.0]);
    p.at("f", [0.0, 750.0, 50.0, 50.0]);
}

#[test]
fn single_transform_properties() {
    let list = page(
        "<div style='translate:10px 5px;scale:2;width:20px;height:20px;background:red'></div>",
    )
    .paint();
    let push = list.commands().iter().find_map(|c| match c {
        Command::PushTransform(i) => Some(*i),
        _ => None,
    });
    assert!(push.is_some());
}

const COLUMNS: &str =
    "<style>.c{column-count:3;width:300px;column-gap:0}.c *{margin:0}.h{height:30px}</style>";

#[test]
fn lines_that_stay_together_in_columns() {
    let first = |style: &str| {
        let p = page(&format!(
            "{COLUMNS}<div class=c style='line-height:20px;column-count:2;{style}'>\
             <div style='height:40px'></div>\
             <div>a<br>b<br>c<br>d<br><i id=e>e</i><br><i id=f>f</i></div></div>"
        ));
        let y = |id| p.rect(id).y;
        // How many lines are in the second column.
        ((y("e") / 20.0).round() + 1.0, y("f") - y("e"))
    };
    let of = |more: &str| first(&format!("height:120px;column-fill:auto;{more}"));
    assert_eq!(of(""), (1.0, 20.0));
    assert_eq!(of("orphans:5"), (5.0, 20.0));
    assert_eq!(of("orphans:1;widows:5"), (4.0, 20.0));
}

#[test]
fn everything_in_an_element_is_larger() {
    let html = |z: &str| {
        format!(
            "<style>body{{margin:0;font:10px/20px sans-serif}} #a{{{z};width:100px;padding:5px}}
             #b{{width:50%;height:10px;zoom:2}}</style>
             <div id=a><div id=b></div><i id=i style='display:inline-block;width:1em;height:3px'></i>
             <canvas id=c width=20 height=10></canvas></div><p id=n style='margin:0'>x"
        )
    };
    let p = page(&html("zoom:1.5"));
    p.at("a", [0.0, 0.0, 165.0, 75.0]);
    // Percentages are those of a room that is larger already.
    p.at("b", [7.5, 7.5, 75.0, 30.0]);
    let i = p.rect("i");
    assert_eq!((i.width, i.height), (15.0, 4.5));
    let c = p.rect("c");
    assert_eq!((c.width, c.height), (30.0, 15.0));
    assert_eq!(p.rect("n").height, 20.0);
    // Updates see it come, change and go.
    let doc = |z| lean_dom::parse_html(html(z).as_bytes(), None);
    let cx = lean_style::StyleContext::new(800.0, 600.0);
    let first = doc("zoom:1");
    let styles = lean_style::compute_styles(&first, &cx);
    let mut live = layout_document(
        &first,
        &styles,
        &fonts(),
        &NoImages,
        Size::new(800.0, 600.0),
    );
    for (z, w) in [
        ("zoom:1", 110.0),
        ("zoom:2", 220.0),
        ("zoom:.5", 55.0),
        ("zoom:1", 110.0),
    ] {
        let doc = doc(z);
        let styles = lean_style::compute_styles(&doc, &cx);
        let n = doc
            .descendants(doc.root())
            .find(|n| doc.attr(*n, lean_dom::atoms::ID) == Some("a"));
        let n = n.unwrap();
        live.update(&doc, &styles, &fonts(), &NoImages, &[Change::Inserted(n)]);
        assert_eq!(live.node_rect(n).unwrap().width, w, "{z}");
    }
}

/// More margin that is negative than there is float, or none of it at all.
#[test]
fn a_float_without_a_place_has_no_shape() {
    for side in ["left", "right"] {
        for shape in [
            "circle()",
            "polygon(0 0,100% 0,0 100%)",
            "border-box",
            "margin-box",
        ] {
            for more in [
                "margin:0 -100px 0 0",
                "margin:0 0 0 -100px",
                "margin:-100px 0",
                "margin:-100px",
                "width:0;height:0",
            ] {
                let p = page(&format!(
                    "<body style='margin:0;width:300px'>
                     <div style='float:{side};width:50px;height:50px;shape-outside:{shape};{more}'></div>
                     <b id=l style='display:inline-block;width:5px;height:5px'></b>"
                ));
                assert_eq!(p.rect("l").x, 0.0, "{side} {shape} {more}");
            }
        }
    }
}

#[test]
fn lines_follow_the_shape_of_a_float() {
    let html = |style: &str| {
        let lines: String = (0..6)
            .map(|i| {
                format!("<b id=l{i} style='display:inline-block;vertical-align:top;width:5px;height:20px'></b><br>")
            })
            .collect();
        format!(
            "<body style='margin:0;width:300px;font-size:0;line-height:20px'>
             <div style='float:left;width:100px;height:100px;{style}'></div>{lines}"
        )
    };
    let xs = |style: &str| -> Vec<f32> {
        let p = page(&html(style));
        (0..6).map(|i| p.rect(&format!("l{i}")).x.round()).collect()
    };
    assert_eq!(xs(""), [100.0, 100.0, 100.0, 100.0, 100.0, 0.0]);
    // The widest place in each line: 50 + sqrt(50² - 30²) is at 20 from the top.
    assert_eq!(
        xs("shape-outside:circle(50%)"),
        [90.0, 99.0, 100.0, 99.0, 90.0, 0.0]
    );
    assert_eq!(
        xs("border-radius:50%;shape-outside:border-box"),
        [90.0, 99.0, 100.0, 99.0, 90.0, 0.0]
    );
    // Half a circle has nothing in the last lines.
    assert_eq!(
        xs("shape-outside:inset(0 40% 60% 0)"),
        [60.0, 60.0, 0.0, 0.0, 0.0, 0.0]
    );
    let slope = "shape-outside:polygon(0 0,100px 0,0 100px)";
    assert_eq!(xs(slope), [100.0, 80.0, 60.0, 40.0, 20.0, 0.0]);
    // A margin goes around the shape, but not out of the float.
    let more = xs("shape-outside:inset(20px 50px 40px 0);shape-margin:10px");
    assert_eq!(more, [60.0, 60.0, 60.0, 60.0, 0.0, 0.0]);
    assert_eq!(xs("shape-outside:inset(0);shape-margin:10px")[0], 100.0);
    // Boxes with their own floats stay away from all of it, and floats, too.
    for own in ["overflow:hidden", "float:left"] {
        let p = page(&format!(
            "<body style='margin:0;width:300px'><div style='float:left;width:100px;height:100px;{slope}'></div>
             <div id=o style='{own};width:50px;height:50px;margin:0'></div>"
        ));
        assert_eq!(p.rect("o").x, 100.0, "{own}");
    }
}

#[test]
fn which_line_a_block_stands_on() {
    let y = |style: &str| {
        let p = page(&format!(
            "<div style='line-height:20px;font-size:16px'><i id=i>x</i><div style='display:inline-block;{style}'>\
             a<br>b<br>c</div></div>"
        ));
        p.rect("i").y
    };
    let last = y("");
    assert_eq!(y("baseline-source:last"), last);
    assert_eq!(y("baseline-source:first"), last - 40.0);
    assert_eq!(y("baseline-source:last;overflow:hidden"), last);
    assert!(y("overflow:hidden") > last);
}

#[test]
fn columns_break_where_told() {
    let p = page(&format!(
        "{COLUMNS}<div class=c><div class=h>x</div><div class=h id=a style='break-before:column'>x</div>
         <div class=h id=b style='page-break-after:always'>x</div><div class=h id=c>x</div></div>"
    ));
    // Without a gap, thirds of the width.
    p.at("a", [100.0, 0.0, 100.0, 30.0]);
    p.at("c", [200.0, 0.0, 100.0, 30.0]);
    let item =
        |i: u32| format!("<div id=i{i} style='break-inside:avoid'><div>a</div><div>b</div></div>");
    let p = page(&format!(
        "{COLUMNS}<div class=c>{}{}{}{}</div>",
        item(0),
        item(1),
        item(2),
        item(3)
    ));
    p.at("i1", [0.0, 40.0, 100.0, 40.0]);
    p.at("i2", [100.0, 0.0, 100.0, 40.0]);
    let p = page(&format!(
        "{COLUMNS}<div class=c id=c><div class=h>x</div><h3 id=h style='break-after:avoid'>x</h3><div class=h id=n>x</div></div>"
    ));
    assert_eq!(p.rect("h").x, p.rect("n").x);
}

/// What a forced break leaves above a box, also if it is of the first one in that.
#[test]
fn a_margin_stays_after_a_column_break() {
    for (inside, y) in [
        ("<div class=h id=a style='break-before:column;margin-top:10px'>x</div>", 10.0),
        ("<div style='break-before:column;margin-top:5px'><div class=h id=a style='margin-top:12px'>x</div></div>", 12.0),
        ("<div class=h id=a style='break-before:column;margin-top:-5px'>x</div>", 0.0),
    ] {
        let p = page(&format!("{COLUMNS}<div class=c><div class=h>x</div>{inside}</div>"));
        p.at("a", [100.0, y, 100.0, 30.0]);
    }
}

#[test]
fn column_fill_and_height() {
    let kids = "<div class=h>x</div><div id=b class=h>x</div><div id=c class=h>x</div>";
    let p = page(&format!(
        "{COLUMNS}<div class=c style='height:60px;column-fill:auto'>{kids}</div>"
    ));
    p.at("b", [0.0, 30.0, 100.0, 30.0]);
    p.at("c", [100.0, 0.0, 100.0, 30.0]);
    let p = page(&format!(
        "{COLUMNS}<div class=c style='height:60px'>{kids}</div>"
    ));
    p.at("b", [100.0, 0.0, 100.0, 30.0]);
}

#[test]
fn spanner_balances_only_the_preceding_row_with_auto_fill() {
    let p = page(&format!(
        "{COLUMNS}<div class=c style='height:200px;column-fill:auto'>
        <div class=h>x</div><div class=h id=a>x</div>
        <div id=s style='column-span:all;height:20px'></div>
        <div class=h>x</div><div class=h id=b>x</div></div>"
    ));
    p.at("a", [100.0, 0.0, 100.0, 30.0]);
    p.at("s", [0.0, 30.0, 300.0, 20.0]);
    p.at("b", [0.0, 80.0, 100.0, 30.0]);
}

#[test]
fn an_empty_block_is_cut_between_columns() {
    let p = page(&format!(
        "{COLUMNS}<div class=c id=c><div id=a style='height:90px;background:green'></div></div>"
    ));
    assert_eq!(p.rect("c").height, 30.0);
    p.at("a", [0.0, 0.0, 100.0, 30.0]);
    // The other two thirds of it are painted by the box around.
    assert_eq!(p.fills().iter().filter(|c| **c == (0, 128, 0)).count(), 3);
}

#[test]
fn flex_boxes_and_tables_are_cut_in_columns() {
    let kids = "<div id=a class=h></div><div id=b class=h></div><div id=d class=h></div>";
    let p = page(&format!(
        "{COLUMNS}<div class=c><div style='display:flex;flex-direction:column'>{kids}</div></div>"
    ));
    p.at("b", [100.0, 0.0, 100.0, 30.0]);
    p.at("d", [200.0, 0.0, 100.0, 30.0]);
    let p = page(&format!(
        "{COLUMNS}<div class=c><table style='width:100%;border-spacing:0'>
         <tr id=a style='height:30px'><td></td></tr><tr id=b style='height:30px'><td></td></tr>
         <tr id=d style='height:30px'><td></td></tr></table></div>"
    ));
    assert_eq!(p.rect("b").x, 100.0);
    assert_eq!(p.rect("d").y, 0.0);
}

#[test]
fn column_span_all() {
    for (open, close) in [("", ""), ("<section>", "</section>")] {
        let p = page(&format!(
            "{COLUMNS}<div class=c id=m>{open}<div class=h>x</div><div class=h id=a>x</div>
             <h2 id=s style='column-span:all;margin:10px 0;font:inherit'>x</h2><div class=h id=b>x</div>{close}<div class=h id=c>x</div></div><p id=n>"
        ));
        p.at("a", [100.0, 0.0, 100.0, 30.0]);
        p.at("s", [0.0, 40.0, 300.0, 20.0]);
        p.at("b", [0.0, 70.0, 100.0, 30.0]);
        p.at("c", [100.0, 70.0, 100.0, 30.0]);
        assert_eq!(p.rect("m").height, 100.0);
    }
    // Outside of columns the property does nothing.
    let p = page("<h2 id=s style='column-span:all;margin:10px 0;font:inherit;width:50px'>x</h2>");
    p.at("s", [0.0, 10.0, 50.0, 20.0]);
}

#[test]
fn backgrounds_without_a_size_fit_the_box() {
    let dest = |css: &str| {
        let list = page(&format!(
            "<div style='width:200px;height:50px;background:no-repeat {css}'></div>"
        ))
        .paint();
        let r = list.images()[0].dest;
        [r.x, r.y, r.width, r.height]
    };
    assert_eq!(dest("url(a-24x24r.png)"), [0.0, 0.0, 50.0, 50.0]);
    assert_eq!(dest("url(a-24x24r.png) center"), [75.0, 0.0, 50.0, 50.0]);
    assert_eq!(dest("url(a-24x24r.png) 0 0/20px"), [0.0, 0.0, 20.0, 20.0]);
    assert_eq!(
        dest("url(a-24x24r.png) 0 0/cover"),
        [0.0, 0.0, 200.0, 200.0]
    );
    assert_eq!(dest("url(a-24x24n.png)"), [0.0, 0.0, 200.0, 50.0]);
    assert_eq!(dest("url(a-24x24n.png) 0 0/20px"), [0.0, 0.0, 20.0, 50.0]);
    assert_eq!(dest("url(a-24x12.png)"), [0.0, 0.0, 24.0, 12.0]);
    assert_eq!(dest("url(a-24x12.png) 0 0/auto 6px"), [0.0, 0.0, 12.0, 6.0]);
}

#[test]
fn styled_markers() {
    let ink = |html: &str| {
        let list = page(html).paint();
        let run = &list.text_runs()[0];
        (
            (run.color.r, run.color.b),
            list.text_runs().len(),
            list.glyphs(run).len(),
        )
    };
    let sheet = "<style>li{color:blue}li::marker{color:red}.c::marker{content:'>> '}.n::marker{content:none}</style>";
    let red = (255, 0);
    assert_eq!(ink(&format!("{sheet}<ol><li>x")).0, red);
    assert_eq!(ink(&format!("{sheet}<ul><li class=c>x")).2, 3);
    assert_eq!(ink(&format!("{sheet}<ul><li class=n>x")).1, 1);
    let p = page(&format!(
        "{sheet}<ul style='list-style-position:inside'><li class=c>x"
    ));
    assert_eq!(p.lines()[0], ">> x");
}

#[test]
fn details_and_summary() {
    let p = page("<details id=d><summary id=s>more</summary>text<p id=p>x</details>");
    assert_eq!(p.rect("d").height, 20.0);
    assert!(p.out.node_rect(p.node("p")).is_none());
    // The triangle is a box in front of the text.
    let front = |p: &Page| p.paint().text_runs()[0].origin.x;
    assert!((front(&p) - 1.0594 * 16.0).abs() < 0.1, "{}", front(&p));
    let p = page("<details open id=d><summary id=s>more</summary>text<p id=p>x</details>");
    assert_eq!(p.rect("p").y, 56.0);
    assert!((front(&p) - 1.0594 * 16.0).abs() < 0.1, "{}", front(&p));
}

/// Menus are made of `<details>` whose contents have a `display` of their own.
#[test]
fn closed_details_hide_whatever_the_page_says() {
    let p = page("<style>p { display: flex; position: absolute }</style><details><summary>more</summary><p id=p>x</details>");
    assert!(p.out.node_rect(p.node("p")).is_none());
}

/// Tabs and switches: check boxes without their look, with a text or a knob from the page.
#[test]
fn contents_of_dressed_check_boxes() {
    let p = page(
        "<style>input { appearance: none; margin: 0; display: inline-flex; padding: 0 5px; border: 0 }
         #a::after { content: attr(aria-label) } #b::before { content: ''; width: 30px; height: 12px }</style>
         <input type=radio id=a aria-label=Preview><input type=checkbox id=b><input type=checkbox id=c>",
    );
    assert!(p.lines().iter().any(|l| l.contains("Preview")), "{:?}", p.lines());
    assert!(p.rect("a").width > 40.0, "{:?}", p.rect("a"));
    assert_eq!((p.rect("b").width, p.rect("b").height, p.rect("c").width), (40.0, 12.0, 10.0));
    let size = |p: &Page, id| (p.rect(id).width, p.rect(id).height);
    // Those that have their look have its size, whatever the page says of `auto`.
    let p = page("<style>#b { width: auto; height: auto } #c { appearance: none; width: 20px } #d { appearance: none; border: 1px solid; height: 6px }</style><input type=checkbox id=a><input type=checkbox id=b><input type=checkbox id=c><input type=radio id=d>");
    assert_eq!((size(&p, "a"), size(&p, "b")), ((13.0, 13.0), (13.0, 13.0)));
    assert_eq!(size(&p, "c"), (20.0, 0.0));
    assert_eq!(size(&p, "d"), (2.0, 6.0));
}

#[test]
fn background_image_after_a_shorthand_without_one() {
    let p = page("<style>div{background:white top right no-repeat;background-size:25px auto}div{background-image:url(a-24x24r.png)}</style><div style='height:50px'>x");
    assert_eq!(
        p.paint().images()[0].dest,
        Rect::new(775.0, 0.0, 25.0, 25.0)
    );
}

#[test]
fn quirky_lines_of_list_items() {
    let html = "<li id=a>x<br><span style='font-size:10px;line-height:10px'>y</span></li><p id=b style='margin:0'>x<br><span style='font-size:10px;line-height:10px'>y</span></p>";
    let p = quirky(html);
    assert_eq!(p.rect("b").height, 30.0);
    assert!(p.rect("a").height >= 40.0);
    // Line breaks count inside of inline elements.
    let p = quirky(
        "<div id=a><img width=9 height=9><br></div><div id=b><img width=9 height=9><b><br></b></div>",
    );
    assert_eq!(p.rect("a").height, 9.0);
    assert!(p.rect("b").height > 13.0);
}

#[test]
fn balanced_lines() {
    let text = "<p style='width:200px;margin:0;WRAP'>aaaa aaaa aaaa aaaa aaaa aaaa aaaa</p>";
    let lines = |css: &str| {
        let p = page(&text.replace("WRAP", css));
        let l = p.lines();
        l.iter().map(|l| l.trim_end().len()).collect::<Vec<_>>()
    };
    let plain = lines("");
    assert_eq!(plain.len(), 2);
    assert!(plain[0] > plain[1] + 5, "{plain:?}");
    let even = lines("text-wrap:balance");
    assert_eq!(even.len(), 2);
    assert!(even[0] - even[1] <= 5, "{even:?}");
    assert_eq!(lines("text-wrap:nowrap balance").len(), 1);
    // The box keeps its width, and centred lines their middle.
    let p =
        page("<div id=a style='text-wrap:balance;width:200px'>aaaa aaaa aaaa aaaa aaaa aaaa</div>");
    assert_eq!(p.rect("a").width, 200.0);
}

#[test]
fn vertical_lines_stand_on_their_side() {
    let p = page(
        "<style>*{margin:0;font:10px/20px sans-serif}</style>\
         <div id=a style='writing-mode:vertical-rl;padding:1px 2px 3px 4px'>\
         <span id=s>word</span><br><i id=t>two</i></div>\
         <div id=b style='writing-mode:vertical-lr;height:100px'><p id=c>one</p></div>\
         <span id=d style='writing-mode:sideways-lr;display:inline-block'>word</span>",
    );
    // As wide as its lines are high, and as high as the longest is long.
    let (a, s) = (p.rect("a"), p.rect("s"));
    assert_eq!(a.width, 2.0 * 20.0 + 6.0);
    assert!((a.height - s.height - 4.0).abs() < 0.1, "{a:?} {s:?}");
    // The first line is on the right.
    let at = |x: f32, y: f32| {
        let view = Rect::new(0.0, 0.0, 800.0, 600.0);
        let hit = p.out.hit_test(&p.doc, &fonts(), view, Point::new(x, y));
        hit.map(|h| h.node)
    };
    assert_eq!(at(4.0 + 30.0, 10.0), Some(p.node("s")));
    assert_eq!(at(4.0 + 10.0, 10.0), Some(p.node("t")));
    let b = p.rect("b");
    assert_eq!((b.width, b.height), (20.0, 100.0));
    assert_eq!(at(10.0, b.y + 95.0), Some(p.node("c")));
    let d = p.rect("d");
    assert!(d.width == 20.0 && d.height > 20.0, "{d:?}");
}

/// The four ways of vertical lines, as far from the left, or from the top for
/// what is along the lines, as `[rl, lr, sideways-rl, sideways-lr]`.
fn each_vertical(html: &str, id: &str, want: [[f32; 4]; 4]) {
    let modes = ["vertical-rl", "vertical-lr", "sideways-rl", "sideways-lr"];
    for (mode, want) in modes.iter().zip(want) {
        let html = html.replace("MODE", &format!("writing-mode:{mode}"));
        let r = page(&format!("<style>p{{margin:0}}</style>{html}")).rect(id);
        assert_eq!(
            [r.x, r.y, r.width, r.height],
            want,
            "{mode}: {id} in {html}"
        );
    }
}

#[test]
fn blocks_in_vertical_flows() {
    let html = "<div id=a style='MODE;width:200px;height:100px;padding:1px 2px 3px 4px'>\
        <p id=b style='block-size:20px;margin-block:5px 7px'></p>\
        <p id=c style='inline-size:50%;block-size:30px;margin-inline-start:10px'></p>\
        <p id=d style='width:40px;height:20px;margin:auto'></p></div>";
    each_vertical(html, "a", [[0.0, 0.0, 206.0, 104.0]; 4]);
    let rl = [179.0, 1.0, 20.0, 100.0];
    let lr = [9.0, 1.0, 20.0, 100.0];
    each_vertical(html, "b", [rl, lr, rl, lr]);
    let (rl, lr) = ([142.0, 11.0, 30.0, 50.0], [36.0, 11.0, 30.0, 50.0]);
    each_vertical(html, "c", [rl, lr, rl, [36.0, 41.0, 30.0, 50.0]]);
    let (rl, lr) = ([102.0, 41.0, 40.0, 20.0], [66.0, 41.0, 40.0, 20.0]);
    each_vertical(html, "d", [rl, lr, rl, lr]);
}

#[test]
fn boxes_with_vertical_lines_are_as_wide_as_those() {
    // Without a height, lines are as long as they need to be.
    let html = "<div id=a style='MODE'><p id=b style='inline-size:50px;block-size:30px'></p>\
        <p id=c style='block-size:20px'></p></div><p id=d style='height:1px'></p>";
    let (rl, lr) = ([20.0, 0.0, 30.0, 50.0], [0.0, 0.0, 30.0, 50.0]);
    each_vertical(html, "b", [rl, lr, rl, lr]);
    each_vertical(html, "a", [[0.0, 0.0, 50.0, 50.0]; 4]);
    each_vertical(html, "d", [[0.0, 50.0, 800.0, 1.0]; 4]);
    // They break at the end of the window, or where the container ends.
    let long = "<div style='SIZE'><div id=a style='MODE;font:10px/20px sans-serif'>\
        <i style='display:inline-block;inline-size:60px'></i>\
        <i style='display:inline-block;inline-size:60px'></i></div></div>";
    each_vertical(
        &long.replace("SIZE", "height:100px"),
        "a",
        [[0.0, 0.0, 40.0, 100.0]; 4],
    );
    // Percentages of a height that is not known refer to the window.
    let html = "<div id=a style='MODE;inline-size:50%'>x</div>";
    let p = page(&html.replace("MODE", "writing-mode:vertical-rl"));
    assert_eq!(p.rect("a").height, 300.0);
}

#[test]
fn flex_and_grid_in_vertical_flows() {
    let html = "<div style='MODE;display:flex;width:90px;height:100px;column-gap:10px'>\
        <p id=a style='flex:1'></p><p id=b style='flex:2;align-self:end;block-size:20px'></p></div>";
    let rl = [0.0, 0.0, 90.0, 30.0];
    each_vertical(html, "a", [rl, rl, rl, [0.0, 70.0, 90.0, 30.0]]);
    let (rl, lr) = ([0.0, 40.0, 20.0, 60.0], [70.0, 40.0, 20.0, 60.0]);
    each_vertical(html, "b", [rl, lr, rl, [70.0, 0.0, 20.0, 60.0]]);
    let html = "<div style='MODE;display:grid;width:90px;height:100px;gap:5px 10px;\
        grid-template:20px 30px / 1fr 2fr'><p></p><p id=a></p><p id=b style='grid-column:1/3'></p></div>";
    let (rl, lr) = ([70.0, 40.0, 20.0, 60.0], [0.0, 40.0, 20.0, 60.0]);
    each_vertical(html, "a", [rl, lr, rl, [0.0, 0.0, 20.0, 60.0]]);
    let (rl, lr) = ([35.0, 0.0, 30.0, 100.0], [25.0, 0.0, 30.0, 100.0]);
    each_vertical(html, "b", [rl, lr, rl, lr]);
    // As items, they are as wide as their lines.
    let html = "<div style='display:flex;height:60px'><div id=a style='MODE'><p style='block-size:25px'></p>\
        </div><p id=b style='flex:1'></p></div>";
    each_vertical(html, "a", [[0.0, 0.0, 25.0, 60.0]; 4]);
    each_vertical(html, "b", [[25.0, 0.0, 775.0, 60.0]; 4]);
}

#[test]
fn absolute_boxes_in_vertical_flows() {
    let html = "<div style='MODE;position:relative;width:200px;height:100px'>\
        <p id=a style='position:absolute;top:10px;left:20px;width:30px;height:40px'></p>\
        <p id=b style='position:absolute;inset-inline:10px 20px;inset-block-end:5px;block-size:15px'></p>\
        <p id=c style='position:fixed;right:0;bottom:0;width:10px;height:20px'></p></div>";
    each_vertical(html, "a", [[20.0, 10.0, 30.0, 40.0]; 4]);
    let (rl, lr) = ([5.0, 10.0, 15.0, 70.0], [180.0, 10.0, 15.0, 70.0]);
    each_vertical(html, "b", [rl, lr, rl, [180.0, 20.0, 15.0, 70.0]]);
    each_vertical(html, "c", [[790.0, 580.0, 10.0, 20.0]; 4]);
}

#[test]
fn letters_in_vertical_lines() {
    let long = |css: &str, text: &str| {
        let style = "font:16px/20px sans-serif;display:inline-block";
        let p = page(&format!("<div id=a style='{style};{css}'>{text}</div>"));
        let r = p.rect("a");
        (r.width, r.height)
    };
    let flat = long("", "ab");
    // Latin letters lie on their side, others stand upright.
    let side = long("writing-mode:vertical-rl", "ab");
    assert!(side.0 == 20.0 && (side.1 - flat.0).abs() < 0.1, "{side:?}");
    assert_eq!(long("writing-mode:vertical-rl", "日本").1, 32.0);
    let all = long("writing-mode:vertical-lr;text-orientation:upright", "ab c");
    let one = long("writing-mode:vertical-lr;text-orientation:upright", "a");
    assert_eq!(all.1, one.1 * 4.0);
    // Fonts without heights of their own give them the height of a line.
    let tall = long(
        "font:32px Helvetica;writing-mode:vertical-rl;text-orientation:upright",
        "ag",
    );
    assert_eq!(tall.1, 74.0);
    // Combined letters take the place of one, and only in vertical lines.
    let year = "平成<span style='text-combine-upright:all'>2026</span>年";
    assert_eq!(long("writing-mode:vertical-rl", year).1, 64.0);
    assert_eq!(
        long("writing-mode:vertical-rl;letter-spacing:2px", year).1,
        72.0
    );
    let plain = long("", "平成2026年").0;
    assert_eq!(long("", year).0, plain);
    // They are drawn together, turned back.
    let p = page("<div style='writing-mode:vertical-rl'>a日本</div>");
    let list = p.paint();
    assert_eq!(list.text_runs().len(), 2);
    let turned = |c: &&lean_paint::Command| match c {
        lean_paint::Command::PushTransform(i) => list.transforms()[*i as usize].b < -0.9,
        _ => false,
    };
    assert_eq!(list.commands().iter().filter(turned).count(), 1);
}

#[test]
fn vertical_pages() {
    let body = |mode: &str, more: &str| {
        page(&format!(
            "<style>p,body{{margin:0}}</style><body style='writing-mode:{mode}'>\
             <p id=a style='block-size:100px'></p><p id=b style='block-size:50px;height:30px'></p>{more}"
        ))
    };
    // The page begins on the right.
    let p = body("vertical-rl", "");
    p.at("a", [700.0, 0.0, 100.0, 600.0]);
    p.at("b", [650.0, 0.0, 50.0, 30.0]);
    let at = |p: &Page| (p.out.content_size().width, p.out.initial_scroll().x);
    assert_eq!(at(&p), (800.0, 0.0));
    // Long ones, too: the coordinates are positive, and what is seen first is
    // at the end.
    let p = body("vertical-rl", "<p id=c style='block-size:900px'></p>");
    assert_eq!(at(&p), (1050.0, 250.0));
    p.at("a", [950.0, 0.0, 100.0, 600.0]);
    p.at("c", [0.0, 0.0, 900.0, 600.0]);
    let p = body("vertical-lr", "<p id=c style='block-size:900px'></p>");
    assert_eq!(at(&p), (1050.0, 0.0));
    p.at("a", [0.0, 0.0, 100.0, 600.0]);
    // What the root element says does not count if there is a body.
    let p = page("<html style='writing-mode:vertical-rl'><body style='writing-mode:horizontal-tb;margin:0'><p id=a style='height:9px;margin:0'>");
    p.at("a", [0.0, 0.0, 800.0, 9.0]);
}

#[test]
fn boxes_with_vertical_lines_scroll_to_the_left() {
    let html = "<div id=a style='writing-mode:MODE;width:100px;height:50px;overflow:auto'>\
        <p id=b style='margin:0;block-size:300px'></p></div>";
    let mut p = page(&html.replace("MODE", "vertical-rl"));
    let id = p.node("a");
    let s = p.out.scroll_boxes()[0];
    assert!(s.scroll_x && s.content.width == 300.0, "{s:?}");
    p.out.scroll_to(id, Point::new(50.0, 0.0));
    assert_eq!(p.out.scroll_boxes()[0].offset, Point::new(0.0, 0.0));
    p.out.scroll_to(id, Point::new(-500.0, 0.0));
    assert_eq!(p.out.scroll_boxes()[0].offset, Point::new(-200.0, 0.0));
    let mut p = page(&html.replace("MODE", "vertical-lr"));
    let id = p.node("a");
    p.out.scroll_to(id, Point::new(500.0, 0.0));
    assert_eq!(p.out.scroll_boxes()[0].offset, Point::new(200.0, 0.0));
}

#[test]
fn absolute_boxes_stay_where_lines_begin() {
    let p = page(
        "<div style='direction:rtl;width:200px'><p style='margin:0'>\
         <b style='display:inline-block;width:50px'></b><i id=a style='position:absolute;width:20px'>x</i></p>\
         <p id=b style='position:absolute;width:30px'></p></div>",
    );
    assert_eq!((p.rect("a").x, p.rect("b").x), (130.0, 170.0));
}

#[test]
fn buttons_without_text_stand_on_the_line() {
    // As if their content were a line that ends at its lower edge.
    let p = page(
        "<div id=a style='font:10px/20px sans-serif'>x\
         <button style='height:50px;padding:4px;border:2px solid'></button></div>",
    );
    assert_eq!(p.rect("a").height, 50.0);
}

#[test]
fn summaries_have_triangles_that_do_not_move_the_line() {
    let high = |css: &str| {
        page(&format!(
            "<details><summary id=s style='font:32px/20px sans-serif;{css}'>x</summary>y</details>"
        ))
        .rect("s")
        .height
    };
    assert_eq!(high(""), high("list-style:none"));
}

#[test]
fn spanning_items_fill_rows_without_a_limit() {
    let p = page(
        "<div style='display:grid;grid-template-rows:repeat(6,min-content)'>
         <div id=a style='grid-row:2/-2;grid-column:1;height:700px'></div>
         <div id=b style='grid-row:3;grid-column:1;height:100px'></div>
         <div id=c style='grid-row:4;grid-column:1;height:30px'></div>
         <div id=d style='grid-row:4/-2;grid-column:1'></div>
         <div id=e style='grid-row:5/-1;grid-column:1;height:180px'></div></div>",
    );
    // Only the second row has no other item; it takes the rest.
    p.at("a", [0.0, 0.0, 800.0, 700.0]);
    p.at("b", [0.0, 480.0, 800.0, 100.0]);
    p.at("c", [0.0, 580.0, 800.0, 30.0]);
    p.at("d", [0.0, 580.0, 800.0, 120.0]);
    p.at("e", [0.0, 610.0, 800.0, 180.0]);
}

#[test]
fn containment_and_sizes() {
    let p = page(
        "<div id=a style='contain:layout'><p id=p>x</p><b id=b style='position:fixed;top:0;left:3px'>z</b></div>
         <div id=c style='contain:strict'>x</div>
         <div style='display:flex'><div id=d style='container-type:inline-size'><p>x</p></div></div>",
    );
    // Margins stay inside and the box holds fixed ones.
    assert_eq!(
        (p.rect("a").y, p.rect("p").y, p.rect("b").y),
        (0.0, 16.0, 0.0)
    );
    let (a, c, d) = (p.rect("a"), p.rect("c"), p.rect("d"));
    assert!(a.height > 40.0);
    assert_eq!((c.y, c.height), (a.height, 0.0));
    assert_eq!((d.y, d.width), (a.height, 0.0));
    assert!(d.height > 40.0);
}

#[test]
fn fields_as_large_as_their_content() {
    let sizes = |style: &str, tags: &[&str]| -> Vec<(f32, f32)> {
        let html: String = tags.iter().map(|t| format!("<p>{t}</p>")).collect();
        let style = format!("<style>input,textarea,select{{{style}}}</style>");
        let p = page(&(style + &html));
        let t = &p.out.tree;
        let all = t
            .boxes
            .iter()
            .filter(|b| b.kind == crate::boxes::Kind::Control);
        all.map(|b| (b.w, b.h)).collect()
    };
    let tags = [
        "<input>",
        "<input value=foo>",
        "<input placeholder='a long text that is wider than the field'>",
        "<textarea></textarea>",
        "<textarea>foo</textarea>",
        "<textarea>foo\nbar\nfoo</textarea>",
        "<select><option>a<option>something long</select>",
    ];
    let (fixed, s) = (sizes("", &tags), sizes("field-sizing:content", &tags));
    assert!(
        s[0].0 < s[1].0 && s[1].0 < fixed[1].0 && fixed[2].0 < s[2].0,
        "{s:?}"
    );
    assert!((0..3).all(|i| s[i].1 == fixed[i].1), "{s:?} {fixed:?}");
    assert!(s[3].0 < s[4].0 && s[3].1 == s[4].1 && s[4].1 < fixed[4].1 && fixed[5].1 < s[5].1);
    assert!(s[6].0 < fixed[6].0 && s[6].1 == fixed[6].1);
    let set = "field-sizing:content;width:60px;height:70px";
    assert_eq!(
        sizes(set, &tags[..6]),
        sizes("width:60px;height:70px", &tags[..6])
    );
}

#[test]
fn control_sizes() {
    let p = page(
        "<style>input,textarea{font-size:10px}</style><input id=a size=10><input id=b size=20>
         <button id=c style='padding:3px;border:0'>Go</button><button id=d>Go</button>
         <select id=e><option>One</select><select id=f style='appearance:none'><option>One</select>",
    );
    let w = |id| p.rect(id).width;
    // Every letter counts the same, plus something once.
    let x = (w("b") - w("a")) / 10.0;
    assert!(x == x.round() && x > 3.0);
    assert!(w("a") >= 10.0 * x + 6.0 && w("a") < 11.0 * x + 14.0);
    assert!((w("d") - w("c") - 10.0).abs() < 0.01);
    assert!((w("e") - w("f") - 16.0).abs() < 0.01);
}

#[test]
fn align_content_of_blocks() {
    let p = page(
        "<div style='height:60px;align-content:center'><div id=a style='height:20px'></div></div>
         <div style='height:60px;align-content:end'><p id=b>x</p></div>
         <div style='height:10px;align-content:end'><div id=c style='height:20px'></div></div>",
    );
    assert_eq!((p.rect("a").y, p.rect("b").y), (20.0, 84.0));
    assert_eq!(p.rect("c").y, 120.0);
}

#[test]
fn floats_after_a_word_that_leaves_no_room() {
    let p = page(
        "<div style='width:300px'><div id=a>aaaa bbbb cccc dddd eeee <b id=t style='display:inline-block;width:40px'></b
         ><i id=f style='float:right;width:80px'>q</i></div></div>",
    );
    let text = page(
        "<div style='width:300px'><div id=a>aaaa bbbb cccc dddd eeee <b id=t>fffff</b><i id=f
         style='float:right;width:80px'>q</i></div></div>",
    );
    for p in [p, text] {
        assert_eq!((p.rect("a").height, p.rect("f").y), (20.0, 20.0));
    }
}

#[test]
fn isolated_boxes_are_below_their_negative_layers() {
    let p = page(&format!(
        "<div style='isolation:isolate;{BOX}red'><div style='position:relative;z-index:-1;{BOX}blue'></div></div>"
    ));
    assert_eq!(p.fills(), [RED, BLUE]);
}

#[test]
fn clip_path_inset_cuts_painting_and_hits() {
    let p = page(&format!(
        "<div id=a style='clip-path:inset(5px 25% 0 round 2px);{BOX}red'></div>"
    ));
    let list = p.paint();
    let clip = list.commands().iter().find_map(|c| match c {
        Command::PushClipRoundedRect(i) => Some(list.rounded_rects()[*i as usize].rect),
        _ => None,
    });
    let a = p.rect("a");
    assert_eq!(clip, Some(Rect::new(a.x + 5.0, a.y + 5.0, 10.0, 15.0)));
}

#[test]
fn clip_path_shapes() {
    let clip = |shape: &str| {
        let p = page(&format!(
            "<div id=a style='width:40px;height:20px;background:red;clip-path:{shape}'></div>"
        ));
        let list = p.paint();
        let clip = list.commands().iter().find_map(|c| match c {
            Command::PushClipRoundedRect(i) => {
                let c = list.rounded_rects()[*i as usize];
                Some((c.rect, c.radii.top_left))
            }
            // Square corners.
            Command::PushClipRect(r) => Some((*r, (0.0, 0.0))),
            _ => None,
        });
        clip.map(|(r, c)| ([r.x, r.y, r.width, r.height], c))
    };
    assert_eq!(
        clip("circle()"),
        Some(([10.0, 0.0, 20.0, 20.0], (10.0, 10.0)))
    );
    assert_eq!(
        clip("circle(5px at 0 100%)"),
        Some(([-5.0, 15.0, 10.0, 10.0], (5.0, 5.0)))
    );
    assert_eq!(
        clip("circle(farthest-side at left)"),
        Some(([-40.0, -30.0, 80.0, 80.0], (40.0, 40.0)))
    );
    assert_eq!(
        clip("ellipse(50% 25%)"),
        Some(([0.0, 5.0, 40.0, 10.0], (20.0, 5.0)))
    );
    assert_eq!(
        clip("ellipse(at 10px 5px)"),
        Some(([0.0, 0.0, 20.0, 10.0], (10.0, 5.0)))
    );
    assert_eq!(clip("path('M0 0h1')"), None);
    assert_eq!(
        clip("rect(5px 30px auto 25%)"),
        Some(([10.0, 5.0, 20.0, 15.0], (0.0, 0.0)))
    );
    assert_eq!(
        clip("xywh(5px 10% 50% 10px round 2px)"),
        Some(([5.0, 2.0, 20.0, 10.0], (2.0, 2.0)))
    );
}

#[test]
fn clip_path_polygons() {
    let html = "<body style='margin:0'><div id=a style='width:40px;height:20px;background:red;clip-path:polygon(evenodd, 0 0, 100% 0, 0 20px)'></div>";
    let p = page(html);
    let list = p.paint();
    assert!(list
        .commands()
        .iter()
        .any(|c| matches!(c, Command::PushClipPath(0))));
    let part = &list.clip_paths()[0].parts[0];
    assert_eq!(
        (part.path.points.as_slice(), part.even_odd),
        (&[[0.0, 0.0], [40.0, 0.0], [0.0, 20.0]][..], true)
    );
    let hit = |x, y| {
        p.out
            .hit_test(
                &p.doc,
                &fonts(),
                Rect::new(0.0, 0.0, 800.0, 600.0),
                Point::new(x, y),
            )
            .map(|h| h.node)
    };
    assert_eq!(hit(5.0, 5.0), Some(p.node("a")));
    assert_ne!(hit(35.0, 15.0), Some(p.node("a")));
}

#[test]
fn clip_path_paths() {
    let p = page("<body style='margin:10px'><div id=a style='width:40px;height:20px;background:red;clip-path:path(evenodd,\"M0,0h20v20h-20z m5 5h10v10h-10z\")'></div>");
    let list = p.paint();
    let part = &list.clip_paths()[0].parts[0];
    assert!(part.even_odd && part.path.points.len() > 7);
    let hit = |x, y| {
        let port = Rect::new(0.0, 0.0, 800.0, 600.0);
        let hit = p.out.hit_test(&p.doc, &fonts(), port, Point::new(x, y));
        hit.is_some_and(|h| h.node == p.node("a"))
    };
    assert!(hit(12.0, 12.0) && !hit(20.0, 20.0) && !hit(35.0, 12.0));
}

#[test]
fn borders_in_two_tones() {
    let p = page("<div style='border:4px inset #808080;height:9px'></div>");
    let list = p.paint();
    let sides = list.commands().iter().find_map(|c| match c {
        Command::Border(i) => Some(list.borders()[*i as usize].sides),
        _ => None,
    });
    let tones = sides.map(|s| s.map(|s| s.color.r));
    assert_eq!(tones, Some([44, 212, 212, 44]));
}

#[test]
fn tables_grow_beyond_their_height() {
    let p = page(
        "<style>body{margin:0;font:16px/20px sans-serif}p{margin:0}</style>
         <table id=a cellspacing=0 cellpadding=0 style='height:20px'><tr><td>x<br>y<br>z</table>
         <p id=b>after</p>
         <table id=c cellspacing=0 cellpadding=0 style='height:200px'><caption>c<tr><td>x</table>
         <p id=d>after</p>",
    );
    let rect = |id: &str| {
        let mut all = p.doc.descendants(p.doc.root());
        let node = all.find(|n| p.doc.attr_by_name(*n, "id") == Some(id));
        let r = p.out.node_rect(node.unwrap()).unwrap();
        (r.y, r.height)
    };
    assert_eq!((rect("a"), rect("b")), ((0.0, 60.0), (60.0, 20.0)));
    assert_eq!((rect("c"), rect("d")), ((80.0, 220.0), (300.0, 20.0)));
}

/// Items with a ratio are not smaller than their content, unless they cut it
/// off or say how small they can be.
#[test]
fn items_with_a_ratio_grow_with_their_content() {
    let p = page(
        "<style>p{margin:0;width:70px;height:50px} .r{width:100px;aspect-ratio:5}</style>
         <div style='display:flex;align-items:start'><div class=r id=a><p></p></div>
         <div class=r id=b style='overflow:hidden'><p></p></div>
         <div class=r id=c style='max-height:30px'><p></p></div>
         <div class=r id=d style='min-height:0'><p></p></div>
         <div class=r id=e style='width:300px'><p></p></div></div>
         <div style='display:grid;justify-items:start;align-items:start'>
         <div id=f style='height:20px;aspect-ratio:1'><p></p></div>
         <div class=r id=g><p></p></div></div>",
    );
    p.at("a", [0.0, 0.0, 100.0, 50.0]);
    p.at("b", [100.0, 0.0, 100.0, 20.0]);
    p.at("c", [200.0, 0.0, 100.0, 30.0]);
    p.at("d", [300.0, 0.0, 100.0, 20.0]);
    p.at("e", [400.0, 0.0, 300.0, 60.0]);
    p.at("f", [0.0, 60.0, 70.0, 20.0]);
    p.at("g", [0.0, 80.0, 100.0, 50.0]);
}

/// A width that comes from the height by a ratio is at least that of the
/// content, also in the size of the content of what is around.
#[test]
fn widths_by_a_ratio_are_not_smaller_than_the_content() {
    let p = page(
        "<style>p{margin:0;width:100px;height:9px} .r{height:40px;aspect-ratio:1/2} .f{width:fit-content}</style>
         <div class=r id=a><p></p></div>
         <div class=f id=b><div class=r style='width:100%'><p></p></div></div>
         <div class=f id=c><div class=r><p></p></div></div>
         <div class=r id=d style='min-width:0'><p></p></div>
         <div class=r id=e style='max-width:60px'><p></p></div>
         <div class=r id=f style='overflow:hidden'><p></p></div>
         <div class=r id=g style='position:absolute'><p></p></div>",
    );
    for (i, (id, w)) in [
        ("a", 100.0),
        ("b", 100.0),
        ("c", 100.0),
        ("d", 20.0),
        ("e", 60.0),
        ("f", 20.0),
        ("g", 100.0),
    ]
    .into_iter()
    .enumerate()
    {
        p.at(id, [0.0, 40.0 * i as f32, w, 40.0]);
    }
}

/// The rows of a table that its container makes higher leave room for the
/// captions.
#[test]
fn stretched_tables_have_room_for_captions() {
    let p = page(
        "<style>body{margin:0;font:16px/20px sans-serif} div{display:flex;height:200px}</style>
         <div><table id=a cellspacing=0 cellpadding=0><caption>c<tr><td id=b>x</table>
         <table id=c cellspacing=0 cellpadding=0><caption style='caption-side:bottom'>c<caption>d
         <tr><td id=d>x</table></div>",
    );
    let rect = |id: &str| {
        let mut all = p.doc.descendants(p.doc.root());
        let node = all.find(|n| p.doc.attr_by_name(*n, "id") == Some(id));
        let r = p.out.node_rect(node.unwrap()).unwrap();
        (r.y, r.height)
    };
    assert_eq!((rect("a"), rect("b")), ((0.0, 200.0), (20.0, 180.0)));
    assert_eq!((rect("c"), rect("d")), ((0.0, 200.0), (20.0, 160.0)));
}

#[test]
fn containers_settle() {
    let html = "<!doctype html><style>
        body{margin:0} .o{container-type:inline-size;padding:0 50px;border:0 solid;border-width:0 10px}
        .i{container:in / size;height:100px;width:50%} p{margin:0;height:10px} i{display:block;width:25cqw;height:50cqh}
        @container (min-width:600px){.i{width:300px}}
        @container in (width = 300px){p{height:30px}}
        @container (min-width:1px) and (max-width:299px){p{height:90px}}
        </style><div class=o><div class=i><p id=p></p><i id=i></i></div></div><i id=n></i>";
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let cx = |w: f32| lean_style::StyleContext::new(w, 600.0);
    let sheets = lean_style::collect_sheets(&doc, &cx(800.0));
    let fonts = FontContext::new();
    let mut styles = lean_style::compute_styles_with(&doc, &cx(800.0), &sheets);
    let mut heights = Vec::new();
    for w in [800.0, 500.0] {
        styles.restyle(&doc, &cx(w), &sheets, &[]);
        let mut page = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(w, 600.0));
        let mut passes = 0;
        let changed = settle_containers(
            &mut page,
            &mut styles,
            &fonts,
            |styles, sizes| styles.resize_containers(&doc, &cx(w), &sheets, sizes),
            |page, styles, changes| {
                page.update(&doc, styles, &fonts, &NoImages, changes);
                passes += 1;
            },
        );
        assert!(changed && passes <= 2);
        let rect = |id: &str| {
            let mut all = doc.descendants(doc.root());
            let node = all
                .find(|n| doc.attr_by_name(*n, "id") == Some(id))
                .unwrap();
            page.node_rect(node).unwrap()
        };
        let (p, i, n) = (rect("p"), rect("i"), rect("n"));
        heights.push((p.height, i.width, i.height, n.width));
        // And it stays like this.
        let again = styles.resize_containers(&doc, &cx(w), &sheets, &page.container_sizes(&fonts));
        assert_eq!(again.restyled, 0);
    }
    assert_eq!(
        heights,
        [(30.0, 75.0, 50.0, 200.0), (90.0, 47.5, 50.0, 125.0)]
    );
}

#[test]
fn columns_count_for_the_width_of_their_box() {
    let p = page(
        "<style>.f{float:left;clear:both} b{display:block;width:40px;height:9px}</style>
         <div id=a class=f style='columns:2;column-gap:10px'><b></b></div>
         <div id=b class=f style='columns:100px'><b></b></div>
         <div id=c class=f style='columns:3 100px;column-gap:0'><b></b></div>
         <div id=d class=f style='columns:2;column-gap:0'><b></b><p style='column-span:all;width:200px'></p></div>
         <div id=e class=f style='columns:100px;width:min-content'><b></b></div>",
    );
    let w = |id: &str| p.rect(id).width;
    let all = ["a", "b", "c", "d", "e"].map(w);
    assert_eq!(all, [90.0, 100.0, 300.0, 200.0, 40.0]);
}

/// Pixels of the page in rows of 100, and in one piece.
fn pictures(p: &Page) -> [Vec<u8>; 2] {
    let images = lean_paint::ImageStore::new(1024);
    let draw = |y: f32, h: f32| {
        let list = p.out.display_view(
            &fonts(),
            &View {
                viewport: Rect::new(0.0, 0.0, 800.0, 600.0),
                clip: Rect::new(0.0, y, 800.0, h),
                fixed: true,
            },
        );
        let (w, h) = (300, h as u32);
        let white = Color::rgb(255, 255, 255);
        let out = lean_paint::render(&list, &images, &fonts(), w, h, 1.0, white);
        out.unwrap().data().to_vec()
    };
    let rows = (0..3).flat_map(|i| draw(i as f32 * 100.0, 100.0));
    [rows.collect(), draw(0.0, 300.0)]
}

#[test]
fn effects_reach_over_the_edges_of_tiles() {
    let p = page(
        "<style>div{position:absolute;width:60px}</style>
         <div style='left:10px;top:70px;height:60px;background:red;filter:blur(8px)'></div>
         <div style='left:90px;top:40px;height:40px;background:blue;filter:drop-shadow(0 60px 6px lime) hue-rotate(20deg)'></div>
         <div style='left:180px;top:60px;height:30px;background:red'></div>
         <div style='left:180px;top:80px;height:90px;border-radius:9px;backdrop-filter:blur(9px)'></div>
         <div style='left:10px;top:180px;height:40px;background:yellow'></div>
         <div style='left:30px;top:190px;height:40px;background:cyan;mix-blend-mode:multiply'></div>
         <div style='left:120px;top:180px;height:40px;background:red;-webkit-mask:linear-gradient(red,transparent)'></div>
         <div style='left:200px;top:180px;height:40px;background:red;padding:5px;-webkit-mask:linear-gradient(red 0 0) content-box,linear-gradient(red 0 0);-webkit-mask-composite:xor;mask-composite:exclude'></div>",
    );
    let [rows, whole] = pictures(&p);
    let far = |(a, b): (&u8, &u8)| a.abs_diff(*b) > 1;
    assert_eq!(rows.iter().zip(&whole).position(far), None);
    let px = |x: usize, y: usize| {
        let i = (y * 300 + x) * 4;
        [whole[i], whole[i + 1], whole[i + 2]]
    };
    let red = |c: [u8; 3]| c[0] == 255 && (1..255).contains(&c[1]);
    assert!(red(px(5, 100)) && px(40, 100)[1] < 40, "{:?}", px(5, 100));
    // The shadow of the blue box, turned with it.
    assert!(
        px(120, 120)[1] > 200 && px(120, 120)[0] < 120,
        "{:?}",
        px(120, 120)
    );
    assert_eq!(px(200, 70), [255, 0, 0]);
    // The red below is smeared inside of the box above it, not outside.
    assert!(
        red(px(200, 95)) && px(200, 160) == [255; 3],
        "{:?}",
        px(200, 95)
    );
    assert_eq!(
        (px(20, 200), px(50, 200), px(80, 200)),
        ([255, 255, 0], [0, 255, 0], [0, 255, 255])
    );
    assert!(px(150, 182)[1] < 20 && px(150, 217)[1] > 230);
    assert_eq!((px(202, 200), px(230, 200)), ([255, 0, 0], [255; 3]));
}

#[test]
fn effects_are_layers_with_the_right_size() {
    let p = page(
        "<div style='filter:drop-shadow(0 500px red);height:9px'>x</div>
         <div style='isolation:isolate'><p style='mix-blend-mode:screen'>x</p></div>
         <div style='filter:url(#f)'>x</div>",
    );
    let kinds = |list: &DisplayList| {
        let of = |c: &Command| match c {
            Command::PushFilter(i) => Some(format!("{:?}", list.filters(*i).len())),
            Command::PushBlend(m) => Some(format!("{m:?}")),
            _ => None,
        };
        list.commands().iter().filter_map(of).collect::<Vec<_>>()
    };
    assert_eq!(kinds(&p.paint()), ["1", "Normal", "Screen"]);
    let below = Rect::new(0.0, 480.0, 800.0, 100.0);
    assert_eq!(kinds(&p.out.display_list(&fonts(), below)), ["1"]);
}

/// Asking often, and asking about transformed boxes.
#[test]
fn places_of_elements() {
    let p = page(
        "<body style='margin:0'><div id=a style='width:100px;height:50px;transform:translateX(30px) scale(2)'>\
         <p id=b style='margin:0;width:20px;height:10px;padding:1px 2px;border:3px solid;transform:translateY(5px)'></p></div>\
         <div id=c style='display:none'></div><p id=d>x",
    );
    let mut index = BoxIndex::default();
    for _ in 0..8 {
        assert!(p
            .out
            .element_box(&fonts(), p.node("c"), &mut index)
            .is_none());
        let b = p
            .out
            .element_box(&fonts(), p.node("b"), &mut index)
            .unwrap();
        assert_eq!(
            (b.size, b.border, b.padding),
            (Size::new(30.0, 18.0), [3.0; 4], [1.0, 2.0, 1.0, 2.0])
        );
        let at = |id: &str, index: &mut BoxIndex| {
            let own = p.out.node_rect(p.node(id)).unwrap();
            let r = p.out.transformed(p.node(id), own, index);
            (own.x, own.y, r.x, r.y, r.width, r.height)
        };
        assert_eq!(at("a", &mut index), (0.0, 0.0, -20.0, -25.0, 200.0, 100.0));
        assert_eq!(at("b", &mut index), (0.0, 0.0, -20.0, -15.0, 60.0, 36.0));
        let d = at("d", &mut index);
        assert_eq!((d.0, d.1), (d.2, d.3));
    }
    assert!(index.memory_usage() > 0);
}

#[test]
fn pretty_lines_do_not_leave_one_word() {
    let words = |style: &str| {
        let words = "aaaa ".repeat(9);
        let p = page(&format!(
            "<p style='{style};width:19.5ch;font:16px monospace'>{words}</p>"
        ));
        let count = |l: &String| l.split_whitespace().count();
        p.lines().iter().map(count).collect::<Vec<_>>()
    };
    assert_eq!(words(""), [4, 4, 1]);
    assert_eq!(words("text-wrap:pretty"), [4, 3, 2]);
    assert_eq!(words("text-wrap:pretty;text-indent:3ch"), [3, 4, 2]);
}

#[test]
fn counters_can_be_set() {
    let p = page("<style>#q::before{content:counter(a)}</style><div style='counter-reset:a 5'><p style='counter-increment:a;counter-set:a 9'></p><p id=q></p></div>");
    assert_eq!(p.lines(), ["9"]);
}

#[test]
fn hidden_content_has_no_boxes() {
    let p = page(
        "<style>p{height:100px;margin:0}</style>
         <div id=a style='content-visibility:hidden;border:1px solid'><p id=x></p></div>
         <div id=b style='content-visibility:hidden;contain-intrinsic-size:70px 30px;float:left'><p></p></div>
         <span id=c style='content-visibility:hidden'><b id=y>not for these</b></span>
         <div id=d style='contain:size;contain-intrinsic-size:auto 9px;display:inline-grid'><p></p></div>
         <div id=e style='content-visibility:auto'><p></p></div>",
    );
    p.at("a", [0.0, 0.0, 800.0, 2.0]);
    p.at("b", [0.0, 2.0, 70.0, 30.0]);
    assert!(p.out.node_rect(p.node("x")).is_none());
    assert!(p.out.node_rect(p.node("y")).is_some());
    let d = p.rect("d");
    assert_eq!((d.width, d.height), (9.0, 9.0));
    assert_eq!(p.rect("e").height, 100.0);
}

#[test]
fn only_what_is_near_is_laid_out() {
    let style = "section{content-visibility:auto;contain-intrinsic-size:auto 100px}p{height:250px;margin:0}";
    let section = |i| format!("<section id=s{i}><p id=p{i}></p></section>");
    let html: String = (0..100).map(section).collect();
    let html = format!("<!DOCTYPE html><style>body{{margin:0}}{style}</style><body>{html}");
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
    let fonts = fonts();
    let near = |y| Rect::new(0.0, y, 800.0, 600.0);
    let size = Size::new(800.0, 600.0);
    let out = layout_near(&doc, &styles, &fonts, &NoImages, size, near(0.0), &[]);
    let mut p = Page { doc, out };
    let shown = |p: &Page| {
        let is = |i: &usize| p.out.node_rect(p.node(&format!("p{i}"))).is_some();
        (0..100).filter(is).collect::<Vec<_>>()
    };
    let first = shown(&p);
    assert!(
        first.len() < 8 && first.starts_with(&[0, 1, 2]),
        "{first:?}"
    );
    // Some were shown before those above them had their size.
    let seen = (p.out.content_size().height - 10_000.0) / 150.0;
    assert!(seen >= first.len() as f32 && seen < 8.0 && seen.fract() == 0.0);
    use lean_style::ContentVisibility::Auto;
    let by = |p: &Page, id: &str| p.out.skipped_by(&p.doc, &styles, p.node(id));
    assert_eq!(by(&p, "p50"), Some((p.node("s50"), Auto)));
    assert_eq!((by(&p, "s50"), by(&p, "p0")), (None, None));
    // They remember how high they were.
    let far = [p.node("p3")];
    let doc = &p.doc;
    p.out
        .show_near(doc, &styles, &fonts, &NoImages, near(8000.0), &far);
    let seen = shown(&p);
    assert!(seen.len() < 9 && seen[0] == 3 && seen[1] > 50, "{seen:?}");
    assert_eq!(p.rect("s1").y, 250.0);
    let doc = &p.doc;
    let again = p
        .out
        .show_near(doc, &styles, &fonts, &NoImages, near(8000.0), &far);
    assert_eq!(again, Updated::Nothing);
}

#[test]
fn counters_stay_in_contained_boxes() {
    let p = page("<style>body{counter-reset:a 5}i::before{content:counter(a)}i{display:block}b{counter-increment:a}</style>
        <div style='contain:style'><b></b><i></i></div><i></i>");
    assert_eq!(p.lines(), ["1", "5"]);
}

#[test]
fn vertical_boxes_without_content_are_as_large_as_told() {
    let p = page(
        "<style>div{writing-mode:vertical-lr;content-visibility:hidden}</style>\
         <div id=a style='contain-intrinsic-size:50px 70px;height:80px'>some words</div>\
         <div id=b style='contain-intrinsic-size:50px 70px;display:flex'>some words</div>\
         <div id=c>some words</div>",
    );
    let size = |id| (p.rect(id).width, p.rect(id).height);
    assert_eq!(size("a"), (50.0, 80.0));
    assert_eq!(size("b"), (50.0, 70.0));
    assert_eq!(size("c"), (0.0, 0.0));
}

/// An atom has to fit beside floats that start further down.
#[test]
fn high_boxes_beside_low_floats() {
    let atom = "<b style='display:inline-block;width:100px;height:50px;vertical-align:top'";
    let p = page(&format!(
        "<div style='width:400px'><div style='float:left;width:250px;height:75px'></div>\
         <div style='float:right;width:250px;height:75px'></div>{atom}></b> {atom} id=x></b></div>"
    ));
    p.at("x", [0.0, 75.0, 100.0, 50.0]);
}

#[test]
fn collapsed_rows_take_no_space() {
    let p = page(
        "<table style='border-spacing:10px'><tr style='visibility:collapse'><td>a\
         <tr id=x><td style='height:40px;padding:0;width:30px'></table>",
    );
    p.at("x", [10.0, 10.0, 30.0, 40.0]);
}

#[test]
fn text_indent_from_the_right() {
    let p = page(
        "<div style='direction:rtl;text-indent:50px;width:200px'>\
         <b id=x style='display:inline-block;width:20px;height:9px'></b></div>",
    );
    assert_eq!(p.rect("x").x, 130.0);
}

/// Without a `viewBox` only the attributes say how large it is.
#[test]
fn natural_sizes_of_svg() {
    let of = |attrs: &str, style: &str| {
        let p = page(&format!(
            "<div style='{style}'><svg id=x style='display:block' {attrs}></svg></div>"
        ));
        let r = p.rect("x");
        [r.width, r.height]
    };
    assert_eq!(of("", ""), [300.0, 150.0]);
    assert_eq!(of("viewBox='0 0 4 1'", "width:80px"), [80.0, 20.0]);
    assert_eq!(of("viewBox='0 0 4 1'", "width:max-content"), [0.0, 0.0]);
    assert_eq!(
        of("viewBox='0 0 4 1' height=40", "width:80px"),
        [160.0, 40.0]
    );
}

/// Blocks that are taken out of a line would have been below it, floats only
/// stick out of their block where nothing is in the way.
#[test]
fn blocks_out_of_lines_and_wide_floats() {
    let page = |body: &str| page(&format!("<style>body{{margin:0}}</style>{body}"));
    let out = |tag: &str| {
        page(&format!(
            "<div style='width:200px;font:10px/20px serif'>ab\
             <{tag} id=x style='position:absolute;width:5px;height:5px'></{tag}></div>"
        ))
    };
    out("div").at("x", [0.0, 20.0, 5.0, 5.0]);
    let r = out("span").rect("x");
    assert!(r.x > 0.0 && r.y == 0.0, "{r:?}");
    for side in ["left", "right"] {
        let p = page(&format!(
            "<div style='display:flow-root;width:500px'>\
             <div style='float:{side};width:50px;height:30px'></div>\
             <div style='margin-{side}:100px'>\
             <div id=x style='float:left;width:475px;height:10px'></div></div></div>"
        ));
        let left = if side == "left" { 100.0 } else { 0.0 };
        p.at("x", [left, 30.0, 475.0, 10.0]);
    }
}

/// Pictures with a ratio and no size of their own do not vanish in flex
/// containers.
#[test]
fn svg_without_a_size_as_flex_item() {
    let of = |text: &str, svg: &str| {
        let r = page(&format!(
            "<style>body{{margin:0}}</style><div style='display:flex;width:100px;\
             align-items:flex-start'>{text}<svg id=x viewBox='0 0 2 2' style='{svg}'></svg></div>"
        ))
        .rect("x");
        [r.width, r.height]
    };
    assert_eq!(of("", ""), [100.0, 100.0]);
    assert_eq!(of("", "max-height:40px"), [40.0, 40.0]);
    assert_eq!(of("<b style='width:20px;flex:none'></b>", ""), [80.0, 80.0]);
}

/// Columns of vertical text run to the left or right.
#[test]
fn sides_in_columns_of_vertical_text() {
    for mode in ["vertical-rl", "vertical-lr", "sideways-lr"] {
        for (side, x) in [("left", 0.0), ("right", 50.0)] {
            page(&format!(
                "<style>body{{margin:0}}</style><div style='display:flex;flex-direction:column;\
                 width:100px;writing-mode:{mode};justify-content:{side}'>\
                 <div id=x style='width:50px;height:50px'></div></div>"
            ))
            .at("x", [x, 0.0, 50.0, 50.0]);
        }
    }
}

/// `justify-self` also moves blocks, which are only as wide as their content
/// then.
#[test]
fn blocks_at_a_side_of_their_container() {
    let at = |around: &str, own: &str| {
        let r = page(&format!(
            "<style>body{{margin:0}}</style><div style='width:100px;{around}'>\
             <div id=x style='{own}'><div style='width:20px;height:10px'></div></div></div>"
        ))
        .rect("x");
        [r.x, r.width]
    };
    assert_eq!(at("", "justify-self:end"), [80.0, 20.0]);
    assert_eq!(at("direction:rtl", "justify-self:end"), [0.0, 20.0]);
    assert_eq!(at("", "justify-self:center;margin-left:20px"), [50.0, 20.0]);
    assert_eq!(at("", "justify-self:right;margin:auto"), [40.0, 20.0]);
    assert_eq!(at("justify-items:center", ""), [40.0, 20.0]);
    assert_eq!(
        at("justify-items:center", "justify-self:normal"),
        [0.0, 100.0]
    );
    let wide = |a: &str| at("", &format!("width:120px;justify-self:{a}"))[0];
    assert_eq!([wide("end"), wide("safe end")], [-20.0, 0.0]);
    let crossing = |a: &str| at("", &format!("writing-mode:vertical-rl;{a}"))[1];
    assert_eq!(
        [crossing(""), crossing("justify-self:stretch")],
        [20.0, 100.0]
    );
}

/// Positioned boxes that do not fit between their insets stay in the
/// containing block if they can, and without insets they are aligned in the
/// box around them.
#[test]
fn positioned_boxes_stay_in_reach() {
    let at = |around: &str, own: &str| {
        let r = page(&format!(
            "<style>body{{margin:0}}</style><div style='width:100px;height:100px;position:relative'>\
             <div style='margin-left:20px;{around}'>\
             <div id=x style='position:absolute;{own}'></div></div></div>"
        ))
        .rect("x");
        [r.x, r.y]
    };
    let high = |h: i32, a: &str| {
        at(
            "",
            &format!("inset:20px 0 10px;height:{h}px;align-self:{a}"),
        )[1]
    };
    assert_eq!(
        [high(80, "center"), high(95, "center"), high(120, "center")],
        [15.0, 5.0, 0.0]
    );
    assert_eq!(high(120, "unsafe center"), -5.0);
    let size = "width:40px;height:40px;";
    assert_eq!(
        at("", &format!("{size}justify-self:end;align-self:end")),
        [60.0, -40.0]
    );
    assert_eq!(
        at("direction:rtl", &format!("{size}justify-self:end")),
        [20.0, 0.0]
    );
    assert_eq!(
        at("direction:rtl", &format!("{size}justify-self:center")),
        [40.0, 0.0]
    );
}

/// A height in percent that is known counts for the width by a ratio.
#[test]
fn ratio_of_a_height_from_insets() {
    let p = page(
        "<style>body{margin:0}</style><div style='position:relative;width:200px;height:100px'>\
         <div id=x style='position:absolute;top:0;bottom:0'>\
         <div style='height:100%;width:100%;aspect-ratio:1/2'></div></div></div>",
    );
    p.at("x", [0.0, 0.0, 50.0, 100.0]);
}

#[test]
fn paddings_and_gaps_of_items_are_never_negative() {
    let p = page(
        "<div style='display:grid;width:100px;gap:calc(100% - 900px);grid-template-columns:20px 20px'>
         <i id=a style='padding:calc(50% - 90px);border:1px solid'></i><i id=b></i></div>
         <div style='display:flex;width:100px;column-gap:calc(10px - 50%)'>
         <i id=c style='width:9px'></i><i id=d style='width:9px;padding-left:calc(10px - 50%)'></i></div>",
    );
    assert_eq!((p.rect("a").width, p.rect("a").height), (20.0, 2.0));
    assert_eq!(p.rect("b").x, 20.0);
    assert_eq!((p.rect("d").x, p.rect("d").width), (9.0, 9.0));
}

/// Texts are not taken for boxes with children, whatever is inside of the lines.
#[test]
fn sheets_end_between_lines() {
    let p = page(
        "<title>t</title><p style='margin:0'>One needle <b>bold</b><br>two</p>
         <p style='margin:0'>nee<b>dle</b> <i>and <b>more</b></i></p><div style='height:35px'></div><p style='margin:0'>last <b>line</b></p>",
    );
    assert_eq!(p.out.sheets(1000.0, 9), [(0.0, 600.0)]);
    assert_eq!(p.out.sheets(100.0, 2), [(0.0, 95.0), (95.0, 100.0)]);
    assert_eq!(p.out.sheets(50.0, 3), [(0.0, 40.0), (40.0, 50.0), (90.0, 50.0)]);
}

/// A picture of a film is put in the middle this way, with nothing else on the line.
#[test]
fn boxes_that_are_alone_on_a_line_start_where_it_is_aligned() {
    let one = |style: &str, tag: &str, before: &str| {
        let p = page(&format!(
            "<div style='width:400px;{style}'>{before}<{tag} id=a style='position:absolute;width:40px;height:20px'></{tag}></div>"
        ));
        p.rect("a").x
    };
    let zero = one("", "span", "");
    for (style, want) in [
        ("text-align:center", 200.0),
        ("text-align:right", 400.0),
        ("text-align:end", 400.0),
        ("text-align:left", 0.0),
        ("text-align:justify", 0.0),
        ("direction:rtl", 360.0),
        ("direction:rtl;text-align:center", 160.0),
        ("direction:rtl;text-align:end", -40.0),
    ] {
        for before in ["", "<b></b>"] {
            assert_eq!(one(style, "span", before) - zero, want, "{style} {before}");
        }
        // One that is a block has its own line, over the whole width.
        let block = if style.contains("rtl") { 360.0 } else { 0.0 };
        assert_eq!(one(style, "p", "") - zero, block, "{style}");
    }
}

/// The marks of scripts that wait until a place comes into view often have no id.
#[test]
fn elements_with_nothing_inside_have_a_place() {
    let p = page("<div style='height:80px'></div><nav><span class=mark></span><div>x</div></nav><p id=a style='margin:0'>x<b><i></i></b>y</p>");
    let place = |tag: &str| {
        let node = p.doc.descendants(p.doc.root()).find(|n| p.doc.tag_name(*n) == Some(tag)).unwrap();
        p.out.node_rect(node).unwrap()
    };
    let mark = place("span");
    assert_eq!((mark.x, mark.y, mark.width, mark.height), (0.0, 80.0, 0.0, 0.0));
    assert_eq!(place("b").x, place("i").x);
    assert!(place("i").x > 0.0 && place("i").width == 0.0);
    // The line is not in the way of the block behind it.
    assert_eq!(p.rect("a").y, 100.0);
    // Spaces around it do not make a line, and on a line it counts.
    let high = |inside: &str| page(&format!("<div id=a>{inside}</div>")).rect("a").height;
    assert_eq!(high("\n <b></b>\n <div>x</div>\n <b></b>\n"), 20.0);
    assert_eq!(high("\n <b></b>\n"), 0.0);
    assert_eq!(high("x <b style='line-height:60px'></b>"), 60.0);
}

/// With `line-height: normal` a line has room for the fonts that stand in for
/// the first one, but only if they are on that line.
#[test]
fn lines_grow_with_fonts_that_stand_in() {
    let high = |line: &str, inside: &str| {
        let style = format!("font:14px/{line} sans-serif");
        page(&format!("<div id=a style='{style}'>{inside}</div>")).rect("a").height
    };
    let one = high("normal", "abc");
    let other = high("normal", "\u{6f22}\u{5b57}");
    assert!(other > one, "{other} and {one}");
    for (inside, want) in [
        ("abc \u{6f22} abc", other),
        ("<u>abc</u> 12 <u>\u{6f22}</u>", other),
        ("abc<br>\u{6f22}", one + other),
        ("\u{6f22}<br>abc<br>\u{5b57}\u{6f22} \u{6f22}<br>12", 2.0 * (one + other)),
        // Known words, from the table.
        ("\u{6f22} \u{6f22} abc<br>abc", one + other),
        ("<span style='line-height:5px'>\u{6f22}</span>", one),
    ] {
        assert_eq!(high("normal", inside), want, "{inside}");
    }
    assert_eq!(high("20px", "abc \u{6f22}"), 20.0);
    assert_eq!(high("1.5", "\u{6f22}"), 21.0);
    // The same in text from right to left.
    let rtl = high("normal", "<span dir=rtl>\u{5d0} \u{6f22}</span>");
    assert!(rtl >= other, "{rtl}");
}

/// Margins that vanish where a column ends still count for the height of all.
#[test]
fn margins_count_for_the_height_of_columns() {
    let p = "<p style='margin:16px 0'>";
    for (inside, want) in [
        (format!("{p}a</p>{p}b</p>"), 44.0),
        (format!("{p}a</p>{p}b</p>{p}c</p>"), 62.0),
        (format!("{p}a</p>"), 36.0),
        (format!("{p}a<br>b</p>"), 56.0),
        (format!("{p}a<br>b</p>{p}c</p>"), 56.0),
        ("<div>a</div><div>b</div>".into(), 20.0),
        ("<div>a</div><div style='margin-top:30px'>b</div>".into(), 35.0),
        ("<div style='margin-bottom:50px'>a</div>".into(), 35.0),
    ] {
        let p = page(&format!("<div id=a style='columns:2'>{inside}</div>"));
        assert_eq!(p.rect("a").height, want, "{inside}");
    }
}

/// No picture is here, and whether one will come is known or not.
struct Missing(bool);

impl ImageResolver for Missing {
    fn element_image(&self, _: &Document, _: NodeId) -> Option<ResolvedImage> {
        None
    }
    fn url_image(&self, _: &str) -> Option<ResolvedImage> {
        None
    }
    fn has_failed(&self, _: &Document, _: NodeId) -> bool {
        self.0
    }
}

/// The text of a picture that has failed takes its place, whatever size that
/// was to have, but not before it has failed.
#[test]
fn failed_pictures_are_their_text() {
    let alt = "alt='Portrait of a person who writes'";
    // Attributes, whether it is a line of text, the size of the box else.
    let cases = [
        (format!("src=a width=40 height=40 {alt}"), true, None),
        (format!("src=a width=40 height=40 style='height:auto' {alt}"), true, None),
        (format!("src=a style='width:40px;aspect-ratio:1/1' {alt}"), true, None),
        (format!("src=a style='display:block' {alt}"), false, Some((300.0, 20.0))),
        (format!("src=a width=40 height=70 style='display:block' {alt}"), false, Some((40.0, 70.0))),
        ("src=a".into(), false, Some((16.0, 16.0))),
        ("src=a width=40 height=40".into(), false, Some((40.0, 40.0))),
        ("src=a width=40 height=40 title='Portrait of a person who writes'".into(), true, None),
        ("src=a width=40 height=40 alt='' title='ignored'".into(), false, Some((40.0, 40.0))),
        ("src=a width=40 height=40 alt=''".into(), false, Some((40.0, 40.0))),
    ];
    let styled = |html: &str| {
        let html = format!("<!DOCTYPE html><style>body{{margin:0;font:16px/20px sans-serif}}</style><div id=d style='width:300px'><img id=i {html}></div>");
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
        (doc, styles)
    };
    let lay_out = |doc: &Document, styles: &StyleMap, failed: bool| {
        layout_document(doc, styles, &fonts(), &Missing(failed), Size::new(800.0, 600.0))
    };
    for (html, in_line, size) in cases {
        let (doc, styles) = styled(&html);
        let p = Page { out: lay_out(&doc, &styles, true), doc };
        let r = p.rect("i");
        if in_line {
            assert!(r.width > 200.0 && r.width < 260.0, "{html}: {r:?}");
            assert_eq!(p.rect("d").height, 20.0, "{html}");
        }
        if let Some(size) = size {
            assert_eq!((r.width, r.height), size, "{html}");
        }
    }
    for attrs in ["src=a", "srcset='a 1x'", "src=a width=200 height=80"] {
        let (doc, styles) = styled(&format!("{attrs} alt=first title=second"));
        let mut p = Page { out: lay_out(&doc, &styles, false), doc };
        assert!(p.lines().concat().is_empty());
        assert!(p.paint().text_runs().is_empty());
        let i = p.node("i");
        p.out.update(&p.doc, &styles, &fonts(), &Missing(true), &[Change::Content(i)]);
        assert_eq!(p.lines().concat(), "first");
    }
    // What does not fit into the height that a block is given is cut off, also after a change.
    let (doc, styles) = styled(&format!("src=a width=40 height=30 style='display:block' {alt}"));
    let mut p = Page { out: lay_out(&doc, &styles, false), doc };
    let i = p.node("i");
    p.out.update(&p.doc, &styles, &fonts(), &Missing(true), &[Change::Content(i)]);
    let list = p.out.display_list(&fonts(), Rect::new(0.0, 0.0, 800.0, 600.0));
    let cut = |c: &Command| matches!(c, Command::PushClipRect(r) if (r.width, r.height) == (40.0, 30.0));
    assert!(list.commands().iter().any(cut), "{:?}", list.commands());
    // A block grows with its text. That it has failed is a change like others.
    let (doc, styles) = styled(&format!("src=a width=40 height=40 style='height:auto;display:block' {alt}"));
    let whole = Page { out: lay_out(&doc, &styles, true), doc };
    let want = whole.rect("i");
    assert!(want.width == 40.0 && want.height >= 80.0, "{want:?}");
    let mut p = Page { out: lay_out(&whole.doc, &styles, false), doc: whole.doc };
    assert!(p.rect("i").height <= 40.0);
    let i = p.node("i");
    p.out.update(&p.doc, &styles, &fonts(), &Missing(true), &[Change::Content(i)]);
    assert_eq!((p.rect("i"), p.rect("d").height), (want, want.height));
    // One without a source has failed from the start.
    let (doc, styles) = styled(&format!("width=40 height=40 {alt}"));
    let p = Page { out: lay_out(&doc, &styles, false), doc };
    assert!(p.rect("i").width > 200.0);
}

/// The text of a field is painted as far to the left as it is scrolled, also if the field cuts off
/// what sticks out by a style of its own.
#[test]
fn a_scrolled_field_moves_its_text() {
    for style in ["", "overflow:hidden", "overflow:clip"] {
        let mut p = page(&format!("<input id=i style='display:block;width:100px;padding:0;border:0;{style}' value='{}'>", "x".repeat(200)));
        let start = |p: &Page| p.paint().text_runs()[0].origin.x;
        let before = start(&p);
        let i = p.node("i");
        assert_eq!(p.out.scroll_to(i, Point::new(30.0, 0.0)).x, 30.0);
        assert!((start(&p) - before + 30.0).abs() < 0.1, "{style}: {before} {}", start(&p));
    }
}

#[test]
fn foreign_block_has_its_own_containing_block_and_no_page_background() {
    let doc = lean_dom::parse_html(
        b"<!doctype html><body style='background:red'><svg><foreignObject style='opacity:.3;transform:scale(2)'><div style='width:50%;height:100%;background:blue'>Hello</div></foreignObject></svg>",
        None,
    );
    let find = |name| {
        doc.descendants(doc.root())
            .find(|&n| doc.tag_name(n) == Some(name))
            .unwrap()
    };
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
    let fonts = fonts();
    let page = layout_block(
        &doc,
        &styles,
        &fonts,
        &NoImages,
        find("foreignObject"),
        Size::new(120.0, 40.0),
    );
    let div = find("div");
    let r = page.node_rect(div).unwrap();
    assert_eq!([r.x, r.y, r.width, r.height], [0.0, 0.0, 60.0, 40.0]);
    assert!(page.stats().text_runs > 0);
    let area = Rect::new(0.0, 0.0, 120.0, 40.0);
    assert_eq!(
        page.hit_test(&doc, &fonts, area, Point::new(30.0, 30.0))
            .unwrap()
            .node,
        div
    );
    let list = page.display_list(&fonts, area);
    let pixels = lean_paint::render(
        &list,
        &lean_paint::ImageStore::default(),
        &fonts,
        120,
        40,
        1.0,
        Color::TRANSPARENT,
    )
    .unwrap();
    assert_eq!(pixels.pixel(30, 35).unwrap().blue(), 255);
    assert_eq!(pixels.pixel(90, 35).unwrap().alpha(), 0);
}

#[test]
fn solid_faces_project_for_paint_and_hits() {
    let view = Rect::new(0.0, 0.0, 800.0, 600.0);
    for (parent, transform) in [
        (
            "perspective:100px;perspective-origin:0 0",
            "translateZ(50px)",
        ),
        ("", "perspective(100px) translateZ(50px)"),
    ] {
        let p = page(&format!("<section style='{parent}'><div id=f style='width:80px;height:60px;background:red;transform-origin:0 0;transform:{transform}'></div></section>"));
        assert!(p.paint().commands().iter().any(|c| matches!(c, Command::FillRect(r, _) if (r.width-160.0).abs()<0.01 && (r.height-120.0).abs()<0.01)));
        let seen = p
            .out
            .transformed(p.node("f"), p.rect("f"), &mut BoxIndex::default());
        assert!((seen.width - 160.0).abs() < 0.01 && (seen.height - 120.0).abs() < 0.01);
        let hit = p
            .out
            .hit_test(&p.doc, &fonts(), view, Point::new(150.0, 110.0));
        assert_eq!(hit.map(|h| h.node), Some(p.node("f")));
    }
    let p = page("<div id=f style='width:100px;height:100px;background:red;transform-origin:0 0;transform:perspective(100px) rotateY(45deg)'></div>");
    let pixels = lean_paint::render(
        &p.paint(),
        &lean_paint::ImageStore::default(),
        &fonts(),
        100,
        100,
        1.0,
        Color::TRANSPARENT,
    )
    .unwrap();
    for (x, inside) in [(5.0, true), (38.0, false)] {
        let pixel = pixels.pixel(x as u32, 85).unwrap();
        assert_eq!(pixel.red() > pixel.green(), inside);
        let hit = p.out.hit_test(&p.doc, &fonts(), view, Point::new(x, 85.0));
        assert_eq!(hit.map(|h| h.node) == Some(p.node("f")), inside);
    }
    let behind = page("<div style='width:100px;height:100px;background:red;transform:perspective(100px) translateZ(150px)'></div>");
    assert!(!behind.fills().contains(&RED));
    let crossing = page("<div id=f style='width:100px;height:100px;background:red;transform-origin:0 0;transform:perspective(40px) rotateY(-45deg)'></div>");
    let bounds = crossing.out.transformed(
        crossing.node("f"),
        crossing.rect("f"),
        &mut BoxIndex::default(),
    );
    assert!(bounds.width > 100.0 && bounds.width <= 1e7);
    assert!(bounds.height > 100.0 && bounds.height <= 1e7);
}

mod fields;

#[test]
fn motion_beside_trimmed_text_reuses_the_layout() {
    let mut live = crate::random::Live::new(
        "<!doctype html><p style='text-box:trim-end cap alphabetic'>words</p>
         <div id=m style='transform:translateX(1px);opacity:.2'>moving</div>",
    );
    assert!(!live.page.tree.trims.is_empty());
    let node = live
        .doc
        .descendants(live.doc.root())
        .find(|n| live.doc.id(*n).is_some())
        .unwrap();
    let before = live.page.styles.len();
    LAYOUTS.set(0);
    SHAPES.set(0);
    for x in 2..12 {
        let updated = live.change(|doc| {
            let change = lean_style::StyleChange::attribute(doc, node, "style");
            let css = format!("transform:translateX({x}px);opacity:.{x}");
            doc.set_attr(node, "style", &css).unwrap();
            vec![change]
        });
        assert_eq!(updated, Updated::Repainted);
    }
    assert_eq!((LAYOUTS.get(), SHAPES.get()), (0, 0));
    assert!(live.page.styles.len() <= before + 1);
    assert_eq!(live.difference(), None);
    LAYOUTS.set(0);
    let resized = live.change(|doc| {
        let change = lean_style::StyleChange::attribute(doc, node, "style");
        doc.set_attr(node, "style", "width:40px").unwrap();
        vec![change]
    });
    assert_eq!(resized, Updated::Rebuilt);
    assert!(LAYOUTS.get() > 0);
}
