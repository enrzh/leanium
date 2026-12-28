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

#[test]
fn safe_alignment_keeps_the_start_in_reach() {
    let at = |parent: &str, x: &str| {
        let html = format!(
            "<div style='position:relative;display:flex;width:100px;height:50px;{parent}'>\
             <div id=x style='flex:none;width:140px;height:20px;{x}'></div></div>"
        );
        let [x, y, ..] = page(&html, 0.0).at("x");
        (x, y)
    };
    assert_eq!(at("justify-content:center", ""), (-20.0, 0.0));
    assert_eq!(at("justify-content:unsafe center", ""), (-20.0, 0.0));
    assert_eq!(at("justify-content:safe center", ""), (0.0, 0.0));
    assert_eq!(
        at("justify-content:safe center;align-items:safe end", ""),
        (0.0, 30.0)
    );
    let abs = "position:absolute";
    assert_eq!(at("justify-content:center", abs), (-20.0, 0.0));
    assert_eq!(at("justify-content:safe center", abs), (0.0, 0.0));
    let between = "position:absolute;inset:0;justify-self:";
    assert_eq!(at("", &format!("{between}unsafe end")).0, -40.0);
    assert_eq!(at("", &format!("{between}end")).0, 0.0);
    assert_eq!(at("", &format!("{between}safe end")).0, 0.0);
    assert_eq!(at("", &format!("{between}safe end;width:60px")).0, 40.0);
    // There is no end to run out of where it can be scrolled to.
    let inside = "position:absolute;inset:0 0 0 20px;justify-self:";
    assert_eq!(at("", &format!("{inside}start")).0, 0.0);
    assert_eq!(at("overflow:auto", &format!("{inside}start")).0, 20.0);
    assert_eq!(at("overflow:auto", &format!("{inside}end")).0, 0.0);
}

#[test]
fn blocks_in_inline_boxes_ignore_justify_items() {
    let at = |parent: &str, x: &str| {
        let html = format!(
            "<div style='width:200px;justify-items:right'><{parent} style='justify-items:center;width:200px'>\
             <div id=x style='min-width:50px;height:20px;{x}'></div></{parent}></div>"
        );
        let [x, _, w, _] = page(&html, 0.0).at("x");
        (x, w)
    };
    assert_eq!(at("span", ""), (0.0, 200.0));
    assert_eq!(at("span", "justify-self:right"), (150.0, 50.0));
    assert_eq!(at("div", ""), (75.0, 50.0));
}

#[test]
fn a_line_of_known_height_gives_widths() {
    let w = |s: &str| {
        let html = format!(
            "<div id=x style='display:inline-flex;height:100px;{s}'>\
             <div style='width:30px'></div><div style='aspect-ratio:1/2;margin:5px'></div></div>"
        );
        page(&html, 0.0).at("x")[2]
    };
    assert_eq!(w(""), 30.0 + 45.0 + 10.0);
    assert_eq!(w("align-items:center"), 40.0);
}

#[test]
fn clipped_items_are_as_wide_as_their_content() {
    let w = |how: &str| {
        let html = format!(
            "<div style='display:flex;width:100px'><div id=x style='overflow:{how}'>\
             <div style='width:150px;height:5px'></div></div></div>"
        );
        page(&html, 0.0).at("x")[2]
    };
    assert_eq!(w("clip"), 150.0);
    assert_eq!(w("hidden"), 100.0);
    let html = "<div style='display:flex;width:100px'><p style='flex:none;width:40px'></p>\
                <iframe id=x style='flex:auto;border:0'></iframe></div>";
    assert_eq!(page(html, 0.0).at("x")[2], 60.0);
}

#[test]
fn percentages_of_heights_look_through_anonymous_boxes() {
    let h = |outer: &str, before: &str, css: &str| {
        let html = format!(
            "<div style='{outer}'><div style='width:200px;height:200px'>{before}\
             <canvas id=x width=100 height=100 style='height:100%;{css}'></canvas></div></div>"
        );
        page(&html, 0.0).at("x")[3]
    };
    for outer in ["", "display:flex;flex-direction:column"] {
        assert_eq!(h(outer, "", ""), 200.0, "{outer}");
        assert_eq!(h(outer, "<div></div>", ""), 200.0, "{outer}");
        assert_eq!(h(outer, "<span>", "display:block"), 200.0, "{outer}");
    }
}

/// The box `x` in a page with this in its body.
fn at(html: &str) -> [f32; 4] {
    page(html, 0.0).at("x")
}

#[test]
fn subgrids_take_tracks() {
    let sub = |css: &str, items: &str| {
        at(&format!(
            "<div style='display:grid;grid:30px 40px/50px 60px 70px;gap:10px;width:300px'>\
             <div style='display:grid;grid:subgrid/subgrid;grid-area:1/2/3/4;{css}'>{items}</div></div>"
        ))
    };
    let last = "<div id=x style='grid-area:2/2'></div>";
    assert_eq!(sub("", last), [130.0, 40.0, 70.0, 40.0]);
    // Its edges are in the first and last track.
    assert_eq!(
        sub("padding:3px;border:1px solid", last),
        [130.0, 40.0, 66.0, 36.0]
    );
    // A gap of its own has its middle where that of the other grid is.
    assert_eq!(sub("gap:20px", last), [135.0, 45.0, 65.0, 35.0]);
    // 10% of the 140 by 80 subgrid, centred on the parent gutters.
    assert_eq!(sub("gap:10%", last), [132.0, 39.0, 68.0, 41.0]);
    assert_eq!(sub("direction:rtl", last), [60.0, 40.0, 60.0, 40.0]);
    // There are no tracks beyond these.
    let far = "<div id=x style='grid-column:7'></div>";
    assert_eq!(sub("", far), [130.0, 0.0, 70.0, 30.0]);
}

#[test]
fn items_of_subgrids_size_the_tracks() {
    let item = "<div style='width:80px;height:25px'></div>";
    let html = format!(
        "<div style='display:grid;grid:auto auto/auto auto;justify-content:start;align-content:start'>\
         <div style='display:grid;grid:subgrid/subgrid;grid-area:1/1/3/3;padding:4px'>{item}</div>\
         <div id=x style='grid-area:2/2;width:5px;height:5px'></div></div>"
    );
    assert_eq!(at(&html), [84.0, 29.0, 5.0, 5.0]);
}

#[test]
fn names_of_lines_from_both_grids() {
    let html = |line: &str| {
        format!(
            "<div style='display:grid;grid-template-columns:10px [a] 20px [b] 30px [c] 40px'>\
             <div style='display:grid;grid-column:2/5;grid-template-columns:subgrid [] [d]'>\
             <div id=x style='grid-column:{line}'></div></div></div>"
        )
    };
    for (line, x) in [("a", 10.0), ("b", 30.0), ("d", 30.0), ("c", 60.0)] {
        assert_eq!(at(&html(line))[0], x, "{line}");
    }
}

#[test]
fn lanes_put_items_where_there_is_room() {
    let html = "<div style='display:grid-lanes;grid-template-columns:50px 60px;gap:5px'>\
                <div style='height:40px'></div><div style='height:10px'></div><div id=x style='height:7px'></div></div>";
    assert_eq!(at(html), [55.0, 15.0, 60.0, 7.0]);
}

/// Whether there are vertical lines elsewhere makes no difference.
#[test]
fn areas_of_boxes_deeper_in_a_grid() {
    let html = "<div style='display:grid;position:relative;grid:20px 30px/40px 50px;width:200px'>\
         <div style='padding:3px'><b id=x style='position:absolute;grid-area:2/2/3/3;inset:0'></b></div></div>";
    let plain = at(html);
    assert_eq!(plain, [40.0, 20.0, 50.0, 30.0]);
    assert_eq!(
        at(&format!("{html}<p style='writing-mode:vertical-rl'>")),
        plain
    );
}

#[test]
fn lanes_run_backwards() {
    let of = |more: &str, item: &str| {
        at(&format!(
            "<div style='display:grid-lanes;grid-template-columns:50px 60px;width:200px;height:100px;\
             padding:1px 2px 3px 4px;grid-lanes-direction:column {more}'>\
             <div id=x style='height:20px;margin:5px 6px 7px 8px;{item}'></div></div>"
        ))
    };
    assert_eq!(of("", ""), [12.0, 6.0, 36.0, 20.0]);
    // From the lower edge up.
    assert_eq!(of("fill-reverse", ""), [12.0, 74.0, 36.0, 20.0]);
    // The last track comes first. All are where they were, and so is `start`.
    assert_eq!(of("track-reverse", ""), [62.0, 6.0, 46.0, 20.0]);
    assert_eq!(
        of("track-reverse", "width:10px;justify-self:start"),
        [62.0, 6.0, 10.0, 20.0]
    );
    assert_eq!(
        of("track-reverse", "width:10px;justify-self:flow-start"),
        [98.0, 6.0, 10.0, 20.0]
    );
    assert_eq!(
        of("track-reverse", "grid-column:1"),
        [12.0, 6.0, 36.0, 20.0]
    );
}

#[test]
fn last_baselines_and_those_along_rows() {
    let line = "<i style='display:inline-block;width:10px;height:10px'></i>";
    let two = format!("{line}<br>{line}");
    let html = format!(
        "<div style='display:grid;line-height:0;grid:100px/100px 100px;align-items:last baseline'>\
         <div id=x>{line}</div><div style='padding-bottom:20px'>{two}</div></div>"
    );
    assert_eq!(at(&html)[1], 70.0);
    // The item with vertical lines has room before its first one.
    let html = format!(
        "<div style='display:grid;grid:20px 100px/100px;justify-items:baseline'>\
         <div id=x style='width:10px'></div>\
         <div style='writing-mode:vertical-lr;text-orientation:sideways;line-height:0;padding-left:20px'>\
         {line}</div></div>"
    );
    assert_eq!(at(&html)[0], 20.0);
}

#[test]
fn baselines_in_flex_containers() {
    let line = "<i style='display:inline-block;width:10px;height:10px'></i>";
    let of = |align: &str, x: &str, other: &str| {
        at(&format!(
            "<div style='display:flex;line-height:0;height:100px;align-items:{align}'>\
             <div id=x>{x}</div><div style='{other}</div></div>"
        ))[1]
    };
    // The last lines are on one line, which is as low as it can be.
    let padded = format!("padding-bottom:20px'>{line}<br>{line}");
    assert_eq!(of("last baseline", line, &padded), 70.0);
    // The baseline of an item without any is its lower edge, also if its own
    // lines are vertical.
    let empty = "writing-mode:vertical-rl;width:40px;height:40px'>";
    assert_eq!(of("baseline", line, empty), 30.0);
}

/// The middle of vertical lines is that of their height, whatever the font.
#[test]
fn baselines_in_the_middle_of_vertical_lines() {
    let html =
        "<div style='display:flex;align-items:last baseline;width:200px;writing-mode:vertical-rl'>\
         <div style='margin-left:20px;padding-left:20px;font-size:20px;line-height:20px;\
         align-self:first baseline;writing-mode:vertical-lr'>a<br>b</div>\
         <div id=x style='font-size:30px;line-height:30px'>a<br>b</div></div>";
    assert_eq!(at(html)[0], 35.0);
}

/// Gaps of a subgrid that are wider than the tracks take no room from outside.
#[test]
fn a_subgrid_with_wide_gaps_is_as_wide_as_its_tracks() {
    let html = "<div style='display:grid;width:400px;grid-template-columns:repeat(10,1fr)'>\
         <div style='display:grid;grid-column:1/-1;grid-template-columns:subgrid;gap:100px'>\
         <p id=x style='margin:0;height:50px;grid-column:1/-1'></p></div></div>";
    assert_eq!(at(html), [0.0, 0.0, 400.0, 50.0]);
    let one = html.replace("1/-1'></p>", "2/6'></p>");
    assert_eq!(at(&one)[0], 90.0);
}

#[test]
fn table_parts_in_a_line_get_a_table() {
    let html = "<span><b style='display:table-cell;width:30px;height:10px'></b>\
                <b id=x style='display:table-cell;width:30px;height:10px'></b></span>";
    assert_eq!(at(html), [30.0, 4.0, 30.0, 10.0]);
}

/// Tracks repeated for a limit of the size count in the size of the content.
#[test]
fn repeated_tracks_in_the_size_of_the_content() {
    let of = |style: &str| {
        let html = format!(
            "<div style='width:600px;height:250px'><div id=x style='display:grid;\
             grid:repeat(auto-fill,50px)/repeat(auto-fill,100px);{style}'></div></div>"
        );
        let r = at(&html);
        [r[2], r[3]]
    };
    assert_eq!(
        of("float:left;min-width:250px;min-height:80px"),
        [300.0, 100.0]
    );
    assert_eq!(of("width:min-content;max-width:50%"), [300.0, 50.0]);
    assert_eq!(of("width:max-content;max-width:350px"), [300.0, 50.0]);
}

/// The width of what is inside follows from the height by a ratio.
#[test]
fn heights_make_widths_by_ratio() {
    let image = "<canvas width=20 height=10 style='height:100%'></canvas>";
    let of = |style: &str, inside: &str| {
        at(&format!(
            "<div style='width:400px'><div id=x style='{style}'>{inside}</div></div>"
        ))[2]
    };
    let grid = "display:grid;width:min-content;height:100px;grid-template-rows:50px";
    let item = format!("<div style='height:100%'>{image}</div>");
    assert_eq!(of(grid, &item), 100.0);
    let flex = "height:100px;width:min-content";
    let ratio = "<div style='display:flex;height:100%'><div style='aspect-ratio:1/1'></div></div>";
    assert_eq!(of(flex, ratio), 100.0);
}

/// What flex items that cannot shrink or grow add to their container.
#[test]
fn flex_bases_in_the_size_of_the_content() {
    let two = "<div style='float:left;width:50px;height:9px'></div>".repeat(2);
    let of = |style: &str, item: &str| {
        at(&format!(
            "<div id=x style='display:flex;{style}'><div style='{item}'>{two}</div></div>"
        ))[2]
    };
    assert_eq!(of("width:min-content", "flex:0 0 auto"), 50.0);
    assert_eq!(of("width:max-content", "flex:0 0 auto"), 100.0);
    assert_eq!(of("width:max-content", "flex:0 0 70px"), 70.0);
    assert_eq!(
        of("width:max-content", "flex:0 0 0px;border:5px solid"),
        60.0
    );
    assert_eq!(of("width:max-content", "flex:0 0 0px;min-width:0"), 0.0);
}

/// Sizes that are given do not limit each other by the ratio, and an item
/// shrinks to what the other size makes of it.
#[test]
fn pictures_as_flex_items() {
    let of = |around: &str, style: &str| {
        let r = at(&format!(
            "<div style='display:flex;{around}'><canvas id=x width=10 height=10 style='{style}'>\
             </canvas></div>"
        ));
        [r[2], r[3]]
    };
    assert_eq!(
        of("width:200px", "width:13px;height:20px;min-width:150px"),
        [150.0, 20.0]
    );
    assert_eq!(of("width:1px", "width:100px;height:30px"), [30.0, 30.0]);
    let column = "flex-direction:column;height:1px";
    assert_eq!(of(column, "width:30px;height:100px"), [30.0, 30.0]);
}

#[test]
fn heights_by_content_do_not_stretch() {
    let html = "<div style='display:grid;height:100px;width:100px'>\
                <div id=x style='height:max-content'></div></div>";
    assert_eq!(at(html), [0.0, 0.0, 100.0, 0.0]);
}

/// Two rows of 0.4 fr are 40px high each, and then have 80px to share.
#[test]
fn small_fractions_of_the_height() {
    let html = "<div id=x style='display:grid;grid-template-rows:repeat(2,minmax(0,.4fr))'>\
                <p style='margin:0;height:100px;grid-row:2'></p></div>";
    assert_eq!(at(html)[3], 80.0);
    assert_eq!(
        at(&html.replace("id=x", "").replace("<p ", "<p id=x "))[1],
        32.0
    );
}

/// Its own sizes do not matter in an axis in which a subgrid takes tracks.
#[test]
fn subgrids_fill_their_tracks() {
    for css in [
        "width:50px",
        "width:150px",
        "max-width:50px",
        "min-width:150px",
    ] {
        for lanes in ["", "-lanes"] {
            let html = format!(
                "<div style='display:inline-grid;grid-template:100px/100px'><div id=x \
                 style='display:grid{lanes};grid-template-columns:subgrid;{css};\
                 justify-self:baseline'></div></div>"
            );
            assert_eq!(at(&html), [0.0, 0.0, 100.0, 100.0], "{css} {lanes}");
        }
    }
}

/// Automatic margins do not become negative.
#[test]
fn large_items_with_automatic_margins() {
    for css in [
        "margin-left:auto;justify-self:end",
        "margin-top:auto;align-self:end",
    ] {
        let html = format!(
            "<div style='display:grid;grid-template:50px/50px'>\
             <div id=x style='width:100px;height:100px;{css}'></div></div>"
        );
        assert_eq!(at(&html), [0.0, 0.0, 100.0, 100.0], "{css}");
    }
}

/// The last baseline of lanes is one of those at their ends, if they have one.
#[test]
fn last_baselines_of_lanes() {
    let at = |last: &str| {
        at(&format!(
            "<style>p{{margin:0;font:10px/20px serif}}</style>\
             <div style='display:flex;align-items:last baseline'><p id=x>a</p>\
             <div style='display:grid-lanes;grid-template-columns:50px 50px'>\
             <p style='height:30px'>a</p><p style='height:80px'>a</p>\
             <p style='height:60px'>{last}</p></div></div>"
        ))[1]
    };
    assert_eq!((at("a"), at("")), (30.0, 0.0));
}

/// Only what is first or last in a track of lanes has to do with their
/// baselines, and an edge of it if none of them has one.
#[test]
fn baselines_at_the_ends_of_lanes() {
    let at = |align: &str, css: &str, inner: &str| {
        let html = format!(
            "<style>p{{margin:0;font:10px/20px serif}}</style>\
             <div style='display:flex;align-items:{align} baseline;padding-top:100px'>\
             <p id=x>a</p>\
             <div style='display:grid-lanes;grid-template-columns:50px 50px;{css}'>\
             {inner}</div></div>"
        );
        let p = page(&html, 0.0);
        (p.at("x")[1], p.at("y")[1])
    };
    let item = |h: i32, css: &str, text: &str| format!("<p style='height:{h}px;{css}'>{text}</p>");
    // The text of the second one is lower, but not at the end of its track.
    let low = "display:flex;align-items:end";
    let inner = "<p id=y style='height:30px'>a</p>".to_string()
        + &item(80, low, "a")
        + &item(50, "", "a")
        + &item(90, "", "");
    let (x, y) = at("last", "", &inner);
    assert_eq!(x - y, 30.0);
    // None at the ends: the lowest edge, on which the line of `x` stands.
    let inner = "<p id=y style='height:20px'>a</p>".to_string()
        + &item(30, "", "")
        + &item(60, "", "")
        + &item(10, "", "");
    let (x, y) = at("last", "", &inner);
    let line = at("last", "", "<p id=y>a</p>");
    assert_eq!(line.0, line.1);
    assert!(x - y > 60.0 && x - y < 80.0, "{x} {y}");
    // What a margin pulls to the top is not the first one there.
    let inner = "<p id=y style='height:30px'>a</p>".to_string()
        + &item(90, "", "")
        + &item(20, "margin-top:-25px", "a");
    let (x, y) = at("first", "", &inner);
    assert_eq!(x, y);
}

/// The baselines of columns are those of the first and last line in each.
#[test]
fn baselines_of_columns() {
    let at = |align: &str, inner: &str| {
        let html = format!(
            "<style>p{{margin:0;font:10px/20px serif;break-inside:avoid}}</style>\
             <div style='display:flex;align-items:{align} baseline;padding-top:100px'>\
             <p id=x>a</p><div style='columns:2;column-gap:0;width:100px'>{inner}</div></div>"
        );
        let p = page(&html, 0.0);
        p.at("x")[1] - p.at("y")[1]
    };
    let pulled = "<p id=y style='height:40px'>a</p><p style='margin-top:-30px'>a</p>\
                  <p style='height:40px;break-before:column'></p>";
    assert_eq!(at("first", pulled), 0.0);
    let hanging = "<p id=y style='height:20px'>a</p>\
                   <p style='height:1px;padding-top:9px;break-before:column'>a</p>\
                   <p style='height:20px;line-height:4px'>a</p>";
    assert_eq!(at("last", hanging), 2.0);
}
/// Collapsed items leave the height of the line and nothing else.
#[test]
fn collapsed_flex_items() {
    let gone = "<p style='visibility:collapse;width:20px;height:40px;margin:0'></p>";
    let item = "<p id=x style='width:30px;margin:0'></p>";
    let boxed = |inner: &str| {
        format!("<div style='display:flex;float:left;gap:10px;align-items:stretch'>{inner}</div>")
    };
    for inner in [format!("{gone}{item}"), format!("{item}{gone}")] {
        assert_eq!(at(&boxed(&inner)), [0.0, 0.0, 30.0, 40.0]);
        let outer = boxed(&inner)
            .replace("id=x", "")
            .replace("<div", "<div id=x");
        assert_eq!(at(&outer), [0.0, 0.0, 30.0, 40.0]);
    }
}

/// The width follows the height of a picture, whatever is beside it.
#[test]
fn pictures_as_high_as_their_block() {
    let html = "<div style='height:200px;width:300px'><div></div>\
                <canvas id=x width=100 height=100 style='height:100%'></canvas></div>";
    assert_eq!(at(html), [0.0, 0.0, 200.0, 200.0]);
}

/// Items of a subgrid stay in its tracks, whatever lines they ask for.
#[test]
fn lines_that_a_subgrid_does_not_have() {
    for inner in ["grid", "grid-lanes"] {
        for (lines, y, h) in [
            ("missing / span 2", 90.0, 40.0),
            ("missing -1 / span 2", 0.0, 20.0),
            ("a 8 / span 2", 90.0, 40.0),
            ("span 2 / a -8", 0.0, 20.0),
            ("2 / span a 8", 20.0, 110.0),
            ("span a 8 / 3", 0.0, 50.0),
            ("span a / a 8", 90.0, 40.0),
            ("span b / b 8", 0.0, 130.0),
        ] {
            let html = format!(
                "<div style='display:grid;grid-template-rows:10px 20px 30px [a] 40px 40px 50px'>\
                 <div style='display:{inner};grid-template-rows:subgrid;grid-row:2/6'>\
                 <p id=x style='margin:0;grid-row:{lines}'></p></div></div>"
            );
            let r = at(&html);
            assert_eq!((r[1] - 10.0, r[3]), (y, h), "{inner} {lines}");
        }
    }
}

/// Boxes out of flow find the names of lanes that have subgrids.
#[test]
fn names_of_lanes_around_subgrids() {
    let html = "<div style='position:relative;width:200px;height:200px;display:grid-lanes;\
                grid-template-rows:20px 40px [a] 60px [a] 30px'>\
                <div style='display:grid-lanes;grid-template-rows:subgrid;grid-row:2/4'>\
                <p id=x style='margin:0;position:absolute;top:0;bottom:0;grid-row:a/a 2'></p></div></div>";
    let r = at(html);
    assert_eq!((r[1], r[3]), (60.0, 60.0));
}

/// Scripts see tracks as they are without `zoom`.
#[test]
fn tracks_in_what_is_larger() {
    let html = "<div style='zoom:2'><div id=x style='display:grid;zoom:1.5;\
                grid-template:fit-content(40px) / 30px 50px'><p style='height:400px;margin:0'>\
                </p></div></div><div id=y style='display:grid;grid-template-columns:30px'></div>";
    let p = page(html, 0.0);
    assert_eq!(p.at("x")[3], 1200.0);
    assert_eq!(p.template("x", false).as_deref(), Some("30px 50px"));
    assert_eq!(p.template("x", true).as_deref(), Some("400px"));
    assert_eq!(p.template("y", false).as_deref(), Some("30px"));
    assert_eq!((p.zoom_of("x"), p.zoom_of("y")), (3.0, 1.0));
}
