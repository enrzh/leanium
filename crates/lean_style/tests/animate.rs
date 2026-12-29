//! Animations and transitions over time.

use lean_dom::{Document, NodeId};
use lean_style::*;

struct Page {
    doc: Document,
    cx: StyleContext<'static>,
    sheets: SheetSet,
    map: StyleMap,
    tick: Tick,
    /// Asked for by [`Page::tick`].
    seen: bool,
}

impl Page {
    fn new(html: &str) -> Page {
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let cx = StyleContext::new(1000.0, 600.0).with_now(0.0);
        let sheets = collect_sheets(&doc, &cx);
        let map = compute_styles_with(&doc, &cx, &sheets);
        Page {
            doc,
            cx,
            sheets,
            map,
            tick: Tick::default(),
            seen: true,
        }
    }

    fn id(&self, id: &str) -> NodeId {
        let mut all = self.doc.descendants(self.doc.root());
        all.find(|n| self.doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    }

    fn style(&self, id: &str) -> &ComputedStyle {
        self.map.get(self.id(id)).unwrap()
    }

    fn get(&self, id: &str, property: &str) -> String {
        property_value(self.style(id), property).unwrap()
    }

    /// Sets an attribute and styles again.
    fn set(&mut self, id: &str, name: &str, value: &str) -> RestyleResult {
        let n = self.id(id);
        let change = StyleChange::attribute(&self.doc, n, name);
        self.doc.set_attr(n, name, value).unwrap();
        self.restyle(&[change])
    }

    fn restyle(&mut self, changes: &[StyleChange]) -> RestyleResult {
        self.map.restyle(&self.doc, &self.cx, &self.sheets, changes)
    }

    /// Moves on; returns the events.
    fn tick(&mut self, now: f64) -> Vec<String> {
        self.cx.now = Some(now);
        let seen = self.seen;
        let (map, tick) = (&mut self.map, &mut self.tick);
        map.tick(&self.doc, &self.cx, &self.sheets, &[], &|_, _| seen, tick);
        let text = |e: &AnimationEvent| {
            let id = self.doc.attr_by_name(e.node, "id").unwrap_or("");
            format!(
                "{} {id}{} {} {}",
                e.kind.as_str(),
                e.part.as_str(),
                e.name,
                e.elapsed
            )
        };
        self.tick.events.iter().map(text).collect()
    }

    fn next(&self) -> Option<f64> {
        self.map.next_tick(&self.cx, &|_, _| self.seen)
    }
}

/// Up to the little that is added so that something has really happened.
fn about(a: Option<f64>, b: f64) {
    let a = a.unwrap_or(f64::NAN);
    assert!((a - b).abs() < 0.01, "{a} {b}");
}

#[test]
fn a_transition_from_start_to_end() {
    let mut p = Page::new(
        "<style>#a { opacity: 0; transition: opacity 1s linear 100ms } .on { opacity: 1 !important }</style>\
         <p id=a>x",
    );
    assert_eq!(p.next(), None);
    let r = p.set("a", "class", "on");
    assert!(r.damage() <= Some(Damage::Repaint), "{r:?}");
    assert_eq!(p.style("a").rare.opacity, 0.0);
    assert!(p.style("a").is_isolated());
    about(p.next(), 0.0);
    assert_eq!(p.tick(0.0), ["transitionrun a opacity 0"]);
    about(p.next(), 100.0);
    assert!(p.tick(50.0).is_empty());
    assert_eq!(p.tick(100.5), ["transitionstart a opacity 0"]);
    about(p.next(), 100.5);
    assert!(p.tick(600.0).is_empty());
    assert_eq!(p.style("a").rare.opacity, 0.5);
    assert!(p.tick.changed.is_empty());
    let c = &p.tick.composited[0];
    assert_eq!((c.opacity, c.transform.is_some()), (Some(0.5), false));
    assert_eq!(p.tick(2000.0), ["transitionend a opacity 1"]);
    assert_eq!(p.tick.changed, [(p.id("a"), Damage::Repaint)]);
    assert_eq!(p.style("a").rare.opacity, 1.0);
    assert_eq!(p.next(), None);
    assert!(!p.map.has_animations());
}

#[test]
fn what_goes_along_with_scrolling_has_no_clock() {
    const PAGE: &str = "<style>@keyframes go { from { opacity: 0 } to { opacity: 1 } }\
         #a { animation: go linear; animation-timeline: scroll(); animation-range: 10% } .off { animation-timeline: auto !important;\
         animation-duration: 1s !important } .still { animation-play-state: paused !important }</style><p id=a>x";
    let mut p = Page::new(PAGE);
    let a = p.id("a");
    assert!(p.map.has_driven() && p.map.is_newly_driven());
    // It has no effect until somebody knows where it is.
    p.tick(0.0);
    assert_eq!((p.style("a").rare.opacity, p.next()), (1.0, None));
    let mut asked = Vec::new();
    assert!(p.map.drive(|_, node, line| {
        asked.push((node, line.clone()));
        Some(0.25)
    }));
    assert_eq!(asked.len(), 1);
    assert_eq!((asked[0].0, &asked[0].1.timeline), (a, &Timeline::Scroll(LineScroller::Nearest, LineAxis::Block)));
    assert_eq!(asked[0].1.start, RangeEdge::At(None, LengthPercentage::Percent(0.1)));
    assert_eq!(p.next(), Some(0.0));
    assert_eq!(p.tick(0.0), ["animationstart a go 0"]);
    assert_eq!(p.style("a").rare.opacity, 0.25);
    // Time goes by, and nothing happens.
    assert_eq!(p.next(), None);
    p.tick(5000.0);
    assert_eq!(p.style("a").rare.opacity, 0.25);
    assert!(!p.map.drive(|_, _, _| Some(0.25)) && p.map.drive(|_, _, _| Some(0.5)));
    // Nobody sees it: it waits.
    p.seen = false;
    assert_eq!(p.next(), None);
    p.tick(5000.0);
    assert_eq!(p.style("a").rare.opacity, 0.25);
    p.seen = true;
    assert_eq!(p.next(), Some(5000.0));
    p.tick(5000.0);
    assert_eq!(p.style("a").rare.opacity, 0.5);
    // Over, and back again.
    p.map.drive(|_, _, _| Some(1.5));
    p.tick(5000.0);
    assert_eq!((p.style("a").rare.opacity, p.next()), (1.0, None));
    p.map.drive(|_, _, _| Some(0.75));
    p.tick(5000.0);
    p.tick(5000.0);
    assert_eq!(p.style("a").rare.opacity, 0.75);
    p.set("a", "class", "still");
    p.map.drive(|_, _, _| Some(0.1));
    p.tick(5000.0);
    assert_eq!(p.style("a").rare.opacity, 0.75);
    // With the clock from now on.
    p.set("a", "class", "off");
    p.tick(5000.0);
    p.tick(5500.0);
    assert_eq!(p.style("a").rare.opacity, 0.5);
    assert!(!p.map.drive(|_, _, _| Some(0.1)) && !p.map.has_driven());
}

#[test]
fn turning_around_is_shorter() {
    let mut p = Page::new(
        "<style>#a { width: 0px; transition: width 1s linear } .on { width: 100px !important }</style>\
         <p id=a>x",
    );
    p.set("a", "class", "on");
    p.tick(0.0);
    p.tick(250.0);
    assert_eq!(p.get("a", "width"), "25px");
    assert_eq!(p.tick.changed, [(p.id("a"), Damage::Relayout)]);
    p.set("a", "class", "");
    assert_eq!(p.get("a", "width"), "25px");
    assert_eq!(
        p.tick(250.0),
        [
            "transitioncancel a width 0.25",
            "transitionrun a width 0",
            "transitionstart a width 0"
        ]
    );
    p.tick(375.0);
    assert_eq!(p.get("a", "width"), "12.5px");
    assert_eq!(p.tick(501.0), ["transitionend a width 0.25"]);
    assert_eq!(p.get("a", "width"), "0px");
}

#[test]
fn restyling_does_not_start_from_animated_values() {
    let mut p = Page::new(
        "<style>#a { width: 0px; transition: width 1s linear } .on { width: 100px !important }\
         #b { animation: k 1s linear infinite; transition: height 1s; height: 1px }\
         @keyframes k { to { height: 101px } }</style><p id=a>x<p id=b>y",
    );
    p.set("a", "class", "on");
    p.tick(0.0);
    p.tick(500.0);
    assert_eq!(p.get("b", "height"), "51px");
    // For another reason.
    for id in ["a", "b"] {
        p.set(id, "style", "color: red");
    }
    assert!(p.tick(500.0).is_empty());
    p.tick(600.0);
    assert_eq!(p.get("a", "width"), "60px");
    assert_eq!(p.get("b", "height"), "61px");
}

#[test]
fn mixes_follow_transition_color() {
    let mut p = Page::new(
        "<style>#a {color:black;transition:color 1s linear;
          background:color-mix(in srgb,currentcolor,black);
          border:1px solid color-mix(in srgb,currentcolor,rgb(0,200,0))}
          #a.on {color:rgb(200,0,0)}</style><div id=a></div>",
    );
    p.set("a", "class", "on");
    p.tick(0.0);
    p.tick(500.0);
    assert_eq!(p.style("a").background_color(), Rgba::rgb(50, 0, 0));
    assert_eq!(p.style("a").border_color().top, Rgba::rgb(50, 100, 0));
}

#[test]
fn inherited_values_reach_the_children() {
    let mut p = Page::new(
        "<style>#a { color: rgb(0,0,0); transition: color 1s linear } .on { color: rgb(200,0,0) !important }\
         #c { transition: color 1s linear }</style>\
         <div id=a><p id=b>x</p><p id=c>y</p></div>",
    );
    p.set("a", "class", "on");
    p.tick(0.0);
    p.tick(500.0);
    assert_eq!(p.get("a", "color"), "rgb(100, 0, 0)");
    assert_eq!(p.get("b", "color"), "rgb(100, 0, 0)");
    // It has one of its own, up to the same end.
    assert_eq!(p.get("c", "color"), "rgb(100, 0, 0)");
    p.set("b", "style", "margin: 0");
    p.set("c", "style", "margin: 0");
    let mut events = p.tick(1001.0);
    events.sort();
    assert_eq!(
        events,
        ["transitionend a color 1", "transitionend c color 1"]
    );
    for id in ["a", "b", "c"] {
        assert_eq!(p.get(id, "color"), "rgb(200, 0, 0)");
    }
    assert_eq!(p.next(), None);
}

#[test]
fn events_of_an_animation() {
    let mut p = Page::new(
        "<style>#a { animation: k 100ms linear 50ms 3 both } @keyframes k { from { left: 0 } to { left: 10px } }\
         </style><p id=a>x",
    );
    about(p.next(), 50.0);
    assert!(p.tick(0.0).is_empty());
    assert_eq!(p.get("a", "left"), "0px");
    about(p.next(), 50.0);
    assert_eq!(p.tick(60.0), ["animationstart a k 0"]);
    assert_eq!(p.get("a", "left"), "1px");
    assert!(p.tick(170.0).is_empty());
    p.map.set_iteration_events(true);
    assert_eq!(p.tick(260.0), ["animationiteration a k 0.2"]);
    assert_eq!(p.tick(400.0), ["animationend a k 0.3"]);
    assert_eq!(p.get("a", "left"), "10px");
    assert_eq!(p.next(), None);
    // The end of it all.
    assert!(p.tick(9000.0).is_empty());
    p.set("a", "style", "animation: none");
    assert_eq!(p.get("a", "left"), "auto");
    assert!(p.tick(9000.0).is_empty());
}

#[test]
fn all_at_once() {
    let mut p = Page::new(
        "<style>#a { animation: k 100ms } #b { animation: k 50ms } @keyframes k { from { top: 0 } }\
         </style><p id=a>x<p id=b>x",
    );
    assert_eq!(
        p.tick(1000.0),
        [
            "animationstart a k 0",
            "animationstart b k 0",
            "animationend b k 0.05",
            "animationend a k 0.1"
        ]
    );
}

#[test]
fn hidden_ones_sleep_but_end_in_time() {
    let mut p = Page::new(
        "<style>.k { animation: k 1s linear 2 } .s { animation: k 1s steps(4) infinite }\
         .i { animation: k 1s linear infinite } @keyframes k { from { opacity: 0 } }</style>\
         <p id=a class=k>x<p id=b class=i>x",
    );
    p.tick(0.0);
    about(p.next(), 0.0);
    p.seen = false;
    about(p.next(), 2000.0);
    p.tick(500.0);
    assert!(p.tick.composited.is_empty());
    assert_eq!(p.tick(2001.0), ["animationend a k 2"]);
    assert_eq!(p.next(), None);
    // It comes into view.
    p.seen = true;
    p.tick(2500.0);
    assert_eq!(p.style("b").rare.opacity, 0.5);
    p.set("b", "class", "s");
    p.tick(2500.0);
    about(p.next(), 2750.0);
    let mut fade = Page::new("<style>p{opacity:0;animation:k 1s forwards}@keyframes k{to{opacity:1}}</style><p id=c>x");
    fade.seen = false;
    assert_eq!(fade.tick(1001.0), ["animationstart c k 0", "animationend c k 1"]);
    assert_eq!(fade.style("c").rare.opacity, 1.0);
}

#[test]
fn steps_say_when_the_next_one_is() {
    let mut p = Page::new(
        "<style>#a { animation: k 1s steps(4) infinite alternate } @keyframes k { to { width: 100px } }\
         </style><p id=a style='width:0'>x",
    );
    p.tick(0.0);
    let mut now = 0.0;
    let mut seen = Vec::new();
    for _ in 0..10 {
        now = p.tick.next.unwrap();
        p.tick(now);
        seen.push((now.round() as i32, p.get("a", "width")));
    }
    let seen: Vec<(i32, &str)> = seen.iter().map(|(t, w)| (*t, &**w)).collect();
    assert_eq!(
        seen[..4],
        [(250, "25px"), (500, "50px"), (750, "75px"), (1000, "75px")]
    );
    assert!(seen.iter().any(|s| s.1 == "0px"), "{seen:?} {now}");
}

#[test]
fn nothing_moves_where_nothing_is_displayed() {
    let mut p = Page::new(
        "<style>.k, .k::before { animation: k 1s infinite; content: '' } @keyframes k { from { opacity: 0 } }</style>\
         <div id=o><p id=a class=k>x</p></div>",
    );
    assert_eq!(
        p.tick(0.0),
        ["animationstart a k 0", "animationstart a::before k 0"]
    );
    p.tick(100.0);
    p.set("o", "style", "display: none");
    assert_eq!(
        p.tick(200.0),
        ["animationcancel a k 0.1", "animationcancel a::before k 0.1"]
    );
    assert_eq!(p.next(), None);
    assert!(!p.map.has_animations());
    p.set("o", "style", "");
    assert_eq!(p.tick(300.0).len(), 2);
    about(p.next(), 300.0);
}

#[test]
fn starting_style_and_leaving() {
    let mut p = Page::new(
        "<style>#a { opacity: 1; transition: opacity 1s linear, display 1s allow-discrete }\
         @starting-style { #a { opacity: 0 } } .off { display: none; opacity: 0 !important }</style>\
         <p id=a class=off>x",
    );
    assert!(p.tick(0.0).is_empty());
    p.set("a", "class", "");
    assert_eq!(p.style("a").rare.opacity, 0.0);
    p.tick(500.0);
    assert_eq!(p.style("a").rare.opacity, 0.5);
    p.tick(1500.0);
    p.set("a", "class", "off");
    assert_eq!(p.get("a", "display"), "block");
    p.tick(2501.0);
    assert_eq!(p.get("a", "display"), "none");
}

#[test]
fn leaving_waits_for_display() {
    let mut p = Page::new(
        "<style>#a { display: block; opacity: 1; transition: opacity 1s linear, display 1s allow-discrete }\
         #a.off { display: none; opacity: 0 }</style><p id=a>x",
    );
    p.tick(0.0);
    p.set("a", "class", "off");
    p.tick(500.0);
    assert_eq!(p.get("a", "display"), "block");
    assert_eq!(p.style("a").rare.opacity, 0.5);
    let events = p.tick(1100.0);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(p.get("a", "display"), "none");
    assert_eq!(p.next(), None);
}

#[test]
fn important_rules_beat_animations_but_not_transitions() {
    let mut p = Page::new(
        "<style>#a { width: 5px !important; height: 5px; animation: k 1s linear }\
         @keyframes k { from, to { width: 50px; height: 50px !important; left: 3px } }</style><p id=a>x",
    );
    p.tick(500.0);
    assert_eq!(p.get("a", "width"), "5px");
    assert_eq!(p.get("a", "height"), "5px");
    assert_eq!(p.get("a", "left"), "3px");
}

#[test]
fn custom_properties_and_font_sizes() {
    let mut p = Page::new(
        "<style>@property --x { syntax: '<length>'; inherits: true; initial-value: 0px }\
         #a { animation: k 1s linear; width: var(--x); height: 2em; font-size: 10px }\
         @keyframes k { from { --x: 0px; --y: a } to { --x: 100px; --y: b; font-size: 20px } }</style>\
         <div id=a><p id=b style='width: var(--x)'>x</div>",
    );
    p.tick(250.0);
    assert_eq!(p.get("a", "width"), "25px");
    assert_eq!(p.get("b", "width"), "25px");
    assert_eq!(p.get("a", "height"), "25px");
    p.tick(1100.0);
    assert_eq!(p.get("b", "width"), "0px");
}

#[test]
fn a_custom_property_changes_slowly() {
    let mut p = Page::new(
        "<style>@property --x { syntax: '<color>'; inherits: false; initial-value: red }\
         #a { transition: --x 1s linear; --x: rgb(0,0,0); color: var(--x) } #a.on { --x: rgb(100,0,0) }</style>\
         <p id=a>x",
    );
    p.set("a", "class", "on");
    assert_eq!(p.tick(0.0).len(), 2);
    p.tick(500.0);
    assert_eq!(p.get("a", "color"), "rgb(50, 0, 0)");
}

#[test]
fn a_sheet_changes_the_keyframes() {
    let mut p = Page::new("<style>#a { animation: k 1s linear infinite; }</style><p id=a>x");
    assert_eq!(p.next(), None);
    let text = p
        .doc
        .create_text("@keyframes k { from { left: 0 } to { left: 10px } }");
    let style = p.doc.create_element("style");
    p.doc.append_child(style, text).unwrap();
    let body = p.doc.parent(p.id("a")).unwrap();
    p.doc.append_child(body, style).unwrap();
    p.sheets = collect_sheets(&p.doc, &p.cx);
    p.restyle(&[StyleChange::inserted(style)]);
    p.tick(500.0);
    assert_eq!(p.get("a", "left"), "5px");
}

#[test]
fn scripts_drive_animations() {
    let mut p = Page::new("<p id=a style='opacity: .5'>x");
    let frame = |css: &str| AnimationFrame {
        css: css.into(),
        ..Default::default()
    };
    let timing = EffectTiming {
        duration: 1000.0,
        fill: AnimationFill::Both,
        ..Default::default()
    };
    let node = p.id("a");
    let id = p
        .map
        .animate(
            &p.cx,
            node,
            AnimatedPart::Element,
            &[
                frame("opacity: 0; left: 0"),
                frame("opacity: 1; left: 10px"),
            ],
            timing.clone(),
            Composite::Replace,
        )
        .unwrap();
    about(p.next(), 0.0);
    p.tick(250.0);
    assert_eq!(p.style("a").rare.opacity, 0.25);
    p.map.pause_animation(&p.cx, id).unwrap();
    p.tick(700.0);
    assert_eq!(p.style("a").rare.opacity, 0.25);
    assert_eq!(p.next(), None);
    p.map.seek_animation(&p.cx, id, 500.0).unwrap();
    p.tick(700.0);
    assert_eq!(p.get("a", "left"), "5px");
    p.map.set_animation_rate(&p.cx, id, -1.0).unwrap();
    p.map.play_animation(&p.cx, id).unwrap();
    p.tick(900.0);
    assert_eq!(p.get("a", "left"), "3px");
    let info = p.map.animation(&p.cx, id).unwrap();
    assert_eq!(
        (info.state, info.current_time),
        (PlayState::Running, Some(300.0))
    );
    assert_eq!(p.tick(1300.0), ["finish a  0"]);
    p.map.set_animation_rate(&p.cx, id, 1.0).unwrap();
    p.map.play_animation(&p.cx, id).unwrap();
    p.tick(1400.0);
    p.map.finish_animation(&p.cx, id).unwrap();
    assert_eq!(p.tick(1400.0), ["finish a  1000"]);
    let all = p.map.animations(&p.doc, &p.cx, Some(node), false);
    assert_eq!(all, [id]);
    let mut css: Vec<String> = p
        .map
        .commit_styles(id)
        .unwrap()
        .iter()
        .map(|(n, v)| format!("{n}:{v}"))
        .collect();
    css.sort();
    assert_eq!(css, ["left:10px", "opacity:1"]);
    p.map.cancel_animation(&p.cx, id).unwrap();
    assert_eq!(p.tick(1500.0), ["cancel a  1000"]);
    assert_eq!(p.style("a").rare.opacity, 0.5);
    p.map.forget_animation(&p.cx, id);
    assert!(p.map.animation(&p.cx, id).is_none());
    let bad = [
        AnimationFrame {
            offset: Some(0.7),
            ..Default::default()
        },
        AnimationFrame {
            offset: Some(0.2),
            ..Default::default()
        },
    ];
    let r = p.map.animate(
        &p.cx,
        node,
        AnimatedPart::Element,
        &bad,
        timing,
        Composite::Add,
    );
    assert_eq!(r, Err(AnimationError::Frames));
}

#[test]
fn values_on_top_of_others() {
    let mut p = Page::new("<p id=a style='width: 10px; transform: translate(1px)'>x");
    let node = p.id("a");
    for composite in [Composite::Add, Composite::Accumulate] {
        let f = AnimationFrame {
            css: "width: 5px; transform: translate(2px)".into(),
            ..Default::default()
        };
        let timing = EffectTiming {
            duration: 1e3,
            ..Default::default()
        };
        p.map
            .animate(
                &p.cx,
                node,
                AnimatedPart::Element,
                &[f.clone(), f],
                timing,
                composite,
            )
            .unwrap();
    }
    p.tick(10.0);
    assert_eq!(p.get("a", "width"), "20px");
    assert_eq!(p.get("a", "transform"), "translate(3px) translate(2px)");
}

#[test]
fn removed_elements_end_their_animations() {
    let mut p = Page::new(
        "<style>p { animation: k 1s infinite } @keyframes k { from { opacity: 0 } }</style><div id=o><p id=a>x</div>",
    );
    p.tick(0.0);
    let n = p.id("a");
    let change = StyleChange::removed(&p.doc, n).unwrap();
    p.doc.remove(n).unwrap();
    p.restyle(&[change]);
    assert_eq!(p.tick(10.0).len(), 1);
    assert!(!p.map.has_animations());
    assert_eq!(p.next(), None);
}

#[test]
fn no_clock_no_animations() {
    let mut p = Page::new("<style>p { animation: k 1s infinite; transition: all 1s } @keyframes k { from { opacity: 0 } }</style><p id=a>");
    p.cx.now = None;
    p.map = compute_styles_with(&p.doc, &p.cx, &p.sheets);
    p.set("a", "style", "width: 1px");
    assert_eq!(p.get("a", "width"), "1px");
    assert_eq!((p.next(), p.map.has_animations()), (None, false));
}

#[test]
fn many_frames_keep_the_memory() {
    let mut p = Page::new(
        "<style>#a { animation: k 1s linear infinite } #b { animation: c 1s linear infinite }\
         @keyframes k { to { transform: rotate(360deg) } } @keyframes c { to { color: red } }</style>\
         <p id=a>x<div id=b><i>1</i><b id=c>2</b></div>",
    );
    for i in 0..3000 {
        p.tick(f64::from(i) * 16.0);
        assert_eq!(p.get("b", "color"), p.get("c", "color"));
    }
    let n = p.map.styles().len();
    assert!(n < 1000, "{n}");
}

#[test]
fn hostile_numbers() {
    let mut p = Page::new(
        "<style>p { animation: k 1e30s cubic-bezier(1,1e38,0,-1e38) -1e30s 1e38, k 0s infinite, k calc(1s * NaN) calc(infinity) reverse both, k 1s linear(0,1e38,-1e38 5% 1%) infinite;\
         transition: all 1e-30s -1e-30s } @keyframes k { from { transform: scale(1e38) rotate(1e38deg); width: 1e38px } 50% { transform: matrix(0,0,0,0,0,0) } }</style><p id=a>",
    );
    for t in [0.0, 1.0, 1e15, -5.0, 1e300, f64::NAN, f64::INFINITY, 3.0] {
        p.tick(t);
        if let Some(n) = p.tick.next {
            assert!(!n.is_nan());
        }
    }
    p.set("a", "style", "width: 3px");
    p.tick(4.0);
}

#[test]
fn keyframes_can_be_read() {
    let mut p = Page::new(
        "<style>#a { width: 2em; font-size: 10px; animation: k 1s ease-in }\
         @keyframes k { 20% { width: 5em; animation-timing-function: steps(2) } to { left: 1px; width: 10px } }\
         </style><p id=a>x",
    );
    p.tick(0.0);
    let node = p.id("a");
    let id = p.map.animations(&p.doc, &p.cx, Some(node), false)[0];
    let frames = p.map.animation_frames(id).unwrap();
    let show = |f: &AnimationFrame| {
        let easing = f.easing.as_ref().unwrap().to_string();
        format!("{} {easing} {}", f.offset.unwrap(), f.css)
    };
    let mut all: Vec<String> = frames.iter().map(show).collect();
    all.sort();
    assert_eq!(
        all,
        [
            "0 ease-in width: 20px; left: auto;",
            "0.2 steps(2) width: 50px;",
            "1 ease-in width: 10px; left: 1px;"
        ]
    );
    assert_eq!(Easing::parse(" ease-in"), Some(Easing::EaseIn));
    assert_eq!(Easing::parse("ease-in x"), None);
}

/// Scripts hold new animations at their start until the next frame.
#[test]
fn held_animations_are_quiet() {
    let mut p = Page::new("<p id=a>x");
    let node = p.id("a");
    let frame = AnimationFrame {
        css: "opacity: 0".into(),
        ..Default::default()
    };
    let timing = EffectTiming {
        duration: 100.0,
        ..Default::default()
    };
    let part = AnimatedPart::Element;
    let id = p
        .map
        .animate(&p.cx, node, part, &[frame], timing, Composite::Replace);
    let id = id.unwrap();
    p.map.pause_animation(&p.cx, id).unwrap();
    p.map.seek_animation(&p.cx, id, 0.0).unwrap();
    about(p.next(), 0.0);
    assert!(p.tick(5.0).is_empty());
    assert_eq!(p.next(), None);
    p.map.set_animation_start(&p.cx, id, Some(5.0)).unwrap();
    about(p.next(), 5.0);
    assert!(p.tick(55.0).is_empty());
    assert_eq!(p.style("a").rare.opacity, 0.5);
    assert_eq!(p.tick(110.0), ["finish a  100"]);
}

#[test]
fn declarations_as_scripts_see_them() {
    for (name, value, want) in [
        ("margin", "0 AUTO", "0px auto"),
        ("margin", "1px 2px 1px 2px", "1px 2px"),
        ("border", "RED solid 1px", "1px solid red"),
        ("border", "none", "none"),
        ("color", "#F00", "rgb(255, 0, 0)"),
        (
            "transform",
            "translateX(0) rotate(0)",
            "translateX(0px) rotate(0deg)",
        ),
        ("line-height", "0", "0"),
        ("width", "calc(1px + 2px)", "calc(3px)"),
        ("width", "calc(1em + 2px)", "calc(1em + 2px)"),
        ("width", "var( --x,1PX)", "var( --x,1PX)"),
        ("--x", " A  b ", "A  b"),
        ("flex", "1", "1 1 0%"),
        ("font-family", "'A b', Arial", "\"A b\", Arial"),
        ("opacity", ".50", "0.5"),
        ("width", "INHERIT", "inherit"),
    ] {
        let want = DeclarationCheck::Valid(want.into());
        assert_eq!(check_declaration(name, value), want, "{name}: {value}");
    }
    for (name, value) in [
        ("width", "1"),
        ("width", ""),
        ("width", "1px !important"),
        ("color", "1px; x"),
    ] {
        assert_eq!(check_declaration(name, value), DeclarationCheck::Invalid);
    }
    assert_eq!(
        check_declaration("nothing", "1"),
        DeclarationCheck::Unchecked
    );
    check_declaration("width", &"calc(".repeat(100));
}

/// Whatever happens in between, when all is over the styles are those of a page
/// where nothing has ever moved.
#[test]
fn all_ends_well() {
    let css = "\
        .a { color: rgb(9,9,9); transition: all 300ms } .b { color: red; font-size: 20px }\
        .c { transition: color 100ms, width 2s 100ms; width: 5em } .d { width: 10px; opacity: .5 }\
        .e { animation: k 200ms 2 alternate } .f { animation: m 400ms, k 100ms; transition: color 1s }\
        .g { display: none } .h { display: flex; transform: scale(2); --x: 1em }\
        .i { transition: display 200ms allow-discrete, opacity 200ms; font-size: 1.5em }\
        .i::before { content: 'x'; width: var(--x); animation: m 300ms }\
        .j > * { margin-left: inherit; color: blue } .j { margin-left: 3px; transition: margin 150ms }\
        @starting-style { .i { opacity: 0 } .d { width: 0 } }\
        @property --x { syntax: '<length>'; inherits: true; initial-value: 0px }\
        @keyframes k { from { color: lime; transform: none } 50% { width: 1em !important } }\
        @keyframes m { to { font-size: 40px; --x: 9px; opacity: 0; visibility: hidden } }";
    let mut seed = 7u64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for round in 0..40 {
        let mut html = format!("<style>{css}</style>");
        for i in 0..12 {
            html += &format!("<div id=n{i}>");
            if i % 3 == 2 {
                html += "</div></div>";
            }
        }
        let mut p = Page::new(&html);
        let mut now = 0.0;
        for step in 0..60 {
            let mut changes = Vec::new();
            for _ in 0..random(4) {
                let n = p.id(&format!("n{}", random(12)));
                let letters = "abcdefghij".as_bytes();
                let class: Vec<String> = (0..random(4))
                    .map(|_| char::from(letters[random(10)]).to_string())
                    .collect();
                changes.push(StyleChange::attribute(&p.doc, n, "class"));
                p.doc.set_attr(n, "class", &class.join(" ")).unwrap();
            }
            if step % 7 == 3 {
                // Changes can come with the tick.
                p.cx.now = Some(now);
                let (map, tick) = (&mut p.map, &mut p.tick);
                map.tick(&p.doc, &p.cx, &p.sheets, &changes, &|_, _| true, tick);
            } else {
                p.restyle(&changes);
            }
            now += random(150) as f64;
            p.seen = random(3) > 0;
            p.tick(now);
        }
        p.seen = true;
        // Transitions of children can start when those of parents end.
        for _ in 0..12 {
            now += 5000.0;
            p.tick(now);
        }
        assert_eq!(p.next(), None);
        let still = StyleContext::new(1000.0, 600.0);
        let fresh = compute_styles_with(&p.doc, &still, &p.sheets);
        for n in p.doc.descendants(p.doc.root()) {
            let (a, b) = (p.map.get(n), fresh.get(n));
            assert_eq!(a.map(|s| &**s), b.map(|s| &**s), "round {round}, {n:?}");
            assert_eq!(p.map.before(n).map(|s| &**s), fresh.before(n).map(|s| &**s));
        }
    }
}

/// Pages that ask for far too much get less of it, in reasonable time.
#[test]
fn too_many_animations() {
    let names = vec!["k"; 500].join(",");
    let mut css = String::from("@keyframes k {");
    for i in 0..3000 {
        css += &format!("{}% {{ width: {i}px; --a{i}: 1 }}", i as f32 / 30.0);
    }
    let mut html =
        format!("<style>{css}}} p {{ animation: {names}; animation-duration: 1s }}</style>");
    for _ in 0..300 {
        html += "<p>x";
    }
    let mut p = Page::new(&html);
    p.tick(0.0);
    assert!(p.tick.events.len() > 100, "{}", p.tick.events.len());
    p.tick(100.0);
    p.tick(2000.0);
}

/// A rule `k` whose keyframes take some MB for each size of a font.
fn heavy_rule() -> String {
    let names = "left top right bottom width height min-width min-height max-width max-height \
         margin-top margin-right margin-bottom margin-left padding-top padding-right \
         padding-bottom padding-left text-indent letter-spacing word-spacing row-gap column-gap \
         outline-offset";
    let mut css = String::from("@keyframes k {");
    for i in 0..=1000 {
        css += &format!("{}% {{", f64::from(i) / 10.0);
        for name in names.split_ascii_whitespace() {
            css += &format!("{name}: {}em;", i + 1);
        }
        css += "}";
    }
    css + "} .on { animation: k 100s linear -50s paused }"
}

#[test]
fn room_for_keyframes_is_given_back() {
    let mut html = format!("<style>{}</style>", heavy_rule());
    for i in 0..64 {
        html += &format!("<p id=e{i} style='font-size: {}px'>x", i + 1);
    }
    let mut p = Page::new(&html);
    let on = |p: &mut Page, i: i32| {
        p.set(&format!("e{i}"), "class", "on");
        p.get(&format!("e{i}"), "left") != "auto"
    };
    // Until there is no room.
    let full = (0..60).find(|i| !on(&mut p, *i));
    let full = full.expect("the limit is reached");
    assert!(full > 1, "{full}");
    assert!(!on(&mut p, full + 1), "there is still none");
    for i in 1..full {
        p.set(&format!("e{i}"), "class", "");
    }
    assert!(on(&mut p, full + 2), "another element");
    p.set(&format!("e{full}"), "class", "");
    assert!(on(&mut p, full), "the one that had to wait");
    assert_ne!(p.get("e0", "left"), "auto");
}

#[test]
fn new_keyframes_take_the_place_of_the_old_ones() {
    let mut html = format!("<style>{}</style>", heavy_rule());
    for i in 0..64 {
        html += &format!("<p id=e{i} style='font-size: {}px'>x", i + 1);
    }
    let mut p = Page::new(&html);
    let full = (0..60).find(|i| {
        p.set(&format!("e{i}"), "class", "on");
        p.get(&format!("e{i}"), "left") == "auto"
    });
    assert!(full.expect("the limit is reached") > 1);
    // There is no room for both, and no frame without.
    for size in 100..104 {
        p.set("e1", "style", &format!("font-size: {size}px"));
        assert_ne!(p.get("e1", "left"), "auto", "{size}");
    }
    assert_ne!(p.get("e0", "left"), "auto");
}

#[test]
fn who_waits_for_room_gets_it_without_being_touched() {
    let mut html = format!("<style>{}</style>", heavy_rule());
    for i in 0..64 {
        html += &format!("<p id=e{i} style='font-size: {}px'>x", i + 1);
    }
    let mut p = Page::new(&html);
    let moves = |p: &Page, i: i32| p.get(&format!("e{i}"), "left") != "auto";
    // Nobody is tried again and again: at some time there is no next frame.
    let settle = |p: &mut Page| {
        let ends = (0..100).any(|i| {
            p.tick(f64::from(i));
            p.next().is_none()
        });
        assert!(ends, "it goes on for ever");
    };
    let full = (0..60).find(|i| {
        p.set(&format!("e{i}"), "class", "on");
        !moves(&p, *i)
    });
    let full = full.expect("the limit is reached");
    assert!(full > 2, "{full}");
    p.set(&format!("e{}", full + 1), "class", "on");
    let waiting = [full, full + 1];
    let count = |p: &Page| waiting.iter().filter(|i| moves(p, **i)).count();
    settle(&mut p);
    assert_eq!(count(&p), 0);
    // Room for one of them.
    p.set("e1", "class", "");
    settle(&mut p);
    assert_eq!(count(&p), 1);
    for i in 2..full {
        p.set(&format!("e{i}"), "class", "");
    }
    settle(&mut p);
    assert_eq!(count(&p), 2);
    // One that is gone does not wait.
    for i in 1..full {
        p.set(&format!("e{i}"), "class", "on");
    }
    for i in 1..full + 2 {
        p.set(&format!("e{i}"), "style", "display: none");
    }
    settle(&mut p);
    assert!(moves(&p, 0) && count(&p) == 0);
}

#[test]
fn animations_one_after_another_take_room_once() {
    let css = heavy_rule();
    let mut p = Page::new(&format!("<style>{css}</style><p id=a>x"));
    for i in 1..60 {
        p.set("a", "style", &format!("font-size: {i}px"));
        p.set("a", "class", "on");
        assert_eq!(p.get("a", "left"), format!("{}px", 501 * i), "{i}");
        p.set("a", "class", "");
        assert_eq!(p.get("a", "left"), "auto");
    }
}

#[test]
fn hidden_animations_are_replaced() {
    let mut p = Page::new("<p id=a>x");
    let node = p.id("a");
    let part = AnimatedPart::Element;
    let add = |p: &mut Page, css: &str| {
        let timing = EffectTiming {
            duration: 10.0,
            fill: AnimationFill::Forwards,
            ..Default::default()
        };
        let frame = AnimationFrame {
            css: css.into(),
            ..Default::default()
        };
        let all = [frame];
        let id = p
            .map
            .animate(&p.cx, node, part, &all, timing, Composite::Replace);
        id.unwrap()
    };
    let a = add(&mut p, "left: 1px");
    let b = add(&mut p, "left: 2px; top: 2px");
    p.map.persist_animation(&p.cx, b).unwrap();
    p.tick(20.0);
    assert_eq!(p.map.animations(&p.doc, &p.cx, None, false), [b]);
    assert_eq!(
        p.map.animation(&p.cx, a).unwrap().replace,
        ReplaceState::Removed
    );
    let c = add(&mut p, "left: 3px; top: 3px");
    let d = add(&mut p, "left: 4px");
    let events = p.tick(40.0);
    assert_eq!(events, ["finish a  10", "finish a  10"]);
    p.map.cancel_animation(&p.cx, c).unwrap();
    p.map.cancel_animation(&p.cx, d).unwrap();
    p.tick(50.0);
    assert_eq!(p.get("a", "left"), "2px");
    p.map.persist_animation(&p.cx, a).unwrap();
    p.map.cancel_animation(&p.cx, b).unwrap();
    p.tick(60.0);
    assert_eq!(p.get("a", "left"), "1px");
    assert_eq!(p.map.animations(&p.doc, &p.cx, None, false), [a]);
    for i in 0..5000 {
        let id = add(&mut p, "top: 1px");
        p.tick(100.0 + f64::from(i) * 20.0);
        p.map.forget_animation(&p.cx, id);
    }
    assert!(p.map.animations(&p.doc, &p.cx, None, false).len() < 5);
}

#[test]
fn the_host_can_ask_for_less_motion() {
    let doc = lean_dom::parse_html(
        b"<style>@media (prefers-reduced-motion: reduce) { p { width: 1px } }\
          @media (prefers-reduced-motion: no-preference) { p { width: 2px } }</style><p>x",
        None,
    );
    let mut all = doc.descendants(doc.root());
    let node = all.find(|n| doc.tag_name(*n) == Some("p")).unwrap();
    for (reduced, want) in [(true, "1px"), (false, "2px")] {
        let mut cx = StyleContext::new(1000.0, 600.0);
        cx.reduced_motion = reduced;
        let map = compute_styles(&doc, &cx);
        let width = property_value(map.get(node).unwrap(), "width");
        assert_eq!(width.as_deref(), Some(want));
    }
}

/// Whether `reach` has the box at all times, as a script would see it.
fn stays_within(css: &str, inner: &str) -> Reach {
    let size = (40.0, 20.0);
    let mut p = Page::new(&format!("<style>{css}</style><p id=a {inner}>x"));
    let r = p.map.reach(p.id("a"), AnimatedPart::Element, size);
    let r = r.unwrap_or_else(|| panic!("no bound: {css}"));
    for at in 0..=400 {
        p.tick(f64::from(at) * 5.0);
        let s = p.style("a");
        let o = &s.rare.transform_origin;
        let o = (o.x.resolve(size.0), o.y.resolve(size.1));
        for (x, y) in [(0.0, 0.0), (40.0, 0.0), (0.0, 20.0), (40.0, 20.0)] {
            let (mut x, mut y) = (x - o.0, y - o.1);
            let all: Vec<TransformOp> = s.transforms().cloned().collect();
            for op in all.iter().rev() {
                (x, y) = match op {
                    TransformOp::Matrix([a, b, c, d, e, f]) => {
                        (a * x + c * y + e, b * x + d * y + f)
                    }
                    TransformOp::Translate(u, v) => (x + u.resolve(size.0), y + v.resolve(size.1)),
                    TransformOp::Scale(u, v) => (x * u, y * v),
                    TransformOp::Rotate(a) => {
                        let (sin, cos) = a.to_radians().sin_cos();
                        (x * cos - y * sin, x * sin + y * cos)
                    }
                    TransformOp::Skew(u, v) => {
                        (x + u.to_radians().tan() * y, y + v.to_radians().tan() * x)
                    }
                };
            }
            let (x, y) = (x + o.0, y + o.1);
            let fits = x >= r.left - 0.01
                && x <= r.right + 0.01
                && y >= r.top - 0.01
                && y <= r.bottom + 0.01;
            assert!(fits, "{x} {y} at {at} is not in {r:?} of {css}");
        }
    }
    r
}

#[test]
fn how_far_transforms_reach() {
    let run = "#a { animation: k 1s infinite linear }";
    let r = stays_within(
        &format!("{run} @keyframes k {{ to {{ rotate: 360deg }} }}"),
        "",
    );
    let half = 500f32.sqrt();
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    assert!(near(r.left, 20.0 - half) && near(r.right, 20.0 + half));
    assert!(near(r.top, 10.0 - half) && near(r.bottom, 10.0 + half));
    let still = stays_within("#a { transform: translate(50%, 5px) }", "");
    assert_eq!(
        still,
        Reach {
            left: 20.0,
            top: 5.0,
            right: 60.0,
            bottom: 25.0
        }
    );
    for frames in [
        "from { transform: translateX(-100%) } to { transform: translateX(300%) }",
        "0% { transform: scale(0) } 30% { transform: scale(3, 2) } to { transform: none }",
        "from { transform: rotate(30deg) translate(90px) } to { transform: translate(9px) skewX(40deg) }",
        "from { transform: matrix(1, 0, 0, 1, 0, 0) } to { transform: matrix(-1, 2, 3, 4, 5, 6) }",
        "from { transform: matrix(1, 0, 0, 0, 0, 0) } to { transform: scale(3) rotate(9deg) }",
        "from { transform-origin: 0 0; scale: 2 } to { transform-origin: 100% 300%; rotate: 90deg }",
        "from { translate: 10px 90px } 50% { rotate: -200deg } to { transform: skew(20deg, 50deg) }",
        "50% { animation-timing-function: cubic-bezier(0.1, -3, 0.9, 4); transform: translateY(9px) }",
        "50% { animation-timing-function: steps(3, jump-both); translate: 5px; transform: scale(2) }",
        "50% { animation-timing-function: linear(0, 3 20%, -2 60%, 1); transform: rotate(1turn) }",
    ] {
        let start = "transform: rotate(10deg)";
        stays_within(&format!("{run} @keyframes k {{ {frames} }}"), "");
        stays_within(&format!("#a {{ {start} }} {run} @keyframes k {{ {frames} }}"), "");
        let sum = "#a { animation: j 700ms infinite alternate, k 1s infinite;
            animation-composition: replace, add; translate: 3px }
            @keyframes j { from { transform: scale(2) } to { transform: rotate(80deg) scale(3) } }";
        if !frames.starts_with("50%") && !frames.starts_with("from { translate") && !frames.contains("rotate: 90deg") {
            stays_within(&format!("{sum} @keyframes k {{ {frames} }}"), "");
        }
    }
    let p = Page::new(&format!(
        "<style>{run} @keyframes k {{ to {{ transform: skewX(200deg) }} }}</style><p id=a>x"
    ));
    let part = AnimatedPart::Element;
    assert_eq!(p.map.reach(p.id("a"), part, (9.0, 9.0)), None);
}

#[test]
fn ratios_are_not_added() {
    for how in ["add", "accumulate"] {
        // Below, on top, and what is there halfway and at the end.
        for (below, top, half, end) in [
            ("3 / 1", "2 / 1", 1.5, 3.0),
            // One that cannot be combined takes the place of the other.
            ("auto", "3 / 1", 1.5, 3.0),
            ("0 / 1", "3 / 1", 1.5, 3.0),
            ("auto 5 / 1", "3 / 1", 1.5, 3.0),
        ] {
            let mut p = Page::new(&format!(
                "<style>p {{ aspect-ratio: {below}; animation: k 1s linear both }}
                 @keyframes k {{ from {{ aspect-ratio: 0.75 }}
                 to {{ aspect-ratio: {top}; animation-composition: {how} }} }}</style><p id=a>x",
            ));
            for (now, want) in [(500.0, half), (1000.0, end)] {
                p.tick(now);
                let is = p.style("a").rare.aspect_ratio;
                let ratio = is.ratio.unwrap();
                assert!(
                    !is.auto && (ratio - want).abs() < 1e-4,
                    "{how} {top} to {below} at {now}: {is:?}"
                );
            }
        }
    }
}

#[test]
fn everything_again_without_a_list_of_changes() {
    let mut p = Page::new(
        "<style>.m { animation: k 1s linear both } @keyframes k { from { left: 0 } to { left: 100px } }
         .t { transition: width 1s linear; width: 0 } .t.on { width: 100px }</style>
         <div id=a class=m></div><div id=b class=t></div><p id=c class=m></p>",
    );
    p.tick(500.0);
    let (b, c) = (p.id("b"), p.id("c"));
    p.doc.set_attr(b, "class", "t on").unwrap();
    p.map.restyle_all(&p.doc, &p.cx, &p.sheets);
    p.tick(750.0);
    assert_eq!(p.get("a", "left"), "75px");
    assert_eq!(p.get("b", "width"), "25px");

    // Ids of nodes that are gone go to others.
    let a = p.id("a");
    let body = p.doc.parent(a).unwrap();
    p.doc.remove(a).unwrap();
    p.doc.remove(c).unwrap();
    let new = p.doc.create_element("i");
    assert_eq!(new, c, "an element with another name is noticed");
    p.doc.append_child(body, new).unwrap();
    p.doc.set_attr(new, "id", "c").unwrap();
    p.doc.set_attr(new, "class", "m").unwrap();
    let new = p.doc.create_element("div");
    assert_eq!(new, a);
    p.doc.append_child(body, new).unwrap();
    p.doc.set_attr(new, "id", "a").unwrap();
    p.doc.set_attr(new, "class", "m").unwrap();
    p.map.forget_freed([a]);
    p.map.restyle_all(&p.doc, &p.cx, &p.sheets);
    assert_eq!(p.get("a", "left"), "0px");
    assert_eq!(p.get("c", "left"), "0px");
    assert_eq!(p.get("b", "width"), "25px");
    let events = p.tick(1000.0);
    assert!(!events.iter().any(|e| e.contains("cancel")), "{events:?}");
    assert_eq!(p.get("a", "left"), "25px");
}

#[test]
fn a_transition_of_one_axis_of_a_background() {
    let mut p = Page::new(
        "<style>#a { background-position: 0px 0px; transition: background-position-x 1s linear } .on { background-position: 100px 100px !important }</style>\
         <div id=a></div>",
    );
    p.set("a", "class", "on");
    p.tick(0.0);
    p.tick(500.0);
    let position = p.style("a").visual.background_position[0].clone();
    assert_eq!(position.x, lean_style::LengthPercentage::Px(50.0));
    assert_eq!(position.y, lean_style::LengthPercentage::Px(100.0));
}

#[test]
fn many_animated_elements_come_one_by_one() {
    let mut p = Page::new("<div id=a></div>");
    let parent = p.id("a");
    let frames = ["opacity: 0", "opacity: 1"].map(|css| AnimationFrame {
        css: css.into(),
        ..AnimationFrame::default()
    });
    let mut took = Vec::new();
    for _ in 0..5 {
        let start = std::time::Instant::now();
        for _ in 0..2_000 {
            let node = p.doc.create_element("p");
            p.doc.append_child(parent, node).unwrap();
            p.restyle(&[StyleChange::inserted(node)]);
            let timing = EffectTiming {
                duration: 1000.0,
                ..EffectTiming::default()
            };
            let of = AnimatedPart::Element;
            p.map
                .animate(&p.cx, node, of, &frames, timing, Composite::Replace)
                .unwrap();
        }
        took.push(start.elapsed().as_millis());
    }
    println!("10,000 one by one, by 2,000: {took:?} ms");
    // The last ones take as long as the first.
    assert!(took[4] < 4 * took[0] + 100, "{took:?}");
}

#[test]
fn no_transition_of_what_a_script_animates() {
    let mut p = Page::new("<p id=a style='left: 0; top: 0; transition: all 1s linear'>x");
    let node = p.id("a");
    let half = |p: &mut Page, delay: f64| {
        let frame = AnimationFrame {
            css: "left: 100px".into(),
            ..Default::default()
        };
        let timing = EffectTiming {
            delay,
            duration: 10_000.0,
            ..Default::default()
        };
        let part = AnimatedPart::Element;
        let frames = [frame.clone(), frame];
        p.map
            .animate(&p.cx, node, part, &frames, timing, Composite::Replace)
            .unwrap()
    };
    // New at the same moment as the change.
    let id = half(&mut p, 0.0);
    p.set(
        "a",
        "style",
        "left: 50px; top: 50px; transition: all 1s linear",
    );
    let runs = p.tick(0.0);
    assert_eq!(runs, ["transitionrun a top 0", "transitionstart a top 0"]);
    p.tick(500.0);
    assert_eq!(p.get("a", "left"), "100px");
    assert_eq!(p.get("a", "top"), "25px");
    // And later.
    p.set(
        "a",
        "style",
        "left: 80px; top: 50px; transition: all 1s linear",
    );
    assert!(p.tick(500.0).is_empty());
    // One that does nothing yet leaves the property alone.
    p.map.cancel_animation(&p.cx, id).unwrap();
    half(&mut p, 5000.0);
    p.set(
        "a",
        "style",
        "left: 0; top: 50px; transition: all 1s linear",
    );
    p.tick(1000.0);
    // It starts where the first one had it.
    assert_eq!(p.get("a", "left"), "50px");
}

#[test]
fn rotations_have_an_axis_of_length_one_on_their_way() {
    let at = |from: &str, to: &str, delay: f64| {
        let p = Page::new(&format!(
            "<style>@keyframes k {{ from {{ rotate: {from} }} to {{ rotate: {to} }} }}
             #a {{ animation: k 1s linear {delay}s paused both }}</style><p id=a>x"
        ));
        p.get("a", "rotate")
    };
    assert_eq!(at("none", "2 0 2 90deg", 0.0), "0.7071 0 0.7071 0deg");
    assert_eq!(at("none", "2 0 2 90deg", -0.5), "0.7071 0 0.7071 45deg");
    assert_eq!(at("none", "2 0 2 90deg", -1.0), "0.7071 0 0.7071 90deg");
    let same = at("0 3 4 100deg", "0 3 4 -100deg", -0.25);
    assert_eq!(same, "0 0.6 0.8 50deg");
    // Whole turns stay.
    assert_eq!(at("0 1 0 0deg", "2 0 0 450deg", -0.5), "x 225deg");
    // Without movement it is as written.
    let p = Page::new("<p id=a style='rotate: 2 0 2 90deg'>x");
    assert_eq!(p.get("a", "rotate"), "2 0 2 90deg");
}

#[test]
fn what_is_new_starts_with_the_next_frame() {
    let mut p = Page::new(
        "<style>@keyframes k { to { left: 100px } }
         p { position: relative; left: 0; top: 0 }
         .t { transition: top 1s linear -.5s; top: 100px }
         .k { animation: k 1s linear -.5s }</style>
         <p id=a>x<p id=b>x<p id=c>x",
    );
    let tops = |p: &Page| ["a", "c"].map(|id| p.get(id, "top"));
    p.tick(0.0);
    p.cx.between_frames = true;
    // One after the other, and looked at later, without a frame.
    p.cx.now = Some(3.0);
    p.set("a", "class", "t");
    p.cx.now = Some(7.0);
    p.set("b", "class", "k");
    p.cx.now = Some(9.0);
    p.set("c", "class", "t");
    p.tick(12.0);
    p.tick(400.0);
    assert_eq!(tops(&p), ["50px", "50px"]);
    assert_eq!(p.get("b", "left"), "50px");
    assert_eq!(p.next(), Some(400.0));
    let all = p.map.animations(&p.doc, &p.cx, None, false);
    assert_eq!(all.len(), 3);
    for id in &all {
        let a = p.map.animation(&p.cx, *id).unwrap();
        assert!(a.pending && a.state == PlayState::Running);
        assert_eq!(a.current_time, Some(0.0));
    }
    // A script that sets a time does not wait.
    let of_c = all.into_iter().find(|id| {
        let a = p.map.animation(&p.cx, *id).unwrap();
        a.node == p.id("c")
    });
    p.map.seek_animation(&p.cx, of_c.unwrap(), 100.0).unwrap();
    p.tick(500.0);
    assert_eq!(tops(&p), ["50px", "70px"]);

    p.map.begin_frame(1000.0);
    p.cx.between_frames = false;
    p.tick(1000.0);
    assert_eq!(p.get("a", "top"), "50px");
    assert_eq!(p.get("b", "left"), "50px");
    p.tick(1250.0);
    assert_eq!(p.get("a", "top"), "75px");
    assert_eq!(p.get("b", "left"), "75px");
    let mut ends = p.tick(1501.0);
    ends.retain(|e| !e.starts_with("finish"));
    ends.sort();
    assert_eq!(ends, ["animationend b k 1", "transitionend a top 1"]);
    assert_eq!(p.next(), None);

    // A tick in a frame is enough, and what begins in a frame does not wait.
    p.cx.between_frames = true;
    p.set("b", "class", "");
    p.set("b", "class", "k");
    p.cx.between_frames = false;
    p.tick(2000.0);
    p.set("a", "class", "");
    p.set("a", "class", "t");
    p.tick(2250.0);
    assert_eq!(p.get("a", "top"), "75px");
    assert_eq!(p.get("b", "left"), "75px");
}

/// Starts an animation of 100 ms from a script.
fn short(
    p: &mut Page,
    id: &str,
    part: AnimatedPart,
    css: &str,
    fill: AnimationFill,
) -> AnimationId {
    let node = p.id(id);
    let frame = AnimationFrame {
        css: css.into(),
        ..Default::default()
    };
    let timing = EffectTiming {
        duration: 100.0,
        fill,
        ..Default::default()
    };
    let frames = [frame.clone(), frame];
    p.map
        .animate(&p.cx, node, part, &frames, timing, Composite::Replace)
        .unwrap()
}

#[test]
fn nothing_asks_for_frames_for_ever() {
    use AnimatedPart::{Before, Element};
    let quiet = |p: &mut Page, now: f64, why: &str| {
        p.tick(now);
        p.tick(now + 1.0);
        assert_eq!(p.next(), None, "{why}");
    };
    let html = "<style>.b::before { content: 'x' }</style>
                <div id=o><p id=a class=b style='opacity: .5'>x</div>";
    for css in ["opacity: 1", "font-size: 40px", "--x: 1"] {
        // It ends, its target goes, and later nobody has it any more.
        let mut p = Page::new(html);
        let id = short(&mut p, "a", Element, css, AnimationFill::None);
        p.tick(0.0);
        p.tick(200.0);
        p.tick(300.0);
        p.map.forget_animation(&p.cx, id);
        quiet(&mut p, 400.0, "forgotten");
        assert_eq!(p.style("a").rare.opacity, 0.5);

        // Forgotten before the frame that would show the end of it.
        let id = short(&mut p, "a", Element, css, AnimationFill::None);
        p.tick(420.0);
        p.cx.now = Some(600.0);
        p.map.forget_animation(&p.cx, id);
        quiet(&mut p, 600.0, "forgotten early");
        assert_eq!(p.style("a").rare.opacity, 0.5);
        assert_eq!(p.style("a").text.font_size, 16.0);

        // Cancelled, and only then forgotten.
        let id = short(&mut p, "a", Element, css, AnimationFill::Both);
        p.tick(650.0);
        p.map.cancel_animation(&p.cx, id).unwrap();
        quiet(&mut p, 700.0, "cancelled");
        assert_eq!(p.style("a").rare.opacity, 0.5);
        p.map.forget_animation(&p.cx, id);
        quiet(&mut p, 710.0, "cancelled and forgotten");

        // Hidden by a later one.
        let first = short(&mut p, "a", Element, css, AnimationFill::Both);
        let second = short(&mut p, "a", Element, css, AnimationFill::Both);
        p.tick(720.0);
        quiet(&mut p, 900.0, "replaced");
        p.map.forget_animation(&p.cx, first);
        quiet(&mut p, 910.0, "replaced and forgotten");
        p.map.cancel_animation(&p.cx, second).unwrap();
        p.map.forget_animation(&p.cx, second);
        quiet(&mut p, 920.0, "all gone");

        // On a pseudo-element that goes, and on one that never was.
        let one = short(&mut p, "a", Before, css, AnimationFill::Both);
        p.tick(930.0);
        p.set("a", "class", "");
        quiet(&mut p, 1100.0, "no pseudo-element");
        p.map.forget_animation(&p.cx, one);
        quiet(&mut p, 1110.0, "no pseudo-element, forgotten");
        let one = short(&mut p, "a", Before, css, AnimationFill::None);
        quiet(&mut p, 1300.0, "never a pseudo-element");
        p.map.forget_animation(&p.cx, one);
        quiet(&mut p, 1310.0, "never a pseudo-element, forgotten");

        // Waiting for a frame when it goes.
        let one = short(&mut p, "a", Element, css, AnimationFill::None);
        p.cx.between_frames = true;
        p.set("o", "style", "transition: opacity 1s; opacity: 0");
        p.set("o", "style", "opacity: 0");
        p.map.cancel_animation(&p.cx, one).unwrap();
        p.map.forget_animation(&p.cx, one);
        p.cx.between_frames = false;
        p.tick(1400.0);
        quiet(&mut p, 2500.0, "waited");

        // The element goes, with its animation before or after it.
        let one = short(&mut p, "a", Element, css, AnimationFill::Both);
        p.tick(2510.0);
        let n = p.id("a");
        let change = StyleChange::removed(&p.doc, n).unwrap();
        p.doc.remove(n).unwrap();
        p.restyle(&[change]);
        quiet(&mut p, 2700.0, "removed");
        p.map.forget_animation(&p.cx, one);
        quiet(&mut p, 2710.0, "removed and forgotten");
    }
}

#[test]
fn what_is_not_displayed_asks_for_no_frames() {
    let mut p = Page::new("<div id=o style='display: none'><p id=a>x</div>");
    for skip in [false, true] {
        p.cx.skip_hidden = skip;
        p.map = compute_styles_with(&p.doc, &p.cx, &p.sheets);
        let start = p.cx.now.unwrap();
        let one = short(
            &mut p,
            "a",
            AnimatedPart::Element,
            "opacity: 0",
            AnimationFill::Both,
        );
        p.tick(start + 1.0);
        p.tick(start + 200.0);
        p.tick(start + 201.0);
        assert_eq!(p.next(), None);
        // It is there once it is displayed.
        p.set("o", "style", "");
        assert_eq!(p.style("a").rare.opacity, 0.0);
        p.map.cancel_animation(&p.cx, one).unwrap();
        p.tick(start + 210.0);
        assert_eq!(p.style("a").rare.opacity, 1.0);
        p.set("o", "style", "display: none");
        p.map.forget_animation(&p.cx, one);
        p.tick(start + 220.0);
        p.tick(start + 221.0);
        assert_eq!(p.next(), None);
    }
}

#[test]
fn a_replaced_animation_comes_back_to_an_element_at_rest() {
    let mut p = Page::new("<p id=a style='transition: opacity 1s'>x");
    let part = AnimatedPart::Element;
    let [first, second] =
        [0; 2].map(|_| short(&mut p, "a", part, "opacity: .25", AnimationFill::Both));
    p.tick(0.0);
    p.tick(200.0);
    p.map.cancel_animation(&p.cx, second).unwrap();
    p.map.forget_animation(&p.cx, second);
    p.tick(210.0);
    p.tick(220.0);
    let is = p.map.animation(&p.cx, first).unwrap().replace;
    assert_eq!(is, ReplaceState::Removed);
    p.map.persist_animation(&p.cx, first).unwrap();
    // It sets the property again, so there is no transition.
    p.set("a", "style", "transition: opacity 1s; opacity: .5");
    let events = p.tick(230.0);
    assert!(
        events.iter().all(|e| !e.starts_with("transition")),
        "{events:?}"
    );
    assert_eq!(p.style("a").rare.opacity, 0.25);
    assert_eq!(p.next(), None);
}

#[test]
fn units_follow_the_line_height_that_moves() {
    let mut p = Page::new(
        "<style>#a { width: 20lh; line-height: 10px; transition: line-height 1s linear }
         #a.t { line-height: 20px }</style><div id=a><p id=b style='width: 1lh'>x</div>",
    );
    p.tick(0.0);
    p.set("a", "class", "t");
    assert_eq!(p.get("a", "width"), "200px");
    p.tick(500.0);
    assert_eq!(p.get("a", "width"), "300px");
    assert_eq!(p.get("b", "width"), "15px");
    p.tick(1000.0);
    assert_eq!(p.get("a", "width"), "400px");
    assert_eq!(p.next(), None);
}

#[test]
fn times_far_from_zero_are_exact() {
    let mut p = Page::new(
        "<style>@property --a { syntax: '<angle>'; inherits: false; initial-value: 0deg }
         #a { --a: 100deg; transition: --a 100s cubic-bezier(0, -1.5, 1, -1.5) -50s }
         #a.t { --a: calc(sign(20px) * 180deg) }</style><p id=a>x",
    );
    let begin = 123_456_789.123_456_7;
    p.tick(begin);
    p.cx.between_frames = true;
    p.cx.now = Some(begin + 0.1);
    p.set("a", "class", "t");
    // It does not move while the script runs.
    p.cx.now = Some(begin + 25.3);
    p.set("a", "title", "x");
    let a = p.style("a").custom_property("--a").unwrap().to_string();
    let degrees: f64 = a.trim_end_matches("deg").parse().unwrap();
    assert!((degrees - 20.0).abs() < 1e-3, "{a}");
    let id = p.map.animations(&p.doc, &p.cx, None, false)[0];
    p.map.pause_animation(&p.cx, id).unwrap();
    // This starts at once, and not with the next frame.
    p.map.play_animation(&p.cx, id).unwrap();
    p.cx.between_frames = false;
    p.tick(begin + 30.7);
    let time = p.map.animation(&p.cx, id).unwrap().current_time;
    assert_eq!(time, Some(5.4));
    p.tick(begin + 31.7);
    let time = p.map.animation(&p.cx, id).unwrap().current_time;
    assert_eq!(time, Some(6.4));
}

#[test]
fn sizes_of_the_content_change() {
    if !CALC_SIZE {
        return;
    }
    // For a size of the content of 100px and percentages of 200px, or a text.
    let at_a_quarter = |keywords: bool, a: &str, b: &str| {
        let word = if keywords {
            "allow-keywords"
        } else {
            "numeric-only"
        };
        let page = Page::new(&format!(
            "<style>@keyframes k {{ from {{ width: {a} }} to {{ width: {b} }} }}
             #x {{ interpolate-size: {word}; animation: k 100s -25s linear paused }}
             </style><p id=x>x"
        ));
        let size = page.style("x").layout.width.clone();
        match size.calc_size() {
            Some(c) => format!("{}", (c.resolve(100.0, 200.0) * 1e3).round() / 1e3),
            None => page.get("x", "width"),
        }
    };
    for (keywords, a, b, want) in [
        (
            false,
            "calc-size(auto, size)",
            "calc-size(auto, size * 2)",
            "125",
        ),
        (false, "auto", "calc-size(any, 0px)", "75"),
        (false, "0px", "calc-size(auto, size)", "25"),
        (
            false,
            "calc-size(20px, size)",
            "calc-size(60px, size)",
            "30",
        ),
        (false, "calc-size(50%, size)", "calc-size(60px, size)", "90"),
        (
            false,
            "calc-size(calc-size(min-content, size + 20px), size)",
            "min-content",
            "115",
        ),
        (false, "auto", "calc-size(min-content, size)", "auto"),
        (false, "auto", "0px", "auto"),
        (true, "auto", "0px", "75"),
        (true, "20%", "max-content", "55"),
        (true, "auto", "min-content", "auto"),
        (true, "10px", "50px", "20px"),
        (true, "fit-content(10px)", "50px", "fit-content(10px)"),
        (
            false,
            "calc-size(auto, size)",
            "calc-size(50%, size)",
            "100",
        ),
        (false, "calc-size(auto, size)", "50%", "100"),
        (false, "calc-size(20%, size)", "calc-size(60%, size)", "60"),
    ] {
        assert_eq!(at_a_quarter(keywords, a, b), want, "{a} to {b}");
    }
    // A percentage of something that is not definite is `auto`.
    let page = Page::new(
        "<style>@keyframes k { from { height: calc-size(20px, size) } }
         #x { height: calc-size(60%, size); animation: k 100s -25s linear paused }</style><p id=x>x",
    );
    let size = page.style("x").layout.height.clone();
    let size = size.calc_size().unwrap();
    assert_eq!(
        (size.resolve(30.0, 200.0), size.resolve_open(30.0)),
        (45.0, 30.0)
    );
    // Every step doubles it.
    let mut deep = "auto".to_owned();
    for _ in 0..30 {
        deep = format!("calc-size({deep}, max(size, size + 1px))");
    }
    assert_eq!(at_a_quarter(false, &deep, "calc-size(auto, 0px)"), "130");
    // It is the style after the change that allows it.
    let mut page = Page::new(
        "<style>#x { height: 10px; transition: height 100s linear }
         #x[a] { height: auto; interpolate-size: allow-keywords }</style><p id=x>x",
    );
    page.set("x", "a", "");
    page.tick(50_000.0);
    let size = page.style("x").layout.height.clone();
    assert_eq!(size.calc_size().unwrap().resolve(100.0, 0.0), 55.0);
}

#[test]
fn places_among_the_siblings_in_keyframes() {
    let mut p = Page::new(
        "<style>@keyframes k { from { left: 0 } to { left: calc(100px * sibling-index()) } }
         p { animation: k 100s -50s linear paused }</style><p id=a><p id=b>",
    );
    assert_eq!(
        (p.get("a", "left"), p.get("b", "left")),
        ("50px".into(), "100px".into())
    );
    let a = p.id("a");
    let gone = StyleChange::removed(&p.doc, a).unwrap();
    p.doc.detach(a).unwrap();
    p.restyle(&[gone]);
    assert_eq!(p.get("b", "left"), "50px");
}

#[test]
fn places_among_the_siblings() {
    let mut p = Page::new(
        "<style>
         @property --n { syntax: '<integer>'; inherits: true; initial-value: 0 }
         i { z-index: sibling-index(); order: calc(2 * sibling-count()); --own: sibling-index() }
         i::before { content: ''; left: calc(1px * sibling-index() + 10%) }
         b { z-index: var(--own); --n: calc(sibling-index() + sibling-count()) }
         u { order: var(--n) }
         </style><div id=d><i id=a></i>text<!-- --><i id=b><b id=x></b><b id=y><u id=u></u></b></i><i id=c style='z-index: calc(sibling-index() * 10)'></i></div>",
    );
    let get = |p: &Page, id: &str, name: &str| p.get(id, name);
    let all = |p: &Page| {
        [
            ("a", "z-index"),
            ("b", "z-index"),
            ("b", "order"),
            ("c", "z-index"),
            ("x", "z-index"),
            ("y", "z-index"),
            ("u", "order"),
        ]
        .map(|(id, name)| get(p, id, name))
        .join(" ")
    };
    assert_eq!(all(&p), "1 2 6 30 1 2 4");
    let before = |p: &Page, id: &str| {
        let s = p.map.before(p.id(id)).unwrap();
        property_value(s, "left").unwrap()
    };
    assert_eq!(before(&p, "b"), "calc(10% + 2px)");
    // One is gone, and one is new.
    let (a, d) = (p.id("a"), p.id("d"));
    let gone = StyleChange::removed(&p.doc, a).unwrap();
    p.doc.detach(a).unwrap();
    p.restyle(&[gone]);
    let rest = [("b", "z-index"), ("b", "order"), ("c", "z-index")].map(|(id, n)| get(&p, id, n));
    assert_eq!(rest.join(" "), "1 4 20");
    assert_eq!(before(&p, "b"), "calc(10% + 1px)");
    p.doc.append_child(d, a).unwrap();
    p.restyle(&[StyleChange::inserted(a)]);
    assert_eq!(all(&p), "3 1 6 20 1 2 4");
    // Texts, and where there are no siblings.
    for (property, value, want) in [
        (
            "left",
            "calc(1em * sibling-index( ))",
            "calc(1em * sibling-index())",
        ),
        (
            "rotate",
            "calc(sibling-index() * 2rad * pi)",
            "calc(360deg * sibling-index())",
        ),
        ("z-index", "sibling-count()", "sibling-count()"),
        ("z-index", "calc(sibling-count())", "sibling-count()"),
        (
            "scale",
            "calc(2 * sibling-index())",
            "calc(2 * sibling-index())",
        ),
    ] {
        let has = check_declaration(property, value);
        assert_eq!(
            has,
            DeclarationCheck::Valid(want.into()),
            "{property}: {value}"
        );
    }
    for (property, value) in [
        ("left", "calc(1px * sibling-index(1))"),
        ("left", "calc(10 * sibling-index())"),
        ("left", "sibling-index()"),
        ("rotate", "calc(1px * sibling-index())"),
    ] {
        assert_eq!(
            check_declaration(property, value),
            DeclarationCheck::Invalid,
            "{value}"
        );
    }
}

#[test]
fn container_queries_about_attributes() {
    let mut p = Page::new(
        "<style>
         #d { --a: bar; --n: 2; color: red;
              @container style(--a: attr(data-in)) { & { left: 1px } } }
         @layer x { @container style(--a: attr(data-a type(<custom-ident>))) { b { order: 1 } } }
         @container style(--n < attr(data-n type(<number>), 1)) { b { z-index: 3 } }
         @container not style(--a: attr(data-a type(*))) { b { flex-grow: 5 } }
         </style><div id=d><b id=x></b></div>",
    );
    let all = |p: &Page| {
        ["order", "z-index", "flex-grow"]
            .map(|n| p.get("x", n))
            .join(" ")
    };
    assert_eq!(all(&p), "0 auto 5");
    p.set("d", "data-a", "bar");
    assert_eq!(all(&p), "1 auto 0");
    p.set("d", "data-n", "4");
    assert_eq!(all(&p), "1 3 0");
    p.set("d", "data-n", "no");
    p.set("d", "data-a", "foo");
    assert_eq!(all(&p), "0 auto 5");
    assert_eq!(p.get("d", "color"), "rgb(255, 0, 0)");
}

#[test]
fn halves_of_colour_steps_go_up() {
    let starts = [0.0, 0.1, 17.3, 1234.567, 98_765.432_1].into_iter();
    let cases = [
        ("black", "orange", 0.3, "rgb(77, 50, 0)"),
        ("black", "orange", 1.5, "rgb(255, 248, 0)"),
        ("yellow", "green", 0.3, "rgb(179, 217, 0)"),
        ("yellow", "green", 1.5, "rgb(0, 65, 0)"),
    ];
    for (start, (from, to, at, want)) in starts.flat_map(|s| cases.map(|c| (s, c))) {
        // Half of the time is `at` of the way.
        let y = (8.0 * at - 1.0) / 6.0;
        let mut p = Page::new(&format!(
            "<style>#a {{ color: {from}; transition: color 100s cubic-bezier(0, {y}, 1, {y}) -50s }}\
             .on {{ color: {to} !important }}</style><p id=a>x"
        ));
        p.tick(start);
        p.set("a", "class", "on");
        assert_eq!(p.get("a", "color"), want, "{from} {to} {at} {start}");
    }
}

/// `at` for some offsets, spread evenly.
fn offsets(n: usize, mut at: impl FnMut(usize) -> String) -> String {
    let one = |i| format!("{}% {{ {} }}", i as f64 * 100.0 / n as f64, at(i));
    (0..n).map(one).collect()
}

#[test]
fn many_keyframes_with_all_properties_take_little() {
    let all: Vec<String> = (0..4096)
        .map(|i| format!("{}%", i as f64 / 40.96))
        .collect();
    let mut html = format!(
        "<style>@keyframes x {{ {} {{ all: unset }} }} div {{ animation: x 5s infinite }}</style>",
        all.join(",")
    );
    for i in 0..40 {
        html += &format!("<div id=d{i} style='width: {i}px'></div>");
    }
    let mut p = Page::new(&html);
    p.tick(1.0);
    p.tick(1000.0);
    assert_eq!(p.get("d7", "width"), "auto");
    let bytes = p.map.memory_usage().other_bytes;
    assert!(bytes < 2_000_000, "{bytes}");
    // One of many may be another one at its place.
    let mut p = Page::new(
        "<style>@keyframes x { 0%, 10%, 20%, 30% { left: 1px } 30% { left: 5px } to { left: 5px } }
         #a { position: absolute; animation: x 1s linear }</style><p id=a>",
    );
    p.tick(150.0);
    assert_eq!(p.get("a", "left"), "1px");
    p.tick(250.0);
    assert_eq!(p.get("a", "left"), "3px");
    // Scripts still see where all of them are.
    let mut p = Page::new(
        "<style>@keyframes x { 0%, 10%, 20%, 30% { left: 1px; top: 2px } 40% { left: 2px } to { left: 2px } }
         #a { position: absolute; animation: x 1s linear }</style><p id=a>",
    );
    p.tick(150.0);
    assert_eq!(p.get("a", "left"), "1px");
    p.tick(350.0);
    assert_eq!(p.get("a", "left"), "1.5px");
    let id = p.map.animations(&p.doc, &p.cx, None, true)[0];
    let frames = p.map.animation_frames(id).unwrap();
    let css: Vec<(f64, &str)> = frames
        .iter()
        .map(|f| (f.offset.unwrap(), &*f.css))
        .collect();
    let both = "left: 1px; top: 2px;";
    assert_eq!(
        css[..4],
        [(0.0, both), (0.1, both), (0.2, both), (0.3, both)]
    );
    assert_eq!(css[4], (0.4, "left: 2px;"));
    assert_eq!(css[5].0, 1.0);
}

/// Beyond some bytes in a document keyframes do nothing, but events go on.
#[test]
fn keyframes_of_a_document_have_a_limit() {
    let limit = 34 << 20;
    // Others for each element.
    let names = ["width", "height", "left", "top", "right", "--x"];
    let of = |i| names.map(|n| format!("{n}: {i}em")).join(";");
    let frames = offsets(4000, of);
    let mut html = format!(
        "<style>@keyframes x {{ {frames} }} @keyframes y {{ from {{ left: 1px }} to {{ left: 3px }} }}
         div {{ animation: x 1s linear }}</style>"
    );
    for i in 0..40 {
        html += &format!("<div id=d{i} style='font-size: {}px'></div>", i + 10);
    }
    let mut p = Page::new(&html);
    let events = p.tick(500.0);
    assert_eq!(events.len(), 40);
    let bytes = p.map.memory_usage().other_bytes;
    assert!(bytes < limit, "{bytes}");
    assert_eq!(p.tick(2000.0).len(), 40);
    // Those that are gone leave room.
    for i in 0..40 {
        p.set(&format!("d{i}"), "style", "animation: y 1s linear");
    }
    p.tick(2500.0);
    assert_eq!(p.get("d39", "left"), "2px");
    let bytes = p.map.memory_usage().other_bytes;
    assert!(bytes < 1_000_000, "{bytes}");

    // Those of scripts.
    let mut p = Page::new("<p id=a>x");
    let node = p.id("a");
    let frames: Vec<AnimationFrame> = (0..4000)
        .map(|i| AnimationFrame {
            css: format!("width: {i}px; --a: {i}; transform: translate({i}px) scale(2)"),
            ..Default::default()
        })
        .collect();
    let timing = EffectTiming {
        duration: 100.0,
        fill: AnimationFill::Both,
        ..Default::default()
    };
    let mut ids = Vec::new();
    for _ in 0..40 {
        let one = p.map.animate(
            &p.cx,
            node,
            AnimatedPart::Element,
            &frames,
            timing.clone(),
            Composite::Replace,
        );
        ids.push(one.unwrap());
    }
    p.tick(50.0);
    let bytes = p.map.memory_usage().other_bytes;
    assert!(bytes < limit, "{bytes}");
    assert!(
        p.get("a", "width").starts_with("1999."),
        "{}",
        p.get("a", "width")
    );
    let ends = p.tick(200.0);
    let ends = ends.iter().filter(|e| e.starts_with("finish"));
    assert_eq!(ends.count(), 40);
    for id in ids {
        let _ = p.map.cancel_animation(&p.cx, id);
        p.map.forget_animation(&p.cx, id);
    }
    p.tick(300.0);
    let bytes = p.map.memory_usage().other_bytes;
    assert!(bytes < 1_000_000, "{bytes}");
}

/// What a script sets is the time, whatever the clock says.
#[test]
fn times_that_are_set_are_exact_for_every_clock() {
    let mut p = Page::new(
        "<style>@keyframes k { 0%, 50% { filter: blur(20px) } 50.0001% { filter: blur(5px) } to { filter: blur(0) } }
         #a { animation: k 1000ms linear }</style><p id=a>x",
    );
    p.tick(0.0);
    let id = p.map.animations(&p.doc, &p.cx, None, true)[0];
    // A script counts from where its document began.
    let zero = 1234.567_89;
    let mut now = 0.1;
    for i in 0..5000 {
        now += 0.123_456_7 * f64::from(i % 977) + 1.0 / 3.0;
        p.cx.now = Some(now);
        for rate in [1.0, -1.0, 0.3, 7.0] {
            p.map.set_animation_rate(&p.cx, id, rate).unwrap();
            for time in [500.0, 0.0, 333.25, 999.999] {
                p.map.seek_animation(&p.cx, id, time).unwrap();
                let info = p.map.animation(&p.cx, id).unwrap();
                assert_eq!(info.current_time, Some(time), "{now} {rate}");
                let start = (now - zero - time / rate) + zero;
                p.map.set_animation_start(&p.cx, id, Some(start)).unwrap();
                let info = p.map.animation(&p.cx, id).unwrap();
                assert_eq!(info.current_time, Some(time), "{now} {rate}");
            }
        }
        if i % 50 == 0 {
            p.map.set_animation_rate(&p.cx, id, 1.0).unwrap();
            p.map.seek_animation(&p.cx, id, 500.0).unwrap();
            let moment = p.map.animation(&p.cx, id).unwrap().moment;
            assert_eq!(moment.progress, Some(0.5));
            p.tick(now);
            assert_eq!(p.get("a", "filter"), "blur(20px)", "{now}");
        }
    }
}

#[test]
fn colours_on_their_way_have_more_than_8_bits() {
    let at = |from: &str, to: &str, t: f64| {
        let p = Page::new(&format!(
            "<style>@keyframes k {{ from {{ color: {from} }} to {{ color: {to} }} }}
             #a {{ animation: k 100s linear -{}s paused; color: oklab(0.5 0 0) }}</style><p id=a><b id=b>x",
            t * 100.0
        ));
        assert_eq!(p.get("a", "color"), p.get("b", "color"));
        p.get("a", "color")
    };
    let [black, white] = ["color(srgb 0 0 0)", "color(srgb 1 1 1)"];
    for (from, to, t, want) in [
        ("black", white, 0.0, "oklab(0 0 0)"),
        ("black", white, 0.3, "oklab(0.3 0 0)"),
        (black, "white", 0.6, "oklab(0.6 0 0)"),
        (black, white, 0.3, "oklab(0.3 0 0)"),
        (
            "transparent",
            "color(srgb 1 1 1 / 0.5)",
            0.5,
            "oklab(1 0 0 / 0.25)",
        ),
        ("black", "white", 0.6, "rgb(153, 153, 153)"),
        // A clock with whole nanoseconds is a hair before the half.
        ("black", "orange", 0.299_999_99, "rgb(77, 50, 0)"),
    ] {
        assert_eq!(at(from, to, t), want, "{from} {to} {t}");
    }
    // From what is below, and a transition in its own style.
    let mut p = Page::new(
        "<style>@keyframes k { to { background-color: oklab(1 0 0) } }
         #a { background-color: oklab(0.5 0 0); animation: k 1s linear }
         #c { color: black; transition: color 1s linear } #c.t { color: oklab(0.8 0 0) }
         </style><p id=a>x<p id=c>x",
    );
    p.tick(0.0);
    p.set("c", "class", "t");
    p.tick(500.0);
    assert_eq!(p.get("a", "background-color"), "oklab(0.75 0 0)");
    assert_eq!(p.get("c", "color"), "oklab(0.4 0 0)");
    p.set("c", "class", "");
    p.tick(500.0);
    assert_eq!(p.get("c", "color"), "oklab(0.4 0 0)");
    p.tick(1100.0);
    assert_eq!(p.get("c", "color"), "rgb(0, 0, 0)");
    assert_eq!(p.get("a", "background-color"), "oklab(0.5 0 0)");
}

/// The clock of styles may lag behind that of the frame that started one.
#[test]
fn a_clock_that_lags_does_not_go_back_before_the_start() {
    let mut p = Page::new(
        "<style>@keyframes k { from { left: 0 } to { left: 100px } }
         #a { animation: k 100ms linear -50ms }</style><p id=a>x",
    );
    p.tick(20.0);
    let id = p.map.animations(&p.doc, &p.cx, None, false)[0];
    p.map.seek_animation(&p.cx, id, 50.0).unwrap();
    p.tick(12.0);
    assert_eq!(p.map.animation(&p.cx, id).unwrap().current_time, Some(50.0));
}

#[test]
fn an_animated_float_says_what_the_keyframe_says() {
    let mut p = Page::new(
        "<style>@keyframes side { from, to { float: right; clear: left } }
         @keyframes text { from { float: left; clear: both } to { float: inline-end; clear: inline-start } }
         @keyframes last { to { float: right } }
         p { animation: 1s linear } #a { float: inline-start; clear: inline-end; animation-name: side }
         #b { float: left; animation-name: text } #c { float: inline-start; animation-name: last }</style>
         <p id=a>x<p id=b>x<p id=c>x",
    );
    let both = |p: &Page, id: &str| p.get(id, "float") + " " + &p.get(id, "clear");
    p.tick(250.0);
    assert_eq!(p.style("a").layout.float, Float::Right);
    assert_eq!(both(&p, "a"), "right left");
    assert_eq!(both(&p, "b"), "left both");
    // Of this one there is only an end.
    assert_eq!(both(&p, "c"), "inline-start none");
    p.tick(750.0);
    assert_eq!(p.style("b").layout.float, Float::Right);
    assert_eq!(both(&p, "b"), "inline-end inline-start");
    assert_eq!(both(&p, "c"), "right none");
    p.tick(1100.0);
    assert_eq!(both(&p, "a"), "inline-start inline-end");
    assert_eq!(both(&p, "b"), "left none");
    assert_eq!(both(&p, "c"), "inline-start none");
}

#[test]
fn geometry_of_svg_moves() {
    let mut p = Page::new(
        "<style>circle { r: 10px; cx: 50%; transition: r 1s linear } .on { r: 30px !important }</style>\
         <svg><circle id=a /></svg>",
    );
    p.set("a", "class", "on");
    p.tick(0.0);
    p.tick(500.0);
    assert_eq!(p.style("a").custom_property("--lean-svg-r"), Some("20px"));
    let events = p.tick(1100.0);
    assert!(events.iter().any(|e| e == "transitionend a r 1"), "{events:?}");
    assert_eq!(p.style("a").custom_property("--lean-svg-r"), Some("30px"));
}

#[test]
fn a_quiet_tick_does_not_repeat_variable_damage() {
    let mut p = Page::new("<p id=a>quiet");
    p.tick.silent = true;
    p.tick(5.0);
    assert!(!p.tick.silent);
    assert!(p.tick.changed.is_empty() && p.tick.composited.is_empty());
}

#[test]
fn one_due_animation_does_not_hide_the_other_targets() {
    let mut p = Page::new(
        "<style>@keyframes fade{from{opacity:0}to{opacity:1}}
         div{animation:fade 1s linear infinite}</style><div id=a></div><div id=b></div>",
    );
    p.tick(0.0);
    p.tick(50.0);
    let seen = std::cell::RefCell::new(Vec::new());
    let next = p.map.next_tick(&p.cx, &|node, _| {
        seen.borrow_mut().push(node);
        true
    });
    about(next, 50.0);
    assert!(seen.borrow().contains(&p.id("a")));
    assert!(seen.borrow().contains(&p.id("b")));
}

#[test]
fn flex_calc_sorts_dimensions_before_functions() {
    assert_eq!(
        check_declaration("flex", "2 3 calc(12px + (sign(30cqw - 9px) * 4px))"),
        DeclarationCheck::Valid("2 3 calc(12px + (4px * sign(30cqw - 9px)))".into())
    );
}
