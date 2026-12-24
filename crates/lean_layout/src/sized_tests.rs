//! Tests of `calc-size()`.

use crate::tests::{page, survives};

/// Width and height of `#x` in a container of 200px with content of 50px by
/// 40px.
fn size(around: &str, style: &str) -> (f32, f32) {
    let p = page(&format!(
        "<style>body{{margin:0}}</style><div style='width:200px;{around}'>
         <div id=x style='{style}'><div style='width:50px;height:40px'></div></div></div>"
    ));
    let r = p.rect("x");
    (r.width, r.height)
}

#[test]
fn sizes_are_made_of_others() {
    for (style, want) in [
        ("width:calc-size(auto, size / 2)", (100.0, 40.0)),
        ("width:calc-size(max-content, size * 2)", (100.0, 40.0)),
        ("width:calc-size(any, 10% + 3px)", (23.0, 40.0)),
        ("height:calc-size(auto, size * 2 + 5px)", (200.0, 85.0)),
        ("height:calc-size(any, 10% + 5px)", (200.0, 5.0)),
        ("height:calc-size(10%, size + 5px)", (200.0, 45.0)),
        (
            "height:9px;min-height:calc-size(min-content, size / 2)",
            (200.0, 20.0),
        ),
        (
            "height:99px;max-height:calc-size(fit-content, size + 1px)",
            (200.0, 41.0),
        ),
        ("float:left;width:calc-size(auto, size + 1px)", (51.0, 40.0)),
        // It is the size that `box-sizing` names.
        (
            "padding:5px;height:calc-size(auto, size * 2)",
            (200.0, 90.0),
        ),
        (
            "padding:5px;box-sizing:border-box;height:calc-size(auto, size * 2)",
            (200.0, 100.0),
        ),
    ] {
        assert_eq!(size("", style), want, "{style}");
    }
    for (around, style, want) in [
        (
            "display:flex",
            "min-width:calc-size(auto, size + 9px);flex:0 0 0",
            (59.0, 40.0),
        ),
        (
            "display:flex",
            "flex:0 0 calc-size(auto, size * 2)",
            (100.0, 40.0),
        ),
        (
            "display:flex;flex-direction:column",
            "flex:0 0 calc-size(content, size * 2)",
            (200.0, 80.0),
        ),
        (
            "display:flex;flex-direction:column",
            "flex:0 0 auto;height:calc-size(auto, size * 2)",
            (200.0, 80.0),
        ),
        (
            "display:grid;height:100px",
            "height:calc-size(stretch, size / 2)",
            (200.0, 50.0),
        ),
        (
            "height:100px",
            "height:calc-size(stretch, size / 2)",
            (200.0, 50.0),
        ),
    ] {
        assert_eq!(size(around, style), want, "{around}: {style}");
    }
}

/// Twice as much for each box in a box would never end.
#[test]
fn deep_ones_are_fast() {
    for style in [
        "display:flex;flex-direction:column;min-height:calc-size(auto,size + 1px);flex-basis:calc-size(content,size)",
        "display:flex;height:calc-size(auto,size + 1px);min-width:calc-size(auto,size + 1px)",
        "display:grid;height:calc-size(auto,size + 1px);width:calc-size(fit-content,size + 1px)",
    ] {
        let open = format!("<div style='{style}'>").repeat(60);
        survives(&format!("{open}text"));
    }
}
