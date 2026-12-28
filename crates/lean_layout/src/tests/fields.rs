use super::*;
use lean_paint::Color;

#[test]
fn values_choose_native_colours() {
    let p = page("<input type=color value='#12AB34' style='color:red'><input type=checkbox checked style='accent-color:yellow'>");
    assert!(p.fills().contains(&(18, 171, 52)));
    assert!(p.fills().contains(&(0, 0, 0)));
    assert_eq!(
        crate::controls::swatch(Some("#+aaaaa"), false),
        Color::BLACK
    );
    let p = page("<meter min=-10 max=0 low=-8 high=-2 optimum=-9 value=-1></meter><meter></meter><progress value=bad></progress>");
    let bars = &p.out.tree.controls;
    assert!((bars[0].value - 0.9).abs() < 0.001);
    assert_eq!(bars[1].value, 0.0);
    assert_eq!(bars[2].value, 0.0);
    assert!(p
        .paint()
        .commands()
        .iter()
        .any(|c| matches!(c, Command::FillRoundedRect(_, ink) if *ink == Color::rgb(205,40,40))));
}

#[test]
fn input_patterns_are_independent_of_placeholder_and_size() {
    let p = page("<style>::placeholder{display:none}</style><input id=a type=week size=1><input id=b type=week size=40><input id=c type=time><input id=d type=datetime-local>");
    assert_eq!(p.rect("a").width, p.rect("b").width);
    assert!(p.rect("c").width < p.rect("d").width);
    assert!(p.lines().iter().any(|s| s.contains("YYYY-Www")));
    let p = page("<input placeholder='one&#10;two'><textarea id=a rows=0 cols=0></textarea><textarea id=b></textarea>");
    assert!(p.lines().iter().any(|s| s.contains("onetwo")));
    assert_eq!(p.rect("a").width, p.rect("b").width);
    assert_eq!(p.rect("a").height, p.rect("b").height);
}

#[test]
fn select_sizes_and_displays_option_labels() {
    let p = page("<select id=a><option disabled label='Very long disabled label'>x<option label='OK'>ignored</select>
        <select id=b style='field-sizing:content'><option disabled label='Very long disabled label'>x<option label='OK'>ignored</select>");
    assert!(p.rect("a").width > p.rect("b").width);
    assert_eq!(p.lines().iter().filter(|s| s.as_str() == "OK").count(), 2);
}

#[test]
fn emphasis_skips_spaces_and_preserves_decoration() {
    let p = page("<div style='text-emphasis:filled dot red;text-emphasis-position:under;text-decoration:underline'>A B</div>");
    let list = p.paint();
    let marks: Vec<_> = list
        .text_runs()
        .iter()
        .filter(|r| r.color == Color::rgb(255, 0, 0))
        .collect();
    assert_eq!(marks.len(), 2);
    let base = list
        .text_runs()
        .iter()
        .find(|r| list.decoration(r).is_some())
        .unwrap();
    assert!(marks.iter().all(|r| r.origin.y > base.origin.y));
}

#[test]
fn dropped_letter_reserves_space() {
    let p = page("<style>p::first-letter{initial-letter:2}</style><p>Abc def</p>");
    assert!(p.paint().text_runs().iter().any(|r| r.size > 32.0));
}

#[test]
fn no_break_at_a_disabled_soft_hyphen() {
    let p = page("<div style='width:3ch;hyphens:none'>ab&shy;cdefg</div>");
    assert_eq!(p.lines().len(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn dictionary_breaks_obey_language_and_limits() {
    for (lang, word) in [("de-DE", "Silbentrennung"), ("en", "hyphenation")] {
        let count = |lang: &str, limits: &str| {
            let p = page(&format!("<div lang='{lang}' style='font:16px monospace;width:7ch;hyphens:auto;hyphenate-limit-chars:{limits}'>{word}</div>"));
            p.out.tree.frags.iter().filter(|f| f.hyphen).count()
        };
        assert!(count(lang, "auto") > 0);
        assert_eq!(count(lang, "30"), 0);
        assert_eq!(count("und", "auto"), 0);
    }
}

#[test]
fn lists_and_custom_triggers_use_their_own_contents() {
    let p = page("<select id=a multiple size=3><option selected>First<option>Next</select>
        <select id=b style='appearance:base-select'><button>Pick <selectedcontent></selectedcontent></button><option label='short'>Apple</select>");
    assert!(p.rect("a").height > 2.0 * p.rect("b").height);
    let lines = p.lines().join("|");
    assert!(lines.contains("Next"), "{lines}");
    assert!(lines.contains("Pick Apple"), "{lines}");
}

#[test]
fn file_and_value_text_use_control_styles() {
    let p = page("<input type=file id=a><input type=file id=b multiple style='field-sizing:content'><input value=Text style='text-decoration:underline red'>");
    assert!(p.lines().iter().any(|l| l == "Choose Files"));
    assert!(p.rect("b").width < p.rect("a").width);
    let list = p.paint();
    assert!(list.text_runs().iter().any(|r| list
        .decoration(r)
        .is_some_and(|d| d.color == Color::rgb(255, 0, 0))));
}

#[test]
fn range_positions_follow_steps() {
    let p =
        page("<input type=range min=0 max=10 step=2 value=5><input type=range max=NaN value=NaN>");
    assert_eq!(p.out.tree.controls[0].value, 0.6);
    assert_eq!(p.out.tree.controls[1].value, 0.5);
}

#[test]
fn pretty_moves_a_word_even_when_the_last_word_is_wide() {
    let layout = |wrap| {
        page(&format!("<div style='font:16px monospace;width:19.5ch;text-wrap:{wrap}'>aaaa aaaa aaaa aaaa bbbbbbbb</div>"))
    };
    let counts = |wrap| {
        layout(wrap)
            .lines()
            .iter()
            .map(|l| l.split_whitespace().count())
            .collect::<Vec<_>>()
    };
    assert_eq!(counts("wrap"), [4, 1]);
    assert_eq!(counts("pretty"), [3, 2]);
    assert_eq!(counts("balance"), [3, 2]);
}

#[test]
fn long_runs_of_manual_hyphens_do_not_lose_text() {
    let text = "ab\u{ad}".repeat(64) + "end";
    let p = page(&format!(
        "<div style='width:8ch;font:16px monospace'>{}</div>",
        text.replace('\u{ad}', "&shy;")
    ));
    assert!(p.lines().len() > 2);
    assert_eq!(p.lines().concat(), text);
}

#[test]
fn range_decimal_half_steps_go_up() {
    let p = page("<input type=range min=0 max=1 step=0.2 value=0.3>");
    assert_eq!(p.out.tree.controls[0].value, 0.4);
}

#[test]
fn color_inputs_use_css_colours() {
    assert_eq!(
        crate::controls::swatch(Some("#1234"), true),
        Color::rgba(17, 34, 51, 68)
    );
    let p = page("<input type=color value=red><input type=color value='#0f0'>");
    assert!(p.fills().contains(&(255, 0, 0)));
    assert!(p.fills().contains(&(0, 255, 0)));
}

#[test]
fn singular_spatial_faces_are_neither_painted_nor_hit() {
    let p = page("<section style='perspective:100px'><div id=f style='width:80px;height:80px;background:red;transform:scaleZ(0)'></div></section>");
    assert!(!p.fills().contains(&RED));
    let hit = p.out.hit_test(
        &p.doc,
        &fonts(),
        Rect::new(0.0, 0.0, 800.0, 600.0),
        Point::new(20.0, 20.0),
    );
    assert_ne!(hit.map(|h| h.node), Some(p.node("f")));
}

#[test]
fn perspective_culling_follows_parent_scroll() {
    let mut p = page("<section id=s style='width:120px;height:100px;overflow:auto;perspective:100px;perspective-origin:0 0'><div style='height:1000px'></div><div id=f style='width:40px;height:40px;background:red;transform:translateZ(50px)'></div><div style='height:150px'></div></section>");
    let node = p.node("s");
    assert_eq!(p.out.scroll_to(node, Point::new(0.0, 1000.0)).y, 1000.0);
    assert!(p.fills().contains(&RED));
    let hit = p.out.hit_test(
        &p.doc,
        &fonts(),
        Rect::new(0.0, 0.0, 800.0, 600.0),
        Point::new(20.0, 20.0),
    );
    assert_eq!(hit.map(|h| h.node), Some(p.node("f")));
}

#[test]
fn oversized_hyphen_uses_the_default_width() {
    let lines = |mark: &str| {
        let p = page(&format!("<div style='width:4ch;font:16px monospace;hyphenate-character:&quot;{mark}&quot;'>ab&shy;cd&shy;ef</div>"));
        p.out
            .tree
            .frags
            .iter()
            .filter(|f| f.hyphen)
            .map(|f| f.w.to_bits())
            .collect::<Vec<_>>()
    };
    let normal = lines("-");
    assert!(!normal.is_empty());
    assert_eq!(lines(&"X".repeat(8192)), normal);
}

#[test]
fn lists_reveal_the_selection_and_scroll_back_to_the_start() {
    let mut p = page("<select size=2 id=s><option>A<option>B<option>C<option selected>D</select>");
    let id = p.node("s");
    let mut index = BoxIndex::default();
    let area = p.out.area_box(id, &mut index).unwrap();
    assert!(area.scroll_y && area.offset.y > 0.0);
    assert!(p.out.list_row(id, 3, &mut index).unwrap().bottom() <= p.rect("s").height);
    p.out.scroll_to(id, Point::new(0.0, 0.0));
    assert_eq!(p.out.area_box(id, &mut index).unwrap().offset.y, 0.0);
}

#[test]
fn emphasis_counts_letters_in_ligatures_and_combining_sequences() {
    let p = page("<div style='font:24px serif;text-emphasis:filled dot red'>ffi a\u{301}</div>");
    assert_eq!(
        p.paint()
            .text_runs()
            .iter()
            .filter(|r| r.color == Color::rgb(255, 0, 0))
            .count(),
        4
    );
}
