//! Where boxes go that are placed by lines, table parts and columns.

use crate::tests::page;

#[test]
fn table_parts_move_with_what_is_in_them() {
    let table = |group: &str, row: &str, caption: &str| {
        page(&format!(
            "<style>body{{margin:0}}td{{padding:0}}table{{border-spacing:0}}</style><table>\
             <caption id=c style='height:10px;{caption}'></caption><tbody style='{group}'>\
             <tr style='{row}'><td><div id=d style='width:50px;height:50px'></div></table>"
        ))
    };
    let at = |p: &crate::tests::Page, id: &str| (p.rect(id).x, p.rect(id).y);
    assert_eq!(at(&table("", "", ""), "d"), (0.0, 10.0));
    let p = table("position:relative;left:100px;top:5px", "", "");
    assert_eq!(at(&p, "d"), (100.0, 15.0));
    let p = table("position:relative;left:100px", "position:relative;top:7px", "");
    assert_eq!(at(&p, "d"), (100.0, 17.0));
    let p = table("", "", "position:relative;top:100px");
    assert_eq!((at(&p, "c"), at(&p, "d")), ((0.0, 100.0), (0.0, 10.0)));
}

#[test]
fn a_box_out_of_a_line_starts_next_to_floats() {
    let x = |around: &str, float: &str, display: &str| {
        let p = page(&format!(
            "<div id=p style='position:relative;width:100px;height:100px;{around}'>\
             <div style='height:50px'></div><div style='float:{float};width:40px;height:50px'></div>\
             <div id=a style='display:{display};position:absolute;width:10px;height:10px'></div></div>"
        ));
        let (r, around) = (p.rect("a"), p.rect("p"));
        assert_eq!(r.y - around.y, 50.0);
        r.x - around.x
    };
    assert_eq!(x("", "left", "inline"), 40.0);
    assert_eq!(x("", "left", "block"), 0.0);
    assert_eq!(x("", "right", "inline"), 0.0);
    assert_eq!(x("text-align:right", "right", "inline"), 60.0);
    assert_eq!(x("text-align:center", "right", "inline"), 30.0);
}

#[test]
fn an_inline_box_holds_from_its_first_piece_to_its_last() {
    let square = |w: u32| format!("<i style='display:inline-block;width:{w}px;height:20px'></i>");
    // Over two lines, from 30 in the first to 60 in the second.
    let p = page(&format!(
        "<div style='width:100px;font-size:0;line-height:0'>{}<span style='position:relative'>{}<br>{}\
         <b id=a style='position:absolute;left:0;top:0;width:5px;height:5px'></b>\
         <b id=z style='position:absolute;right:0;bottom:0;width:5px;height:5px'></b></span></div>",
        square(30),
        square(50),
        square(60)
    ));
    let (a, z) = (p.rect("a"), p.rect("z"));
    assert_eq!((a.x, z.right()), (30.0, 60.0));
    assert!(z.bottom() - a.y >= 20.0, "{a:?} {z:?}");
    // Around a block, also if there is nothing in front of it.
    for before in ["", "x"] {
        let p = page(&format!(
            "<span style='position:relative'>{before}<div id=d style='height:100px'></div>\
             <b id=a style='position:absolute;left:0;top:0;width:5px;height:5px'></b>y</span>"
        ));
        let (a, d) = (p.rect("a"), p.rect("d"));
        assert_eq!(a.x, 0.0);
        assert!(if before.is_empty() { a.y == d.y } else { a.y < d.y }, "{a:?} {d:?}");
    }
}

#[test]
fn columns_can_be_taken_away() {
    let table = |cols: &str, style: &str| {
        page(&format!(
            "<style>td{{padding:0}}</style><table id=t style='border-spacing:10px;{style}'>{cols}<tr>\
             <td id=a><div style='width:100px;height:20px'></div>\
             <td id=b><div style='width:50px;height:70px'></div><td id=c><div style='width:30px'></div></table>"
        ))
    };
    let p = table("", "");
    assert_eq!((p.rect("t").width, p.rect("t").height), (220.0, 90.0));
    for style in ["", "direction:rtl"] {
        let p = table("<col><col style='visibility:collapse'>", style);
        // Narrower, but as high as before.
        assert_eq!((p.rect("t").width, p.rect("t").height), (160.0, 90.0));
        assert_eq!((p.rect("a").width, p.rect("b").width, p.rect("c").width), (100.0, 0.0, 30.0));
    }
    let p = table("<colgroup span=3 style='visibility:collapse'></colgroup>", "");
    assert_eq!((p.rect("t").width, p.rect("t").height), (0.0, 90.0));
}
