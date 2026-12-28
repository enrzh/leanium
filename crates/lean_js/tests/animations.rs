//! Web Animations with a host that keeps what it is told, moves animations by
//! their clock, and has one of a style sheet; and values of `element.style`.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use common::{check, page, run};
use lean_dom::NodeId;
use lean_js::{
    AnimationClock, AnimationComposite, AnimationEvent, AnimationEventKind, AnimationInfo, AnimationKeyframe,
    AnimationNumber, AnimationPlayState, AnimationRequest, AnimationSource, AnimationTiming, CssValue, DomView,
    JsConfig, JsError, JsHost, JsRuntime, LogLevel,
};

#[derive(Default)]
struct Stage {
    now: f64,
    /// How long it takes to make styles.
    slow: f64,
    all: BTreeMap<AnimationNumber, (AnimationRequest, AnimationSource)>,
    last: AnimationNumber,
    dropped: Vec<AnimationNumber>,
    persisted: Vec<AnimationNumber>,
    told: Vec<String>,
    errors: Vec<String>,
    times: Vec<Option<f64>>,
    checks: usize,
    /// Those that wait for a frame to begin.
    waits: Vec<AnimationNumber>,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Stage>>);

impl Stage {
    fn time(&self, id: AnimationNumber) -> Option<f64> {
        let clock = self.all.get(&id)?.0.clock;
        clock.start.map_or(clock.hold, |s| Some((self.now - s) * clock.rate))
    }
}

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        self.0.borrow_mut().told.push(message.to_owned());
    }
    fn uncaught(&mut self, error: &JsError) {
        self.0.borrow_mut().errors.push(error.message.clone());
    }
    fn now(&mut self) -> f64 {
        self.0.borrow().now
    }
    fn css_value(&mut self, property: &str, value: &str) -> CssValue {
        self.0.borrow_mut().checks += 1;
        match (property, value) {
            ("odd", _) => CssValue::Unchecked,
            (_, "bogus") => CssValue::Invalid,
            ("width", v) if v.starts_with('-') => CssValue::Invalid,
            (_, "007px") => CssValue::Valid("7px".to_owned()),
            (_, v) => CssValue::Valid(v.to_lowercase()),
        }
    }
    fn animates(&mut self) -> bool {
        true
    }
    fn animate(&mut self, view: &DomView, request: AnimationRequest) -> Option<AnimationNumber> {
        let s = &mut *self.0.borrow_mut();
        s.times.push(view.timeline());
        s.last += 1;
        s.all.insert(s.last, (request, AnimationSource::Script));
        Some(s.last)
    }
    fn set_animation_clock(&mut self, _: &DomView, id: AnimationNumber, clock: AnimationClock) {
        self.set_clock(id, clock);
    }
    fn set_animation_timing(&mut self, _: &DomView, id: AnimationNumber, timing: AnimationTiming) {
        self.0.borrow_mut().all.get_mut(&id).unwrap().0.timing = timing;
    }
    fn set_animation_keyframes(
        &mut self,
        _: &DomView,
        id: AnimationNumber,
        keyframes: Vec<AnimationKeyframe>,
        composite: AnimationComposite,
    ) {
        let mut s = self.0.borrow_mut();
        let request = &mut s.all.get_mut(&id).unwrap().0;
        (request.keyframes, request.composite) = (keyframes, composite);
    }
    fn animation_keyframes(&mut self, _: &DomView, id: AnimationNumber) -> Vec<AnimationKeyframe> {
        self.0.borrow().all[&id].0.keyframes.clone()
    }
    fn animation(&mut self, _: &DomView, id: AnimationNumber) -> Option<AnimationInfo> {
        let s = self.0.borrow();
        let (request, source) = s.all.get(&id)?;
        let current = s.time(id);
        Some(AnimationInfo {
            node: request.node,
            pseudo: request.pseudo.clone(),
            source: source.clone(),
            state: match request.clock.start {
                None => AnimationPlayState::Paused,
                Some(_) if current >= Some(request.timing.duration) => AnimationPlayState::Finished,
                Some(_) => AnimationPlayState::Running,
            },
            start: request.clock.start,
            current,
            rate: request.clock.rate,
            pending: s.waits.contains(&id),
            timing: request.timing.clone(),
        })
    }
    fn animations(&mut self, _: &DomView, node: Option<NodeId>, below: bool) -> Vec<AnimationNumber> {
        let s = self.0.borrow();
        let fits = |r: &AnimationRequest| node.is_none_or(|n| n == r.node || below);
        s.all.iter().filter(|(_, (r, _))| fits(r)).map(|(id, _)| *id).collect()
    }
    fn animation_styles(&mut self, _: &DomView, id: AnimationNumber) -> Option<Vec<(String, String)>> {
        let time = self.0.borrow().time(id)?;
        Some(vec![("opacity".to_owned(), (time / 100.0).to_string())])
    }
    fn persist_animation(&mut self, _: &DomView, id: AnimationNumber) {
        self.0.borrow_mut().persisted.push(id);
    }
    fn drop_animation(&mut self, id: AnimationNumber) {
        let s = &mut *self.0.borrow_mut();
        s.all.remove(&id);
        s.dropped.push(id);
    }
    fn computed_style(&mut self, view: &DomView, _: NodeId, _: &str) -> Option<String> {
        let mut s = self.0.borrow_mut();
        s.times.push(view.timeline());
        s.now += s.slow;
        Some("block".to_owned())
    }
}

impl Host {
    fn set_clock(&mut self, id: AnimationNumber, clock: AnimationClock) {
        let s = &mut *self.0.borrow_mut();
        s.waits.retain(|w| *w != id);
        s.all.get_mut(&id).unwrap().0.clock = clock;
    }
}

fn stage() -> (JsRuntime, Host) {
    let host = Host::default();
    let doc = lean_dom::parse_html(b"<!DOCTYPE html><p id=p></p><p id=q></p>", None);
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://example.com/").unwrap();
    (js, host)
}

/// A frame at this time, with what the host has to report.
fn frame(js: &mut JsRuntime, host: &Host, now: f64) {
    let ended: Vec<_> = {
        let s = &mut *host.0.borrow_mut();
        let before = std::mem::replace(&mut s.now, now);
        let ids: Vec<_> = s.all.keys().copied().collect();
        ids.into_iter()
            .filter(|id| {
                let (r, _) = &s.all[id];
                let end = r.timing.duration;
                r.clock.start.is_some_and(|start| before - start < end && now - start >= end)
            })
            .collect()
    };
    let events: Vec<_> = ended.into_iter().map(|id| event(host, AnimationEventKind::Finish, id)).collect();
    js.deliver_animations(now, &events);
    js.run_animation_frame();
}

fn event(host: &Host, kind: AnimationEventKind, id: AnimationNumber) -> AnimationEvent {
    let s = host.0.borrow();
    let node = s.all[&id].0.node;
    AnimationEvent { kind, animation: id, node, pseudo: String::new(), name: "spin".to_owned(), elapsed: 0.1 }
}

#[test]
fn an_animation_of_script() {
    let (mut js, host) = stage();
    host.0.borrow_mut().now = 50.0;
    check(
        &mut js,
        &[
            (
                "a = p.animate({ opacity: [0, 1], width: ['007px', '-1px'] }, { duration: 100, easing: 'ease-in', id: 'x' });
                 log = []; a.onfinish = (e) => log.push('event ' + [e.currentTime, e.timelineTime, e.isTrusted]);
                 a.ready.then(() => log.push('ready ' + a.startTime)); a.finished.then((x) => log.push('done ' + (x === a)));
                 [a.playState, a.pending, a.currentTime, a.startTime, a.id].join()",
                "running,true,0,,x",
            ),
            ("p.getAnimations()[0] === a && document.getAnimations().length === 1 && q.getAnimations().length === 0", "true"),
        ],
    );
    {
        let s = host.0.borrow();
        let (r, _) = &s.all[&1];
        assert_eq!(r.clock, AnimationClock { start: None, hold: Some(0.0), rate: 1.0 });
        assert_eq!((r.timing.duration, r.timing.easing.as_str()), (100.0, "ease-in"));
        let css: Vec<_> = r.keyframes.iter().map(|k| (k.offset, k.css.as_str())).collect();
        assert_eq!(css, [(0.0, "opacity: 0; width: 7px;"), (1.0, "opacity: 1;")]);
        assert_eq!(s.times, [Some(50.0)]);
    }
    frame(&mut js, &host, 60.0);
    assert_eq!(host.0.borrow().all[&1].0.clock, AnimationClock { start: Some(60.0), hold: None, rate: 1.0 });
    check(&mut js, &[("log.join('|')", "ready 60"), ("a.pending", "false")]);
    frame(&mut js, &host, 100.0);
    check(
        &mut js,
        &[
            ("[a.currentTime, a.effect.getComputedTiming().progress > 0].join()", "40,true"),
            ("a.commitStyles(); p.style.cssText", "opacity: 0.4;"),
            ("a.effect.updateTiming({ duration: 50 }); a.effect.setKeyframes({ opacity: 1 }); a.effect.composite = 'add'", "add"),
        ],
    );
    assert_eq!(host.0.borrow().all[&1].0.composite, AnimationComposite::Add);
    frame(&mut js, &host, 200.0);
    check(&mut js, &[("log.slice(1).join('|')", "done true|event 50,200,true"), ("p.getAnimations().length", "0")]);
    assert_eq!(host.0.borrow().dropped, [1]);
    assert_eq!(host.0.borrow().errors, Vec::<String>::new());
}

/// The list of keyframes is made without the methods that a page can replace.
#[test]
fn keyframes_cannot_be_forged() {
    let (mut js, host) = stage();
    run(
        &mut js,
        "const { flatMap } = Array.prototype;
         Array.prototype.flatMap = () => { const list = []; list.length = 2 ** 20 + 400; return list; };
         p.animate({ opacity: [0, 1] }, 100); Array.prototype.flatMap = flatMap; 0",
    );
    assert_eq!(host.0.borrow().all[&1].0.keyframes.len(), 2);
}

#[test]
fn stopping_and_turning() {
    let (mut js, host) = stage();
    run(&mut js, "a = p.animate({ left: ['0px', '9px'] }, 100); 0");
    frame(&mut js, &host, 10.0);
    frame(&mut js, &host, 40.0);
    check(&mut js, &[("a.pause(); a.playState + a.currentTime", "paused30")]);
    frame(&mut js, &host, 50.0);
    assert_eq!(host.0.borrow().all[&1].0.clock, AnimationClock { start: None, hold: Some(40.0), rate: 1.0 });
    check(&mut js, &[("a.reverse(); a.playState + a.playbackRate", "running1")]);
    frame(&mut js, &host, 60.0);
    assert_eq!(host.0.borrow().all[&1].0.clock, AnimationClock { start: Some(100.0), hold: None, rate: -1.0 });
    check(
        &mut js,
        &[
            ("a.currentTime = 10; a.startTime", "70"),
            ("a.finish(); a.currentTime + a.playState", "0finished"),
            ("a.cancel(); a.playState + a.currentTime + p.getAnimations().length", "idlenull0"),
            ("try { p.animate({}, { duration: -1 }) } catch (e) { e.name }", "TypeError"),
            ("try { p.animate({}, { easing: 'x' }) } catch (e) { e.name }", "TypeError"),
            ("try { p.animate([{ offset: 0.5 }, { offset: 0.2 }], 1) } catch (e) { e.name }", "TypeError"),
        ],
    );
    assert!(host.0.borrow().all.is_empty());
}

#[test]
fn animations_of_style_sheets() {
    let (mut js, host) = stage();
    let node = js.with_document(|doc| doc.descendants(doc.root()).find(|&n| doc.attrs(n).next().is_some()).unwrap());
    let request = AnimationRequest {
        node,
        pseudo: String::new(),
        keyframes: vec![AnimationKeyframe { easing: "ease".into(), css: "opacity: 0;".into(), ..Default::default() }],
        timing: AnimationTiming { duration: 100.0, ..Default::default() },
        composite: AnimationComposite::Replace,
        clock: AnimationClock { start: Some(0.0), hold: None, rate: 1.0 },
    };
    host.0.borrow_mut().all.insert(7, (request, AnimationSource::Animation("spin".to_owned())));
    host.0.borrow_mut().last = 7;
    let start = event(&host, AnimationEventKind::AnimationStart, 7);
    // Nobody listens, and nobody has asked for animations.
    js.deliver_animations(1.0, &[start.clone(), event(&host, AnimationEventKind::Finish, 7)]);
    run(&mut js, "log = []; document.addEventListener('animationstart', (e) => log.push(e.constructor.name, e.animationName, e.elapsedTime, e.target.id, e.isTrusted, e.animation)); 0");
    js.deliver_animations(2.0, std::slice::from_ref(&start));
    check(
        &mut js,
        &[
            ("log.splice(0).join()", "AnimationEvent,spin,0.1,p,true,"),
            ("[a] = p.getAnimations(); [a.constructor.name, a.animationName, a.playState, a.effect.target.id].join()", "CSSAnimation,spin,running,p"),
            ("JSON.stringify(a.effect.getKeyframes())", r#"[{"offset":0,"computedOffset":0,"easing":"ease","composite":"auto","opacity":"0"}]"#),
            ("a.onfinish = () => log.push('finish'); a.finished.then(() => log.push('done')); p.getAnimations()[0] === a", "true"),
        ],
    );
    js.deliver_animations(3.0, &[start]);
    check(&mut js, &[("log.splice(0).pop() === a", "true")]);
    frame(&mut js, &host, 150.0);
    check(&mut js, &[("log.join()", "done,finish"), ("a.cancel(); a.playState", "idle")]);
    assert_eq!(host.0.borrow().dropped, [7]);
}

#[test]
fn what_begins_between_frames_is_pending() {
    let (mut js, host) = stage();
    let node = js.with_document(|doc| doc.descendants(doc.root()).find(|&n| doc.attrs(n).next().is_some()).unwrap());
    let add = |id: AnimationNumber| {
        let request = AnimationRequest {
            node,
            pseudo: String::new(),
            keyframes: Vec::new(),
            timing: AnimationTiming { duration: 100.0, ..Default::default() },
            composite: AnimationComposite::Replace,
            clock: AnimationClock { start: None, hold: Some(0.0), rate: 1.0 },
        };
        let s = &mut *host.0.borrow_mut();
        s.waits.push(id);
        s.last = id;
        s.all.insert(id, (request, AnimationSource::Animation("spin".to_owned())));
    };
    const LOOK: &str = "[a.playState, a.pending, a.startTime, a.currentTime].join()";
    add(1);
    check(
        &mut js,
        &[
            ("[a] = p.getAnimations(); log = []; a.ready.then((x) => log.push(x === a)); 0", "0"),
            (LOOK, "running,true,,0"),
        ],
    );
    // A frame in which it does not begin yet.
    frame(&mut js, &host, 5.0);
    check(&mut js, &[(LOOK, "running,true,,0"), ("log.join()", "")]);
    host.clone().set_clock(1, AnimationClock { start: Some(10.0), hold: None, rate: 1.0 });
    frame(&mut js, &host, 10.0);
    check(&mut js, &[("log.join()", "true"), (LOOK, "running,false,10,0")]);
    host.0.borrow_mut().now = 30.0;
    check(&mut js, &[(LOOK, "running,false,10,20"), ("a.pause(); a.pending + a.playState", "truepaused")]);
    frame(&mut js, &host, 40.0);
    check(&mut js, &[(LOOK, "paused,false,,30"), ("a.cancel(); a.playState", "idle")]);

    // Script moves one that has not begun: it still begins with a frame.
    add(2);
    check(&mut js, &[("[a] = p.getAnimations(); a.currentTime = 50; [a.pending, a.playState, a.currentTime].join()", "true,running,50")]);
    frame(&mut js, &host, 60.0);
    check(&mut js, &[(LOOK, "running,false,10,50"), ("a.cancel(); 0", "0")]);
    // It is gone before it has begun.
    add(3);
    check(&mut js, &[("[a] = p.getAnimations(); log = []; a.ready.catch((e) => log.push(e.name)); a.pending", "true")]);
    host.0.borrow_mut().all.remove(&3);
    check(&mut js, &[("[a.playState, a.pending].join()", "idle,false"), ("log.join()", "AbortError")]);
}

#[test]
fn the_host_removes_what_is_hidden() {
    let (mut js, host) = stage();
    run(&mut js, "log = []; a = p.animate({ opacity: [0, 0.5] }, { duration: 10, fill: 'forwards' }); a.onremove = (e) => log.push(e.type, a.replaceState, e.currentTime); 0");
    frame(&mut js, &host, 1.0);
    frame(&mut js, &host, 20.0);
    js.deliver_animations(20.0, &[event(&host, AnimationEventKind::Remove, 1)]);
    // It is still there for `commitStyles()`, and comes back with `persist()`.
    check(
        &mut js,
        &[
            ("log.join() + p.getAnimations().length", "remove,removed,100"),
            ("a.commitStyles(); p.style.opacity !== ''", "true"),
            ("a.persist(); a.persist(); a.replaceState + p.getAnimations().length", "persisted1"),
        ],
    );
    assert_eq!((host.0.borrow().persisted.as_slice(), host.0.borrow().dropped.len()), (&[1][..], 0));
}

/// Times, promises and events are there even if nothing moves.
#[test]
fn a_host_that_shows_none() {
    let (mut js, host) = page("<p id=p>");
    run(&mut js, "log = []; a = p.animate({ opacity: 0 }, 100); a.onfinish = () => log.push('finish'); a.finished.then(() => log.push('done')); 0");
    for now in [10.0, 60.0, 130.0, 140.0] {
        host.0.borrow_mut().now = now;
        js.run_until_idle(std::time::Duration::ZERO);
        js.run_animation_frame();
    }
    check(&mut js, &[("log.join() + a.playState", "done,finishfinished")]);
}

#[test]
fn styles_take_what_the_host_knows() {
    let (mut js, host) = stage();
    check(
        &mut js,
        &[
            ("s = p.style; s.color = 'RED'; s.color = 'bogus'; s.top = '007px'; s.cssText", "color: red; top: 7px;"),
            ("s.setProperty('odd', 'Bogus'); s.getPropertyValue('odd')", "Bogus"),
            ("s.cssText = 'left: bogus; width: -3px; color: Blue'; s.cssText + s.length", "color: blue;1"),
            ("p.setAttribute('style', 'top: bogus; left: 007px'); s.left + s.length + p.getAttribute('style')", "7px1top: bogus; left: 007px"),
            // The form of a value counts, not only its numbers.
            ("s.width = '3px'; s.width = '4px'; s.width = '-4px'; s.width", "4px"),
            ("s.transform = 'translate(1px, 2px)'; s.transform = 'translate(3px, 007px)'; s.transform", "translate(3px, 007px)"),
            ("s.left = 'translate(\\0px)'; s.left = '\\0px'; s.left = '5px'; s.left", "5px"),
            ("CSS.supports('color', 'bogus') + ',' + CSS.supports('color: red')", "false,true"),
        ],
    );
    host.0.borrow_mut().checks = 0;
    run(&mut js, "for (let i = 0; i < 1000; i++) { s.top = i + 'px'; s.display = i % 2 ? 'none' : 'block'; } 0");
    assert!(host.0.borrow().checks < 10, "{}", host.0.borrow().checks);
}

#[test]
fn a_task_and_a_frame_have_one_time() {
    let (mut js, host) = stage();
    host.0.borrow_mut().slow = 7.0;
    run(&mut js, "getComputedStyle(p).display");
    assert_eq!(host.0.borrow().times.last(), Some(&None), "nobody has asked for animations");
    run(&mut js, "a = p.animate({ left: ['0px', '9px'] }, 100); 0");
    frame(&mut js, &host, 20.0);
    host.0.borrow_mut().now = 50.0;
    check(&mut js, &[("getComputedStyle(p).display; [a.currentTime, document.timeline.currentTime].join()", "30,50")]);
    assert_eq!(host.0.borrow().times.last(), Some(&Some(50.0)));
    // The frame has the time the host has moved to, however late it is.
    run(&mut js, "requestAnimationFrame((t) => { getComputedStyle(p).display; at = [t, document.timeline.currentTime].join() })");
    js.deliver_animations(60.0, &[]);
    host.0.borrow_mut().now = 64.0;
    js.run_animation_frame();
    check(&mut js, &[("at", "60,60")]);
    assert_eq!(host.0.borrow().times.last(), Some(&Some(60.0)));
}

#[test]
fn an_animation_without_speed_stands_where_it_is() {
    let (mut js, host) = stage();
    run(&mut js, "a = p.animate({ left: ['0px', '9px'] }, 100); 0");
    frame(&mut js, &host, 10.0);
    frame(&mut js, &host, 40.0);
    run(&mut js, "a.playbackRate = 0; 0");
    frame(&mut js, &host, 60.0);
    check(&mut js, &[("a.currentTime", "30")]);
    let clock = host.0.borrow().all[&1].0.clock;
    assert_eq!((clock.hold, clock.rate), (Some(30.0), 0.0));
}

#[test]
fn scroll_timeline_constructors() {
    let (mut js, _) = stage();
    check(&mut js, &[
        ("line = new ScrollTimeline(); line.source === document.scrollingElement && line instanceof AnimationTimeline", "true"),
        ("[line.axis, line.duration.unit, line.duration.value, line.currentTime === null].join()", "block,percent,100,true"),
        ("new ScrollTimeline({source:null}).currentTime === null", "true"),
        ("try { new ScrollTimeline({axis:'horizontal'}) } catch(e) { e.name }", "TypeError"),
        ("try { new ViewTimeline({subject:42}) } catch(e) { e.name }", "TypeError"),
    ]);
}
