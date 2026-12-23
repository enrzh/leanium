//! Tests of absolutely positioned boxes in grid and flex containers.

use crate::scroll_tests::page;

/// Where the box `x` is, with `style` in a grid of 100 x 50 and 200 x 60 px
/// with gaps of 10 px and a padding of 5 px.
fn in_grid(grid: &str, style: &str) -> [f32; 4] {
    page(
        &format!(
            "<div style='display:grid;position:relative;width:400px;height:200px;padding:5px;\
             grid:50px 60px/100px [mid] 200px;gap:10px;{grid}'><p>a</p>\
             <div id=x style='position:absolute;{style}'></div></div>"
        ),
        0.0,
    )
    .at("x")
}

#[test]
fn placement_gives_the_containing_block() {
    let at = |s: &str| in_grid("", s);
    let all = "inset:0;";
    assert_eq!(at("inset:0"), [0.0, 0.0, 410.0, 210.0]);
    assert_eq!(
        at(&format!("{all}grid-area:1/2/2/3")),
        [115.0, 5.0, 200.0, 50.0]
    );
    assert_eq!(
        at(&format!("{all}grid-area:2/mid")),
        [115.0, 65.0, 200.0, 145.0]
    );
    // A line that is not there and one that is `auto` are the padding edge.
    assert_eq!(
        at(&format!("{all}grid-column:auto/2")),
        [0.0, 0.0, 105.0, 210.0]
    );
    assert_eq!(
        at(&format!("{all}grid-column:2/9")),
        [115.0, 0.0, 295.0, 210.0]
    );
    let half = "width:50%;height:50%;grid-area:2/1/3/3";
    assert_eq!(at(half), [5.0, 65.0, 155.0, 30.0]);
}

#[test]
fn areas_from_right_to_left() {
    let at = |s: &str| in_grid("direction:rtl", s);
    assert_eq!(at("inset:0;grid-area:1/2/2/3"), [95.0, 5.0, 200.0, 50.0]);
    assert_eq!(
        at("width:20px;height:20px;grid-area:1/1/2/2"),
        [385.0, 5.0, 20.0, 20.0]
    );
}

#[test]
fn alignment_in_the_area() {
    let small = "width:20px;height:10px;grid-area:1/2/2/3;";
    let at = |s: &str| in_grid("", &format!("{small}{s}"));
    assert_eq!(at(""), [115.0, 5.0, 20.0, 10.0]);
    assert_eq!(at("place-self:center end"), [295.0, 25.0, 20.0, 10.0]);
    // Between insets, too.
    assert_eq!(
        at("inset:10px;place-self:end center"),
        [205.0, 35.0, 20.0, 10.0]
    );
    // Then it is only as large as its content.
    let at = in_grid("", "inset:10px;justify-self:end;grid-area:1/2/2/3");
    assert_eq!(at, [305.0, 15.0, 0.0, 30.0]);
}

/// The grid can also be further out.
#[test]
fn descendants_use_the_area() {
    let p = page(
        "<div style='display:grid;position:relative;width:200px;height:200px;\
         grid:100px 100px/100px 100px'><div style='grid-area:1/1'>\
         <div id=x style='position:absolute;left:0;grid-area:1/2/2/3;width:50%;height:100%'></div></div></div>",
        0.0,
    );
    assert_eq!(p.at("x"), [100.0, 0.0, 50.0, 100.0]);
}

#[test]
fn used_tracks_as_text() {
    let grid = |style: &str| {
        let p = page(
            &format!("<div id=x style='width:100px;height:60px;display:grid;{style}'><p>"),
            0.0,
        );
        [false, true].map(|rows| p.template("x", rows))
    };
    let some = |a: &str, b: &str| [a, b].map(|s| Some(s.to_owned()));
    let two = "grid:[t] 1fr 20px/repeat(auto-fill,[a] 30px [b])";
    let want = "[a] 30px [b a] 30px [b a] 30px [b]";
    assert_eq!(grid(two), some(want, "[t] 40px 20px"));
    assert_eq!(grid(&format!("{two};display:block")), [None, None]);
    let vertical = "writing-mode:vertical-rl;grid:1fr 20px/1fr 1fr";
    assert_eq!(grid(vertical), some("30px 30px", "80px 20px"));
}
