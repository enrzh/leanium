//! Automatic minima and percentage bases of flex and grid items.

use crate::tests::page;

#[test]
fn scrolling_code_stays_in_its_column() {
    // Each column gets (420 - 20) / 2 = 200. In the grid the percentage
    // refers to that track. In the flex row the pre can shrink from the
    // 600px line to 184px of content plus 16px of padding.
    for (layout, width) in [
        (
            "display:grid;grid-template-columns:1fr 1fr",
            "calc(100% - 16px)",
        ),
        ("display:flex", "auto"),
    ] {
        let p = page(&format!(
            "<style>section{{width:420px;gap:20px;{layout}}}
             #text{{flex:none;width:200px}} pre{{margin:0;padding:0 8px;overflow-x:auto;width:{width}}}</style>
             <section><div id=text>Signals</div>\
             <pre id=port><span style='display:inline-block;width:600px'>code</span></pre></section>"
        ));
        assert_eq!(p.rect("port").width, 200.0, "{layout}");
        assert_eq!(p.rect("port").x, 220.0, "{layout}");
    }
}

#[test]
fn intrinsic_width_is_distinct_from_the_scroll_minimum() {
    // At min-content the unbreakable line still contributes 100px,
    // plus 8px of padding and 12px of margins.
    let p = page(
        "<div id=row style='display:flex;width:min-content'>\
         <pre style='margin:0 6px;padding:0 4px;overflow:auto'>\
         <span style='display:inline-block;width:100px'>code</span></pre></div>",
    );
    assert_eq!(p.rect("row").width, 120.0);
}

#[test]
fn clipping_alone_keeps_the_badge_minimum() {
    // The label leaves 90 - 70 = 20. The badge needs 30 + 2 * 6 = 42.
    for (overflow, want) in [
        ("overflow-x:clip", 42.0),
        ("overflow:clip", 42.0),
        ("contain:paint", 42.0),
        ("overflow:hidden", 20.0),
        ("overflow:auto", 20.0),
        ("overflow:clip;min-width:0", 20.0),
    ] {
        let p = page(&format!(
            "<nav style='display:flex;width:90px'><span style='flex:none;width:70px'>Themes</span>\
             <span id=badge style='white-space:nowrap;padding:0 6px;{overflow}'>\
             <span style='display:inline-block;width:30px'>New</span></span></nav>"
        ));
        assert_eq!(p.rect("badge").width, want, "{overflow}");
    }
}

#[test]
fn grid_automatic_minimum_depends_on_overflow_and_tracks() {
    // A single 1fr track has an auto minimum. A fixed zero minimum or
    // scrollable overflow lets it take just the remaining 120 - 40.
    for (track, overflow, want) in [
        ("1fr", "clip", 180.0),
        ("1fr", "auto", 80.0),
        ("minmax(0,1fr)", "clip", 80.0),
    ] {
        let p = page(&format!(
            "<div style='width:120px;display:grid;grid-template-columns:40px {track}'>\
             <div></div><div id=x style='overflow-x:{overflow}'><div style='width:180px'></div></div></div>"
        ));
        assert_eq!(p.rect("x").width, want, "{track} {overflow}");
    }
}

#[test]
fn percentages_use_the_grid_area() {
    // The second area is 1200 - 300 = 900, so 100% - 78px = 822px.
    for size in [
        "width:calc(100% - 78px)",
        "width:100%;max-width:calc(100% - 78px)",
        "width:10px;min-width:calc(100% - 78px)",
    ] {
        let p = page(&format!(
            "<div style='width:1200px;display:grid;grid-template-columns:300px 1fr'>\
             <div></div><div id=x style='{size};justify-self:center'></div></div>"
        ));
        assert_eq!(p.rect("x").width, 822.0, "{size}");
        assert_eq!(p.rect("x").x, 339.0, "{size}");
    }
}

#[test]
fn calculated_flex_basis_needs_a_definite_main_size() {
    // The indefinite column uses content. In the other, half of 200 less
    // 10 is 90, regardless of the 400px inline size.
    for (height, want) in [("auto", 35.0), ("200px", 90.0)] {
        let p = page(&format!(
            "<div style='display:flex;flex-direction:column;width:400px;height:{height}'>\
             <div id=x style='flex-basis:calc(50% - 10px)'><div style='height:35px'></div></div></div>"
        ));
        assert_eq!(p.rect("x").height, want, "{height}");
    }
}

#[test]
fn maximum_height_does_not_override_preferred_width() {
    // 75% of 1096 = 822. Only the derived 411px height is capped at
    // 342px. Transferring that cap back would incorrectly give 684px.
    for layout in ["flex", "grid"] {
        let p = page(&format!(
            "<div style='display:{layout};width:1096px;align-items:start'>\
             <div id=x style='width:75%;aspect-ratio:2;max-height:342px'></div></div>"
        ));
        let r = p.rect("x");
        assert_eq!((r.width, r.height), (822.0, 342.0), "{layout}");
    }
}

#[test]
fn stretched_ratio_ignores_cyclic_max_width() {
    // The line is 120px high, capped at 90 on the stretched item.
    // The percentage has no basis until the row gets its 2 * 90 width.
    let p = page(
        "<div id=row style='display:flex;width:max-content;height:120px'>\
         <div style='aspect-ratio:2;max-height:90px;max-width:100%'></div></div>",
    );
    assert_eq!(p.rect("row").width, 180.0);
}

#[test]
fn clipping_preserves_the_content_minimum_of_a_ratio_box() {
    // At 2:1, 100px would give 50px of height. A non-scrollable
    // automatic minimum accommodates the 70px child.
    for (overflow, want) in [("clip", 70.0), ("hidden", 50.0)] {
        let p = page(&format!(
            "<div style='display:flex;align-items:start'>\
             <div id=x style='width:100px;aspect-ratio:2;overflow:{overflow}'>\
             <div style='height:70px'></div></div></div>"
        ));
        assert_eq!(p.rect("x").height, want, "{overflow}");
    }
}

#[test]
fn wrapped_lines_reach_fractional_cross_end() {
    for align in ["space-between", "stretch"] {
        let size = if align == "stretch" { "min-height" } else { "height" };
        for tenth in 1..10 {
            let p = page(&format!(
                "<style>section{{display:flex;flex-wrap:wrap;width:10px;height:40.{tenth}px;align-content:{align}}}
                div{{width:10px;{size}:5px}}</style><section id=box>{}<div id=last></div></section>",
                "<div></div>".repeat(7)
            ));
            let last = p.rect("last");
            let container = p.rect("box");
            assert_eq!(
                f64::from(last.y) + f64::from(last.height),
                f64::from(container.y) + f64::from(container.height),
                "{align} 40.{tenth}px"
            );
        }
    }
}

#[test]
fn space_between_preserves_unequal_items_on_the_same_line() {
    for short_first in [false, true] {
        let p = page(&format!(
            "<style>section{{display:flex;flex-wrap:wrap;width:20px;height:4096px;
             align-content:space-between;align-items:flex-start}}
             div{{width:10px;height:2048px}} #first{{width:20px;order:-2}}
             #short{{height:2047.99951171875px;order:{}}}</style>
             <section><div id=first></div><div id=tall></div><div id=short></div></section>",
            if short_first { -1 } else { 0 }
        ));
        assert_eq!(p.rect("first").y, 0.0);
        let tall = p.rect("tall");
        let short = p.rect("short");
        assert_eq!(tall.y, 2048.0);
        assert_eq!(short.height, 2048.0 - 1.0 / 2048.0);
        assert_eq!(short.y, tall.y);
        assert_eq!(short.x, if short_first { 0.0 } else { 10.0 });
    }
}

#[test]
fn space_between_corrects_only_the_final_wrapped_line() {
    for tenth in 1..10 {
        let p = page(&format!(
            "<style>section{{display:flex;flex-wrap:wrap;width:20px;height:40.{tenth}px;
             align-content:space-between;align-items:flex-start}}
             div{{width:20px;height:5px}} #short,#last{{width:10px}} #short{{height:2px}}</style>
             <section id=box>{}<div id=prev></div><div id=short></div><div id=last></div></section>",
            "<div></div>".repeat(6)
        ));
        let short = p.rect("short");
        let last = p.rect("last");
        assert!(p.rect("prev").y + 5.0 < short.y);
        assert_eq!((short.x, short.height, last.x), (0.0, 2.0, 10.0));
        assert_eq!(short.y, last.y, "40.{tenth}px");
        assert_eq!(f64::from(last.y) + 5.0, f64::from(p.rect("box").height));
    }
}

#[test]
fn space_between_does_not_move_a_single_padded_line() {
    let p = page(
        "<section style='display:flex;flex-wrap:wrap;width:20px;height:2048px;
         padding-top:2048px;align-content:space-between;align-items:flex-start'>
         <div id=a style='width:10px;height:2047.99951171875px'></div>
         <div id=b style='width:10px;height:2px'></div></section>",
    );
    assert_eq!((p.rect("a").y, p.rect("b").y), (2048.0, 2048.0));
}

fn stretch_sizes(direction: &str, main: &str, cross: &str) {
    // All differences fit inside the end-edge rounding tolerance.
    let delta = 1.0 / 2048.0;
    for (first, last, expected) in [
        ("auto", format!("max-{cross}:2047.99951171875px"), 2048.0 - delta),
        ("2048px", format!("min-{cross}:2048.00048828125px"), 2048.0 + delta),
        ("2048px", format!("{cross}:2047.99951171875px"), 2048.0 - delta),
        ("1px", format!("max-{cross}:2046.99951171875px;padding:0.5px"), 2048.0 - delta),
    ] {
        let p = page(&format!(
            "<style>section{{display:flex;flex-direction:{direction};flex-wrap:wrap;align-content:stretch;
             align-items:stretch;{main}:10px;{cross}:4096px}} div{{{main}:10px}}</style>
             <section><div style='{cross}:{first}'></div><div id=last style='{last}'></div></section>"
        ));
        let b = p.rect("last");
        let size = if direction == "row" { b.height } else { b.width };
        assert_eq!(size, expected, "{direction} {last}");
    }
}

#[test]
fn stretch_preserves_height_limits_and_fixed_height() {
    stretch_sizes("row", "width", "height");
}

#[test]
fn stretch_preserves_width_limits_and_fixed_width() {
    stretch_sizes("column", "height", "width");
}

fn check_cross_overflow(align: &str, row: bool) {
    let (direction, main, cross, gap) = if row {
        ("row", "width", "height", "row-gap")
    } else {
        ("column", "height", "width", "column-gap")
    };
    // The lines plus their mandatory gap exceed the container by exactly 1/2048 px.
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:{align};
         align-items:stretch;{main}:20px;{cross}:4096px;{gap}:1px}}
         div{{{main}:10px}} #first{{{main}:20px;{cross}:2048px}}
         #fixed{{{cross}:2047.00048828125px}}</style>
         <section><div id=first></div><div id=fixed></div><div id=auto></div></section>"
    ));
    let axis = |id| {
        let b = p.rect(id);
        if row { (b.y, b.height) } else { (b.x, b.width) }
    };
    let (start, size) = axis("first");
    assert_eq!((start, size), (0.0, 2048.0));
    for id in ["fixed", "auto"] {
        let (pos, extent) = axis(id);
        assert_eq!(pos - (start + size), 1.0, "{direction} {align} {id}");
        assert_eq!(extent, 2047.0 + 1.0 / 2048.0, "{direction} {align} {id}");
    }
}

#[test]
fn cross_overflow_preserves_row_gap() {
    check_cross_overflow("space-between", true);
}

#[test]
fn cross_overflow_preserves_column_gap() {
    check_cross_overflow("space-between", false);
}

#[test]
fn cross_overflow_preserves_stretched_height() {
    check_cross_overflow("stretch", true);
}

#[test]
fn cross_overflow_preserves_stretched_width() {
    check_cross_overflow("stretch", false);
}

fn stretch_at_offset(
    row: bool,
    offset: &str,
    available: &str,
    first: &str,
    minimum: &str,
    expected: f32,
) {
    let (direction, main, cross, padding) = if row {
        ("row", "width", "height", "padding-top")
    } else {
        ("column", "height", "width", "padding-left")
    };
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:20px;{cross}:{available}px;{padding}:{offset}px}}
         div{{{main}:10px}} #first{{{main}:20px;{cross}:{first}px}}
         #limited{{min-{cross}:{minimum}px}}</style>
         <section><div id=first></div><div id=limited></div><div id=auto></div></section>"
    ));
    let size = |id| {
        let b = p.rect(id);
        if row { b.height } else { b.width }
    };
    assert_eq!([size("limited"), size("auto")], [expected; 2], "{direction}");
}

fn large_offset(row: bool, first: &str, minimum: &str, expected: f32) {
    // At 8192px the position step is 16/16384px. The distributed
    // fraction is still representable in each item's local size.
    stretch_at_offset(row, "8192", "10.0009765625", first, minimum, expected);
}

#[test]
fn stretch_cannot_shrink_below_the_natural_line() {
    for row in [true, false] {
        stretch_at_offset(
            row,
            "5.000000476837158",
            "10.000007629394531",
            "3",
            "7.000006198883057",
            7.0 + 15.0 / 2097152.0,
        );
    }
}

#[test]
fn stretch_preserves_row_at_large_offset() {
    large_offset(true, "5.00042724609375", "5.000244140625", 5.0 + 6.5 / 16384.0);
}

#[test]
fn stretch_preserves_column_at_large_offset() {
    large_offset(false, "5.00042724609375", "5.000244140625", 5.0 + 6.5 / 16384.0);
}

#[test]
fn stretch_preserves_unequal_rows_at_large_offset() {
    large_offset(true, "3.00042724609375", "7.000244140625", 7.0 + 6.5 / 16384.0);
}

#[test]
fn stretch_preserves_unequal_columns_at_large_offset() {
    large_offset(false, "3.00042724609375", "7.000244140625", 7.0 + 6.5 / 16384.0);
}

#[test]
fn stretch_does_not_enlarge_items_from_a_rounded_start() {
    // The rounded edge would give 7px, above both the natural line
    // and its correct stretched size. A minimum alone cannot catch it.
    for row in [true, false] {
        large_offset(row, "3.00042724609375", "6.9991455078125", 7.0 - 2.5 / 16384.0);
    }
}

fn fractional_stretch(row: bool, lines: usize, minimum: &str) {
    let (direction, main, cross) = if row {
        ("row", "width", "height")
    } else {
        ("column", "height", "width")
    };
    let (available, first) = if lines == 2 { (10, 8) } else { (12, 3) };
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:10px;{cross}:{available}px}}
         div{{{main}:10px;{cross}:{first}px}} #last{{{cross}:auto;min-{cross}:{minimum}px}}</style>
         <section>{}<div id=last></div></section>",
        "<div></div>".repeat(lines - 1)
    ));
    let b = p.rect("last");
    let (pos, size) = if row { (b.y, b.height) } else { (b.x, b.width) };
    // Accumulate the preceding line sizes independently of the measured box.
    let used = (lines - 1) as f32 * first as f32 + minimum.parse::<f32>().unwrap();
    let step = first as f32 + (available as f32 - used) / lines as f32;
    let start = (1..lines).fold(0.0_f32, |offset, _| offset + step);
    assert_eq!(pos, start, "{direction} {minimum}");
    assert_eq!(size, available as f32 - start, "{direction} {minimum}");
    assert_eq!(f64::from(pos) + f64::from(size), f64::from(available), "{direction} {minimum}");
}

#[test]
fn stretch_keeps_fractional_height_at_correct_end() {
    fractional_stretch(true, 2, "1.5000009536743164");
}

#[test]
fn stretch_keeps_fractional_width_at_correct_end() {
    fractional_stretch(false, 2, "1.5000009536743164");
}

#[test]
fn stretch_distributes_fractional_space_despite_accumulated_error() {
    for row in [true, false] {
        fractional_stretch(row, 4, "1.4999982118606567");
        fractional_stretch(row, 4, "1.4999955892562866");
    }
}

fn check_boundary(direction: &str, main: &str, cross: &str, count: usize, extent: &str, extra: &str) {
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:10px;{cross}:{extent}px}}
         div{{{main}:10px;min-{cross}:1px}} {extra}</style>
         <section id=box>{}<div id=prev></div><div id=last></div></section>",
        "<div></div>".repeat(count - 2)
    ));
    let bounds = |id| {
        let b = p.rect(id);
        if direction == "row" { (b.y, b.height) } else { (b.x, b.width) }
    };
    let (prev, size) = bounds("prev");
    let (last, length) = bounds("last");
    let (_, end) = bounds("box");
    assert_eq!(last, prev + size, "{direction} {count} lines in {extent}px");
    assert_eq!(
        f64::from(last) + f64::from(length),
        f64::from(end),
        "{direction} {count} lines in {extent}px"
    );
}

fn check_stretched_boundaries(direction: &str, main: &str, cross: &str) {
    for (count, extent) in [(3, "4096"), (5, "4096"), (7, "4096"), (8, "40.2"), (11, "100")] {
        check_boundary(direction, main, cross, count, extent, "");
    }
}

#[test]
fn stretched_rows_share_the_last_boundary() {
    check_stretched_boundaries("row", "width", "height");
}

#[test]
fn stretched_columns_share_the_last_boundary() {
    check_stretched_boundaries("column", "height", "width");
}

fn mixed_stretch(direction: &str, main: &str, cross: &str) {
    for (count, extent, fixed, size) in [
        (10, "4096", 1, 1),
        (12, "4096", 1, 1),
        (7, "1024", 3, 5),
        (8, "40.2", 4, 2),
        (11, "100", 9, 3),
    ] {
        let extra = format!("div:nth-child({fixed}){{{cross}:{size}px}}");
        check_boundary(direction, main, cross, count, extent, &extra);
    }
}

#[test]
fn mixed_stretch_rows_keep_the_shared_edge() {
    mixed_stretch("row", "width", "height");
}

#[test]
fn mixed_stretch_columns_keep_the_shared_edge() {
    mixed_stretch("column", "height", "width");
}

#[test]
fn fixed_siblings_keep_their_line_start_and_size() {
    for (direction, main, cross) in [("row", "width", "height"), ("column", "height", "width")] {
        let p = page(&format!(
            "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
             align-items:stretch;{main}:20px;{cross}:4096px}}
             div{{{main}:10px;min-{cross}:1px}} .fixed{{{cross}:1px}}</style>
             <section>{}<div id=prev></div><div class=fixed></div>
             <div id=fixed class=fixed></div><div id=last></div></section>",
            "<div></div><div></div>".repeat(10)
        ));
        let bounds = |id| {
            let b = p.rect(id);
            if direction == "row" { (b.y, b.height) } else { (b.x, b.width) }
        };
        let (prev, size) = bounds("prev");
        let (last, length) = bounds("last");
        assert_eq!(bounds("fixed"), (prev + size, 1.0), "{direction}");
        assert_eq!(last, prev + size, "{direction}");
        assert_eq!(f64::from(last) + f64::from(length), 4096.0, "{direction}");
    }
}

fn unequal_stretch(count: usize, extent: f32, index: usize, fixed: bool, first: f64, last_min: f64, expected: (f32, f32)) {
    for (direction, main, cross) in [("row", "width", "height"), ("column", "height", "width")] {
        let prefix = if fixed { "" } else { "min-" };
        let items = (1..count).map(|i| format!("<div id=line{i}></div>")).collect::<String>();
        let p = page(&format!(
            "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
             align-items:stretch;{main}:10px;{cross}:{extent}px}}
             div{{{main}:10px;min-{cross}:1px}} div:nth-child({index}){{{prefix}{cross}:{first}px}}
             #last{{min-{cross}:{last_min}px}}</style>
             <section>{items}<div id=last></div></section>"
        ));
        let b = p.rect("last");
        let (start, size) = if direction == "row" { (b.y, b.height) } else { (b.x, b.width) };
        let (edge, rounded) = expected;
        // A fixed item may end inside the preceding line.
        if !fixed || index != count - 1 {
            let prev = p.rect(&format!("line{}", count - 1));
            assert_eq!(if direction == "row" { prev.y + prev.height } else { prev.x + prev.width }, edge);
        }
        assert_eq!((start, size), (edge, rounded), "{direction} {count} lines");
        assert_eq!(f64::from(start) + f64::from(size), f64::from(extent));
        let special = p.rect(&format!("line{index}"));
        let used = if direction == "row" { special.height } else { special.width };
        assert_eq!(used, if fixed { first as f32 } else { edge });
        assert!(size >= last_min as f32);
    }
}

#[test]
fn unequal_minima_preserve_correct_stretch() {
    unequal_stretch(2, 10.0, 1, false, 8.0, 1.5000009536743164, (8.25, 1.75));
}

#[test]
fn fixed_first_preserves_correct_stretch() {
    unequal_stretch(2, 10.0, 1, true, 8.0, 1.5000009536743164, (8.25, 1.75));
}

#[test]
fn mixed_seven_lines_preserve_correct_stretch() {
    unequal_stretch(7, 1024.0, 3, true, 5.0, 1.0, (878.2857, 145.7143));
}

#[test]
fn mixed_eight_lines_preserve_correct_stretch() {
    unequal_stretch(8, 40.2, 4, true, 2.0, 1.0, (35.3, 4.9000015));
}

fn stretched_percentage_child(direction: &str, main: &str, cross: &str) {
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:10px;{cross}:4096px}}
         div{{{main}:10px;min-{cross}:1px}} article{{{cross}:100%;{main}:1px}}</style>
         <section id=box><div></div><div id=prev></div>
         <div id=last><article id=child></article></div></section>"
    ));
    let bounds = |id| {
        let b = p.rect(id);
        if direction == "row" { (b.y, b.height) } else { (b.x, b.width) }
    };
    let (prev, size) = bounds("prev");
    let (last, length) = bounds("last");
    assert_eq!(last, prev + size);
    assert_eq!(f64::from(last) + f64::from(length), f64::from(bounds("box").1));
    assert_eq!(bounds("child").1, length);
}

#[test]
fn stretched_percentage_child_in_last_row() {
    stretched_percentage_child("row", "width", "height");
}

#[test]
fn stretched_percentage_child_in_last_column() {
    stretched_percentage_child("column", "height", "width");
}

fn stretch_with_gap(row: bool, count: usize, extent: f32, minimum: f32, gap: f32) {
    let (direction, main, cross) = if row {
        ("row", "width", "height")
    } else {
        ("column", "height", "width")
    };
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:10px;{cross}:{extent}px;{direction}-gap:{gap}px}}
         div{{{main}:10px;min-{cross}:{minimum}px}}</style>
         <section><div id=first></div>{}<div id=prev></div><div id=last></div></section>",
        "<div></div>".repeat(count - 3)
    ));
    let bounds = |id| {
        let b = p.rect(id);
        if row { (b.y, b.height) } else { (b.x, b.width) }
    };
    // Each subsequent line contributes its leading gap and its size
    // together to the running offset. Keep that order for fractional gaps.
    let step = bounds("first").1;
    let mut offset = step;
    for _ in 1..count - 1 {
        offset += gap + step;
    }
    let (start, size) = bounds("last");
    let case = format!("{direction}, {count} lines, gap {gap}");
    assert_eq!(start, offset + gap, "{case}");
    let (prev, length) = bounds("prev");
    if gap == 0.0 {
        assert_eq!(start, prev + length, "{case}");
    } else {
        assert!(start >= prev + length, "{case}");
    }
    assert!(size >= minimum, "{case}");
    assert_eq!(f64::from(start) + f64::from(size), f64::from(extent), "{case}");
}

#[test]
fn stretch_with_gap_nine_rows() {
    stretch_with_gap(true, 9, 2336.0, 32.0, 1.0 / 4096.0);
}

#[test]
fn stretch_with_gap_nine_columns() {
    stretch_with_gap(false, 9, 2336.0, 32.0, 1.0 / 4096.0);
}

#[test]
fn stretch_with_gap_twenty_three_rows() {
    stretch_with_gap(true, 23, 100.0, 1.0, 0.0);
}

#[test]
fn stretch_with_gap_twenty_three_columns() {
    stretch_with_gap(false, 23, 100.0, 1.0, 0.0);
}

#[test]
fn stretch_with_gap_preserves_offsets_and_ends() {
    for row in [true, false] {
        for count in [3, 5, 7, 9, 11, 17, 23, 31, 64, 101] {
            for gap in [0.0, 1.0 / 4096.0, 0.1, 0.25, 1.0, 3.5] {
                stretch_with_gap(row, count, 1024.0, 1.0, gap);
            }
        }
    }
}

fn wrapped_box_alignment(row: bool, alignment: &str, own: &str) -> [(f32, f32); 2] {
    let (orient, main, cross) = if row {
        ("horizontal", "width", "height")
    } else {
        ("vertical", "height", "width")
    };
    let p = page(&format!(
        "<style>section{{display:-webkit-box;-webkit-box-orient:{orient};
         flex-wrap:wrap;align-content:stretch;{main}:10px;{cross}:100px;{alignment}}}
         div{{{main}:10px;min-{cross}:10px;{own}}}</style>
         <section><div id=first></div><div id=last></div></section>"
    ));
    ["first", "last"].map(|id| {
        let b = p.rect(id);
        if row { (b.y, b.height) } else { (b.x, b.width) }
    })
}

#[test]
fn wrapped_box_start_preserves_row_heights() {
    assert_eq!(
        wrapped_box_alignment(true, "align-items:stretch;-webkit-box-align:start", ""),
        [(0.0, 10.0), (50.0, 10.0)]
    );
}

#[test]
fn wrapped_box_start_preserves_column_widths() {
    assert_eq!(
        wrapped_box_alignment(false, "align-items:stretch;-webkit-box-align:start", ""),
        [(0.0, 10.0), (50.0, 10.0)]
    );
}

#[test]
fn wrapped_box_ignores_modern_self_alignment() {
    for row in [true, false] {
        for align in ["start", "end", "center", "baseline"] {
            let rule = format!("align-items:stretch;-webkit-box-align:{align}");
            let bounds = wrapped_box_alignment(row, &rule, "align-self:stretch");
            assert_eq!(bounds.map(|(_, size)| size), [10.0, 10.0], "{row} {align}");
        }
    }
}

#[test]
fn wrapped_box_stretch_keeps_shared_and_final_edges() {
    for (direction, main, cross, orient) in [
        ("row", "width", "height", "horizontal"),
        ("column", "height", "width", "vertical"),
    ] {
        let extra = format!(
            "section{{display:-webkit-box;-webkit-box-orient:{orient};
             -webkit-box-align:stretch;align-items:end}}div{{align-self:start}}"
        );
        check_boundary(direction, main, cross, 3, "4096", &extra);
    }
}

fn exact_stretch_after_fixed(direction: &str, main: &str, cross: &str, scale: f64) {
    let end = 10.0 * scale;
    let first = 6.0 * scale;
    let minimum = 0.2500003 * scale;
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:10px;{cross}:{end}px}}
         div{{{main}:10px}} #first{{{cross}:{first}px}} #last{{min-{cross}:{minimum}px}}</style>
         <section><div id=first></div><div id=last></div></section>"
    ));
    let b = p.rect("last");
    let (start, size) = if direction == "row" { (b.y, b.height) } else { (b.x, b.width) };
    assert_eq!(f64::from(start), 7.875 * scale);
    assert_eq!(f64::from(start) + f64::from(size), end);
    assert_eq!(f64::from(size), 2.125 * scale);
}

#[test]
fn exact_stretch_row_after_fixed() {
    exact_stretch_after_fixed("row", "width", "height", 1.0);
}

#[test]
fn exact_stretch_column_after_fixed() {
    exact_stretch_after_fixed("column", "height", "width", 1.0);
}

#[test]
fn exact_stretch_subpixel_row() {
    exact_stretch_after_fixed("row", "width", "height", 1.0 / 16.0);
}

#[test]
fn exact_stretch_subpixel_column() {
    exact_stretch_after_fixed("column", "height", "width", 1.0 / 16.0);
}

#[test]
fn exact_stretch_large_row() {
    exact_stretch_after_fixed("row", "width", "height", 1024.0);
}

#[test]
fn exact_stretch_large_column() {
    exact_stretch_after_fixed("column", "height", "width", 1024.0);
}

fn empty_lines(row: bool, paired: bool, stretch: bool) {
    let (direction, main, cross) = if row {
        ("row", "width", "height")
    } else {
        ("column", "height", "width")
    };
    let length = if paired { 20 } else { 10 };
    let align = if stretch { "stretch" } else { "flex-start" };
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:{length}px;{cross}:100px}}
         div{{{main}:10px}} #last{{align-self:{align}}}</style>
         <section>{}<div id=prev></div>{}<div id=last></div></section>",
        "<div></div>".repeat(if paired { 3 } else { 1 }),
        if paired { "<div id=peer></div>" } else { "" },
    ));
    let bounds = |id| {
        let b = p.rect(id);
        if row { (b.y, b.height) } else { (b.x, b.width) }
    };
    let (prev, size) = bounds("prev");
    let (last, length) = bounds("last");
    let step = 100.0_f32 / 3.0;
    assert_eq!((prev, size), (step, step));
    assert_eq!(last, prev + size);
    if stretch {
        assert_eq!(f64::from(last) + f64::from(length), 100.0);
    } else {
        assert_eq!(length, 0.0);
    }
    if paired {
        assert_eq!(bounds("peer"), (last, 100.0 - last));
    }
}

#[test]
fn empty_lines_rows() {
    empty_lines(true, false, true);
}

#[test]
fn empty_lines_columns() {
    empty_lines(false, false, true);
}

#[test]
fn empty_lines_paired_rows() {
    empty_lines(true, true, true);
}

#[test]
fn empty_lines_paired_columns() {
    empty_lines(false, true, true);
}

#[test]
fn empty_lines_rows_respect_self_start() {
    empty_lines(true, true, false);
}

#[test]
fn empty_lines_columns_respect_self_start() {
    empty_lines(false, true, false);
}

fn determined_cross_size(row: bool, rule: &str, paired: bool) {
    let (direction, main, cross, ratio) = if row {
        ("row", "width", "height", "2")
    } else {
        ("column", "height", "width", "0.5")
    };
    let rule = if rule == "ratio" {
        format!("aspect-ratio:{ratio}")
    } else {
        rule.to_owned()
    };
    let length = if paired { 200 } else { 100 };
    let peer = if paired { "<div id=peer></div>" } else { "" };
    let p = page(&format!(
        "<style>section{{display:flex;flex-flow:{direction} wrap;align-content:stretch;
         align-items:stretch;{main}:{length}px;{cross}:200px}}
         #first{{{main}:{length}px;{cross}:30px}}
         #last,#peer{{{main}:100px}}
         #last{{overflow:clip;{rule}}}</style>
         <section><div id=first></div><div id=last>
         <div style='{cross}:70px'></div></div>{peer}</section>"
    ));
    let bounds = |id| {
        let b = p.rect(id);
        if row { (b.y, b.height) } else { (b.x, b.width) }
    };
    assert_eq!(bounds("last"), (80.0, 70.0), "{direction} {rule}");
    if paired {
        assert_eq!(bounds("peer"), (80.0, 120.0), "{direction} {rule}");
    }
}

#[test]
fn determined_cross_size_ratio_row() {
    determined_cross_size(true, "ratio", false);
}

#[test]
fn determined_cross_size_ratio_column() {
    determined_cross_size(false, "ratio", false);
}

#[test]
fn determined_cross_size_with_stretched_peer_row() {
    for rule in ["height:70px", "height:max-content", "align-self:flex-start", "ratio"] {
        determined_cross_size(true, rule, true);
    }
}

#[test]
fn determined_cross_size_with_stretched_peer_column() {
    for rule in ["width:70px", "width:max-content", "align-self:flex-start", "ratio"] {
        determined_cross_size(false, rule, true);
    }
}
