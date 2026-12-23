//! Tests of `::first-letter` and `::first-line`.

use crate::boxes::{Kind, NONE};
use crate::tests::{page, Page};

/// The texts in boxes of their own because of `::first-letter`, with the font
/// size and whether they float.
fn letters(html: &str) -> Vec<(String, f32, bool)> {
    let p: Page = page(&format!(
        "<style>*{{margin:0}} p::first-letter{{font-size:40px}}</style>{html}"
    ));
    let t = &p.out.tree;
    let mut out = Vec::new();
    for (i, b) in t.boxes.iter().enumerate() {
        let wrapper = t.boxes.get(b.parent as usize);
        let st = &p.out.styles[b.style as usize];
        if b.kind != Kind::Text || b.parent == NONE || st.text.font_size == 16.0 {
            continue;
        }
        let block = t.frame_of(i as u32);
        let start = (t.ifcs[t.b(block).aux as usize].text + b.first) as usize;
        let text = t.text.get(start..start + b.aux as usize).unwrap();
        let floats = wrapper.is_some_and(|w| w.kind == Kind::Block);
        out.push((text.to_owned(), st.text.font_size, floats));
    }
    out
}

fn is(html: &str, want: &[&str]) {
    let found: Vec<String> = letters(html).into_iter().map(|l| l.0).collect();
    assert_eq!(found, want, "{html}");
}

#[test]
fn finds_the_first_letter() {
    is("<p>Hello", &["H"]);
    is("<p> <i> (Hello)</i>", &["(H"]);
    is("<p><p>a<p>", &["a"]);
    is("<p>a<br>b", &["a"]);
    is("<style>p::before{content:'x1'}</style><p>Hello", &["x"]);
    // Only blocks have one.
    is("<style>p{display:inline}</style><p>Hello", &[]);
    is("<style>p{display:flex}</style><p>Hello", &[]);
    is("<style>p{display:inline-block}</style><p>Hello", &["H"]);
}

#[test]
fn not_after_something_else_on_the_line() {
    is("<p><br>Hello", &[]);
    is("<p><img width=5 height=5>Hello", &[]);
    is("<p><input>Hello", &[]);
    // Not part of the line.
    is("<p><span style='float:left'>x</span>Hello", &["H"]);
    is("<p><span style='position:absolute'>x</span>Hello", &["H"]);
    is(
        "<style>p{display:list-item;list-style:inside decimal}</style><p>Hello",
        &["H"],
    );
}

#[test]
fn in_the_first_block_inside() {
    let style =
        "<style>p::first-letter{font-size:16px} section::first-letter{font-size:30px}</style>";
    is(
        &format!("{style}<section><div></div><div>ab</div>cd</section>"),
        &["a"],
    );
    is(
        &format!("{style}<section>ab<div>cd</div></section>"),
        &["a"],
    );
    is(
        &format!("{style}<section><table><td>ab</table>cd</section>"),
        &[],
    );
    is(
        &format!("{style}<section><div style='display:flex'>ab</div>cd</section>"),
        &[],
    );
}

#[test]
fn floats_and_inherits_from_where_it_is() {
    let all = letters("<style>p::first-letter{float:left}</style><p>Hello");
    assert_eq!(all, [("H".to_owned(), 40.0, true)]);
    let all = letters(
        "<style>p::first-letter{font-size:inherit;color:red} i{font-size:30px}</style><p><i>Hello",
    );
    let all: Vec<_> = all.iter().map(|l| (&*l.0, l.1)).collect();
    assert_eq!(all, [("H", 30.0), ("ello", 30.0)]);
}

/// The heights of the lines with text, from top to bottom.
fn lines(html: &str) -> Vec<f32> {
    let sheet = "*{margin:0} body{font-size:16px;line-height:1} p::first-line{font-size:40px}";
    let p: Page = page(&format!("<!DOCTYPE html><style>{sheet}</style>{html}"));
    p.out.tree.lines.iter().map(|l| l.h.round()).collect()
}

#[test]
fn first_lines_have_a_style_of_their_own() {
    assert_eq!(lines("<p>a<br>b"), [40.0, 16.0]);
    assert_eq!(lines("<p style='width:0'>a b c"), [40.0, 16.0, 16.0]);
    assert_eq!(lines("<p>a <b>c<br>b</b>"), [40.0, 16.0]);
    // In a block inside, but not in the second one.
    let inside = |html: &str| {
        lines(&format!(
            "<style>div::first-line{{font-size:30px}}</style><div>{html}</div>"
        ))
    };
    assert_eq!(inside("<section>a<br>b</section>c"), [30.0, 16.0, 16.0]);
    assert_eq!(inside("<section></section>c"), [30.0]);
    assert_eq!(
        inside("<section style='float:left'>a</section>c")
            .iter()
            .sum::<f32>(),
        46.0
    );
    assert_eq!(inside("<p>a<br>b"), [40.0, 16.0]);
    // Not in a table, and flex containers have none.
    assert_eq!(inside("<table><td>a</table>"), [16.0]);
    assert_eq!(lines("<p style='display:flex'>a"), [16.0]);
}
