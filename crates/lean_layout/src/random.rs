//! Tests with random documents.

use lean_paint::{Command, DisplayList, Rect};

use crate::tests::{fonts, raw, survives};

pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n.max(1)
    }
}

const TAGS: [&str; 20] = [
    "div", "span", "p", "table", "tr", "td", "ul", "li", "a", "img", "button", "input", "b",
    "center", "br", "tbody", "caption", "select", "h1", "pre",
];
pub const PROPS: &[&str] = &[
    "display:flex",
    "display:grid",
    "display:inline-block",
    "display:table",
    "display:inline",
    "display:block",
    "display:contents",
    "display:table-cell",
    "display:table-row",
    "display:inline-flex",
    "float:left",
    "float:right",
    "clear:both",
    "position:absolute",
    "position:relative",
    "position:fixed",
    "overflow:hidden",
    "width:50%",
    "width:120px",
    "width:min-content",
    "height:50%",
    "height:30px",
    "margin:-20px",
    "margin:auto",
    "padding:7%",
    "border:3px solid red",
    "border-collapse:collapse",
    "white-space:pre",
    "white-space:nowrap",
    "word-break:break-all",
    "text-align:justify",
    "text-align:center",
    "vertical-align:top",
    "vertical-align:middle",
    "direction:rtl",
    "z-index:-1",
    "z-index:3",
    "opacity:.5",
    "transform:rotate(9deg)",
    "flex:1",
    "flex-direction:column",
    "flex-wrap:wrap",
    "grid-template-columns:1fr 2fr",
    "grid-column:2/span 3",
    "min-width:300px",
    "max-width:40px",
    "max-height:10px",
    "aspect-ratio:2",
    "text-overflow:ellipsis",
    "-webkit-line-clamp:1",
    "background:linear-gradient(red,blue)",
    "border-radius:50%",
    "outline:2px solid",
    "position:sticky",
    "text-indent:40px",
    "clip:rect(0,5px,5px,0)",
];
const WORDS: [&str; 7] = [
    "x ",
    "hello world ",
    "\u{5e9}\u{5dc}\u{5d5}\u{5dd} ",
    "\n",
    "supercalifragilistic",
    "\u{65e5}\u{672c}\u{8a9e} ",
    " ",
];

/// Tags and text without a doctype; `props` are the styles to pick from.
pub fn random_html(rng: &mut Random, props: &[&str], steps: usize) -> String {
    let mut html = String::new();
    let mut open = Vec::new();
    for _ in 0..steps {
        match rng.below(10) {
            0..=4 => {
                let tag = TAGS[rng.below(TAGS.len())];
                let style: Vec<_> = (0..rng.below(4))
                    .map(|_| props[rng.below(props.len())])
                    .collect();
                html.push_str(&format!("<{tag} style='{}'>", style.join(";")));
                open.push(tag);
            }
            5..=7 => html.push_str(WORDS[rng.below(WORDS.len())]),
            _ => {
                if let Some(tag) = open.pop() {
                    html.push_str(&format!("</{tag}>"));
                }
            }
        }
    }
    html
}

/// Random combinations of tags and styles must neither panic nor lose
/// finite geometry.
#[test]
fn random_documents() {
    let mut rng = Random(0x1234_5678_9abc_def1);
    for round in 0..3000 {
        let doctype = if round % 2 == 0 {
            "<!DOCTYPE html>"
        } else {
            ""
        };
        let html = format!("{doctype}{}", random_html(&mut rng, PROPS, 40));
        let p = std::panic::catch_unwind(|| survives(&html)).unwrap_or_else(|_| panic!("{html}"));
        for b in &p.out.tree.boxes {
            let ok = [b.x, b.y, b.w, b.h].iter().all(|v| v.is_finite());
            assert!(ok && b.w >= 0.0 && b.h >= 0.0, "{b:?} in {html}");
        }
    }
}

/// Filled rectangles and text of a list that are visible inside `window`,
/// moved by `dy`. Leaves out what is transformed.
pub fn visible_parts(list: &DisplayList, window: Rect, dy: f32) -> Vec<[f32; 5]> {
    let mut clips = vec![Some(window)];
    let mut turned = 0;
    let mut out = Vec::new();
    for c in list.commands() {
        let now = clips.last().copied().flatten();
        let seen = |r: &Rect| {
            let r = Rect::new(r.x, r.y + dy, r.width, r.height);
            now.and_then(|w| crate::paint_box::intersect(w, r))
        };
        match c {
            Command::PushTransform(_) => turned += 1,
            Command::PopTransform => turned -= 1,
            Command::PushClipRect(r) => clips.push(seen(r)),
            Command::PushClipRoundedRect(i) => {
                clips.push(seen(&list.rounded_rects()[*i as usize].rect));
            }
            Command::PopClip => drop(clips.pop()),
            _ if turned > 0 => {}
            Command::FillRect(r, c) => {
                // Slivers come and go with rounding.
                if let Some(r) = seen(r).filter(|r| r.width > 0.1 && r.height > 0.1) {
                    let color = f32::from(c.r) + f32::from(c.g) / 256.0;
                    out.push([color, r.x, r.y, r.width, r.height]);
                }
            }
            Command::TextRun(i) => {
                let t = &list.text_runs()[*i as usize];
                let r = Rect::new(t.origin.x, t.origin.y - 4.0, t.width, 4.0);
                if seen(&r).is_some() {
                    let n = list.glyphs(t).len() as f32;
                    out.push([n, t.origin.x, t.origin.y + dy, t.width, 0.0]);
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether two results of [`visible_parts`] are the same but for rounding
/// (baselines snap to whole pixels).
pub fn alike(a: &[[f32; 5]], b: &[[f32; 5]]) -> bool {
    let near = |(a, b): (&[f32; 5], &[f32; 5])| {
        let slack = if a[4] == 0.0 { 1.01 } else { 0.1 };
        (0..5).all(|i| (a[i] - b[i]).abs() < if i == 2 { slack } else { 0.1 })
    };
    a.len() == b.len() && a.iter().zip(b).all(near)
}

/// Removes pieces as long as `bad` still fails, for readable reports.
pub fn smallest(mut parts: Vec<String>, bad: impl Fn(&str) -> bool) -> String {
    let mut size = parts.len() / 2;
    while size > 0 {
        let mut i = 0;
        while i < parts.len() {
            let mut less = parts.clone();
            less.drain(i..(i + size).min(parts.len()));
            if bad(&less.concat()) {
                parts = less;
            } else {
                i += size;
            }
        }
        size /= 2;
    }
    parts.concat()
}

/// A part of a page shows the same as that part of a picture of all of it.
#[test]
fn windows_show_what_the_page_shows() {
    let mut rng = Random(99);
    let props: Vec<&str> = PROPS
        .iter()
        .copied()
        .filter(|p| !p.contains("fixed") && !p.contains("sticky"))
        .collect();
    let compare = |html: &str| {
        let p = raw(&format!("<!DOCTYPE html>{html}"));
        let (all, size) = (p.paint(), p.out.content_size());
        let mut y = 0.0;
        while y < size.height.min(9000.0) {
            let part = Rect::new(0.0, y, size.width, 300.0);
            let list = p.out.display_list(&fonts(), part);
            // Away from the edges, where rounding decides.
            let window = Rect::new(0.0, 1.0, size.width, 298.0);
            let got = visible_parts(&list, window, 0.0);
            let want = visible_parts(&all, window, -y);
            if !alike(&got, &want) {
                return Some(format!("at {y}: got {got:?}, want {want:?}"));
            }
            y += 201.0;
        }
        None
    };
    for _ in 0..150 {
        let mut parts = Vec::new();
        for _ in 0..70 + rng.below(100) {
            let steps = 1 + rng.below(6);
            let html = random_html(&mut rng, &props, steps);
            parts.extend(html.split_inclusive('>').map(str::to_owned));
            if rng.below(3) > 0 {
                let end = "</div></p></span></td></table><p style='background:red'>word";
                parts.push(end.into());
            }
        }
        if compare(&parts.concat()).is_some() {
            let html = smallest(parts, |h| compare(h).is_some());
            panic!("{}\nin {html}", compare(&html).unwrap_or_default());
        }
    }
}
