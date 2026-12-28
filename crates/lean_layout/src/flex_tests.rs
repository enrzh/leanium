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
