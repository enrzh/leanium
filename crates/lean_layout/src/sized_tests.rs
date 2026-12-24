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

/// Items that fill their line or area do so with the calculation, once.
#[test]
fn parts_of_a_line() {
    let mut wrong = Vec::new();
    for (around, style, want) in [
        (
            "display:flex;height:100px",
            "height:calc-size(auto, size / 2)",
            (50.0, 50.0),
        ),
        (
            "display:grid;height:100px",
            "height:calc-size(auto, size / 2)",
            (200.0, 50.0),
        ),
        (
            "display:grid",
            "width:calc-size(auto, size / 4)",
            (50.0, 40.0),
        ),
        (
            "display:flex;flex-direction:column",
            "width:calc-size(auto, size / 4)",
            (50.0, 40.0),
        ),
        // It is what makes the line as high as that.
        (
            "display:flex",
            "height:calc-size(auto, size / 2)",
            (50.0, 20.0),
        ),
        (
            "display:grid",
            "height:calc-size(auto, size / 2)",
            (200.0, 20.0),
        ),
        (
            "display:flex;height:100px",
            "max-height:30px;height:calc-size(auto, size / 2)",
            (50.0, 30.0),
        ),
        (
            "display:flex;height:100px;align-items:end",
            "height:calc-size(auto, size / 2)",
            (50.0, 20.0),
        ),
        (
            "display:flex;height:100px",
            "height:calc-size(max-content, size / 2)",
            (50.0, 20.0),
        ),
        (
            "display:flex;align-items:center",
            "height:calc-size(min-content, size * 2)",
            (50.0, 80.0),
        ),
        (
            "display:grid;height:100px",
            "height:calc-size(fit-content, size / 2)",
            (200.0, 20.0),
        ),
        (
            "display:grid;height:100px;align-items:end",
            "height:calc-size(auto, size / 2)",
            (200.0, 20.0),
        ),
        (
            "display:grid;justify-items:end",
            "width:calc-size(auto, size / 2)",
            (25.0, 40.0),
        ),
        (
            "display:flex;flex-flow:column;align-items:end",
            "width:calc-size(auto, size / 2)",
            (25.0, 40.0),
        ),
        (
            "display:flex;flex-flow:column;align-items:end",
            "overflow:hidden;height:calc-size(auto, size / 2)",
            (50.0, 20.0),
        ),
        (
            "display:flex;flex-flow:row wrap",
            "height:calc-size(auto, size / 2)",
            (50.0, 20.0),
        ),
        (
            "display:flex;flex-flow:column wrap",
            "width:calc-size(max-content, size / 2)",
            (25.0, 40.0),
        ),
    ] {
        let got = size(around, style);
        if got != want {
            wrong.push(format!("{around}: {style}: {got:?} not {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let p = page(
        "<div style='display:flex;width:200px'><div id=x style='height:calc-size(auto, size / 2)'>\
         <div style='width:50px;height:40px'></div></div><div style='width:9px;height:80px'></div></div>",
    );
    assert_eq!(p.rect("x").height, 40.0);
}

#[test]
fn ratios_grow_up_to_a_limit() {
    for (style, want) in [
        ("width:100px;aspect-ratio:5", 40.0),
        ("width:100px;aspect-ratio:5;max-height:30px", 30.0),
        (
            "width:100px;aspect-ratio:5;height:calc-size(auto, size + 1px)",
            40.0,
        ),
        (
            "width:100px;aspect-ratio:5;max-height:30px;height:calc-size(auto, size)",
            30.0,
        ),
        ("width:100px;aspect-ratio:5;overflow:hidden", 20.0),
    ] {
        assert_eq!(size("", style).1, want, "{style}");
    }
    // The quirk that the body fills the window is not for calculations.
    let p = crate::tests::raw(
        "<style>body{height:calc-size(auto,size)}</style><body id=x><div style='height:9px'>",
    );
    assert_eq!(p.rect("x").height, 9.0);
}

/// Their margins do not count twice.
#[test]
fn items_with_margins_have_room() {
    let p = page(
        "<div style='display:grid;width:300px;grid-template-columns:auto 1fr'>\
         <div id=x style='margin:0 20px;justify-self:center'>\
         <i style='display:inline-block;width:50px;height:20px'></i>\
         <i style='display:inline-block;width:50px;height:20px'></i></div></div>",
    );
    assert_eq!((p.rect("x").x, p.rect("x").height < 40.0), (20.0, true));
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

/// An animation from or to `auto` starts or ends at `calc-size(auto, size)`,
/// so nothing may jump there.
#[test]
fn auto_is_the_same_in_a_calculation() {
    let inside = "<div class=k style='width:50px;height:40px'></div>\
        <div class=k style='width:30px;height:50%'></div>some text here";
    let mut wrong = Vec::new();
    for (doctype, vertical) in [
        ("<!doctype html>", ""),
        ("", ""),
        ("<!doctype html>", "#x{writing-mode:vertical-rl}"),
        ("<!doctype html>", "#o{writing-mode:vertical-rl}"),
    ] {
        for around in [
            "width:300px",
            "width:300px;height:200px",
            "display:flex;width:300px;height:200px",
            "display:flex;width:300px",
            "display:flex;width:300px;height:200px;align-items:center",
            "display:flex;flex-direction:column;width:300px;height:200px",
            "display:flex;flex-direction:column;width:300px;align-items:start",
            "display:grid;width:300px;height:200px",
            "display:grid;width:300px;height:200px;place-items:center",
            "display:grid;width:300px;grid-template-columns:auto 1fr",
            "position:relative;width:300px;height:200px",
            "display:inline-block",
        ] {
            for style in [
                "",
                "float:left",
                "display:inline-block",
                "display:flex",
                "display:flex;flex-wrap:wrap;flex-direction:column",
                "display:grid",
                "display:table",
                "display:flow-root;margin:7px 5px;padding:3px",
                "position:absolute",
                "position:absolute;inset:10px 20px",
                "aspect-ratio:2",
                "aspect-ratio:2;width:80px",
                "aspect-ratio:2;height:80px",
                "justify-self:center",
                "columns:2",
                "overflow:hidden",
            ] {
                // Items with a ratio do not grow with their content yet, and
                // columns of vertical lines are measured in another way.
                let item = around.contains("flex") || around.contains("grid");
                if style.contains("ratio") && (item || !vertical.is_empty())
                    || style.contains("columns") && !vertical.is_empty()
                {
                    continue;
                }
                for tag in ["div", "button", "fieldset"] {
                    let boxes = |size: &str| {
                        let p = crate::tests::raw(&format!(
                            "{doctype}<style>body{{margin:0}} {vertical}</style>\
                             <div id=o style='{around}'><{tag} id=x style='{size};{style}'>{inside}</{tag}>\
                             <div id=after style='width:20px'>after</div></div>"
                        ));
                        ["o", "x", "after"].map(|id| p.rect(id))
                    };
                    let want = boxes("");
                    for size in ["width", "height"] {
                        let got = boxes(&format!("{size}:calc-size(auto, size)"));
                        let near = want.iter().zip(&got).all(|(a, b)| {
                            [a.x - b.x, a.y - b.y, a.width - b.width, a.height - b.height]
                                .iter()
                                .all(|d| d.abs() < 0.02)
                        });
                        if !near {
                            wrong.push(format!(
                                "{size} {tag} [{style}] in [{around}] {doctype}{vertical}: {:?} not {:?}",
                                got[1], want[1]
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}
