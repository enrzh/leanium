//! CSS animations and transitions of live pages: what moves, what scripts hear
//! of it, and that nobody is woken for what nobody sees.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{render, Color, Rect};
use lean_shell::session::{Arrived, Cancel, Command, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{ScriptOptions, Viewport};

struct Page<'a> {
    s: PageSession<'a>,
    updates: Vec<Update>,
    frames: u32,
}

fn data(html: &str) -> String {
    let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
    format!("data:text/html;charset=utf-8,{coded}")
}

fn options() -> SessionOptions {
    let mut o = SessionOptions::default();
    o.load.viewport = Viewport { width: 400.0, height: 300.0, device_pixel_ratio: 1.0 };
    o
}

fn with_options(html: &str, options: SessionOptions, f: impl FnOnce(&mut Page)) {
    let client = Arc::new(Client::new(Default::default()));
    let html = format!("<!doctype html><style>body {{ margin: 0; font: 16px/20px sans-serif }}</style>{html}");
    let mut arrived = Arrived::fetch(&client, &Navigation::to(data(&html)), options).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, updates: Vec::new(), frames: 0 };
    page.run(40);
    f(&mut page);
}

fn with(html: &str, f: impl FnOnce(&mut Page)) {
    with_options(html, options(), f);
}

impl Page<'_> {
    /// What the window does: frames only if they are wanted.
    fn turn(&mut self) {
        let now = Instant::now();
        if self.s.wake_at(now).is_some_and(|t| t <= now) {
            self.s.run(now);
        }
        if self.s.wants_animation() || self.s.is_dirty() {
            self.s.animate();
            self.s.refresh();
            self.frames += 1;
        }
        self.updates.extend(self.s.take_updates());
    }

    fn run(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.turn();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn until(&mut self, what: &str, mut f: impl FnMut(&mut Page) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f(self) {
            assert!(Instant::now() < end, "never: {what}");
            self.run(10);
        }
    }

    fn send(&mut self, c: Command) {
        self.s.command(c, Instant::now());
        self.turn();
    }

    /// Without a frame before or after it.
    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), Instant::now());
        self.updates.extend(self.s.take_updates());
        let at = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))).unwrap();
        match self.updates.remove(at) {
            Update::Evaluated(Ok(v)) => v,
            Update::Evaluated(Err(e)) => panic!("{js}: {e}"),
            _ => unreachable!(),
        }
    }

    fn number(&mut self, js: &str) -> f64 {
        self.eval(js).parse().unwrap()
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let (sx, sy) = self.s.scroll();
        let picture = self.s.paint(|layout, fonts, images| {
            let list = layout.display_list(fonts, Rect::new(sx, sy, 400.0, 300.0));
            render(&list, images, fonts, 400, 300, 1.0, Color::WHITE).unwrap()
        });
        let p = picture.unwrap().pixel(x, y).unwrap();
        [p.red(), p.green(), p.blue()]
    }

    /// How long nobody has to do anything; `None` for ever.
    fn rest(&self) -> Option<Duration> {
        let now = Instant::now();
        assert!(!self.s.wants_animation() && !self.s.is_dirty());
        self.s.wake_at(now).map(|t| t.saturating_duration_since(now))
    }

    fn rests(&mut self) {
        self.run(60);
        self.frames = 0;
        self.run(120);
        assert_eq!(self.frames, 0);
        assert!(self.rest().is_none_or(|t| t > Duration::from_secs(1)), "{:?}", self.rest());
    }
}

const LOG: &str = "<script>const log=[];const note=(...a)=>log.push(a.join(':'));</script>";
const SPIN: &str = "@keyframes spin{to{transform:rotate(360deg)}} .spin{width:20px;height:20px;background:red;animation:spin 1s linear infinite}";

#[test]
fn an_animation_goes_its_way_and_tells() {
    let html = format!(
        "{LOG}<style>@keyframes go{{from{{width:100px}}to{{width:200px}}}} #a{{height:50px;background:red;width:20px}} .on{{animation:go .3s linear 50ms}}</style>
        <div id=o><div id=a></div></div><script>
        for (const t of ['animationstart','animationiteration','animationend','animationcancel']) o.addEventListener(t, e => note(e.type, e.target.id, e.isTrusted, e.bubbles, e.cancelable));
        a.className='on'</script>"
    );
    with(&html, |p| {
        p.until("the start", |p| p.eval("log.length") == "1");
        p.run(30);
        let first = p.number("a.offsetWidth");
        assert!((100.0..200.0).contains(&first), "{first}");
        p.run(60);
        let second = p.number("a.offsetWidth");
        assert!(second > first, "{first} {second}");
        assert_eq!(p.pixel(90, 20), [255, 0, 0]);
        p.until("the end", |p| p.eval("log.length") == "2");
        assert_eq!(p.eval("log.join(' ')"), "animationstart:a:true:true:false animationend:a:true:true:false");
        assert_eq!(p.eval("a.offsetWidth"), "20");
        assert_eq!(p.pixel(90, 20), [255, 255, 255]);
        p.rests();
    });
}

#[test]
fn animations_go_along_with_the_page() {
    let html = "<style>@keyframes grow{from{width:0}to{width:400px}} @keyframes in{from{height:0}to{height:100px}}
        #bar{position:fixed;top:0;height:10px;background:red;animation:grow linear;animation-timeline:scroll()}
        #box{margin-top:700px;width:50px;background:blue;height:100px}
        #box div{animation:in linear both;animation-timeline:view();animation-range:entry;position:absolute}
        #end{height:900px}</style><div id=bar></div><div id=box><div id=in></div></div><div id=end></div><script>1</script>";
    with(html, |p| {
        // 1700 px in a window of 300.
        p.rests();
        assert_eq!(p.eval("[bar.offsetWidth, document.documentElement.scrollHeight, CSS.supports('animation-timeline','view()')].join()"), "0,1700,true");
        p.eval("scrollTo(0, 350)");
        p.run(60);
        assert_eq!(p.eval("bar.offsetWidth"), "100");
        assert_eq!(p.pixel(90, 5), [255, 0, 0]);
        assert_eq!(p.pixel(110, 5), [255, 255, 255]);
        p.rests();
        // At the very end it is still there.
        p.eval("scrollTo(0, 5000)");
        p.run(60);
        assert_eq!(p.eval("bar.offsetWidth+','+document.getElementById('in').offsetHeight"), "400,100");
        p.rests();
        p.eval("bar.style.animationTimeline = 'none'");
        p.run(60);
        assert_eq!(p.eval("bar.offsetWidth"), "0");
        p.rests();
    });
}

#[test]
fn animations_go_along_with_a_box_and_with_what_passes_it() {
    let html = "<style>@keyframes go{from{width:0}to{width:100px}} .m{height:5px;animation:go linear both}
        #s{width:100px;height:100px;overflow:auto;scroll-timeline:--s;timeline-scope:--v} #p{height:200px}
        #v{height:50px;view-timeline:--v} #q{height:150px} #a,#b{animation-timeline:--s} #b{animation-range:50% 100%}
        #c{animation-timeline:--v;animation-range:contain} body{timeline-scope:--s}</style>
        <div id=s><div class=m id=b></div><div class=m id=c></div><div id=p></div><div id=v></div><div id=q></div></div><div class=m id=a></div><script>1</script>";
    with(html, |p| {
        // 410 px in 100. `v` begins at 210: all of it is seen from 160 to 210.
        p.eval("const all = () => [a, b, c].map((e) => Math.round(e.offsetWidth)).join()");
        for (to, want) in [("0", "0,0,0"), ("155", "50,0,0"), ("185", "60,19,50"), ("310", "100,100,100"), ("0", "0,0,0")] {
            p.eval(&format!("s.scrollTop = {to}"));
            p.run(60);
            assert_eq!(p.eval("all()"), want, "{to}");
            p.rests();
        }
    });
}

#[test]
fn a_transition_begins_when_script_looks() {
    let html = format!(
        "{LOG}<style>#a{{height:50px;width:50px;background:red;opacity:1;transition:opacity .2s linear}}</style><div id=a></div><script>
        for (const t of ['transitionrun','transitionstart','transitionend','transitioncancel']) a.addEventListener(t, e => note(e.type));</script>"
    );
    with(&html, |p| {
        p.rests();
        assert_eq!(p.eval("a.style.opacity=0; getComputedStyle(a).opacity"), "1");
        // The time stands still while a script runs.
        assert_eq!(p.eval("const t=performance.now(); while(performance.now()<t+80); getComputedStyle(a).opacity"), "1");
        p.run(80);
        let half = p.number("getComputedStyle(a).opacity");
        assert!(half > 0.0 && half < 1.0, "{half}");
        p.until("the end", |p| p.eval("log.includes('transitionend')") == "true");
        assert_eq!(p.eval("log.join(' ')"), "transitionrun transitionstart transitionend");
        assert_eq!(p.eval("getComputedStyle(a).opacity"), "0");
        assert_eq!(p.pixel(20, 20), [255, 255, 255]);
        p.rests();
        // Taken back halfway.
        p.eval("log.length=0; a.style.opacity=1");
        p.run(60);
        p.eval("a.style.display='none'");
        p.until("the cancel", |p| p.eval("log.at(-1)") == "transitioncancel");
        p.rests();
    });
}

#[test]
fn hover_moves_without_any_script() {
    let html = "<style>#a{height:50px;width:50px;background:rgb(255,0,0);transition:background-color .15s linear} #a:hover{background:rgb(0,0,255)}</style><div id=a></div>";
    with(html, |p| {
        p.rests();
        p.send(Command::Mouse { kind: MouseKind::Move, point: (10.0, 10.0), mods: Mods::default() });
        p.until("something between", |p| {
            let [r, _, b] = p.pixel(20, 20);
            r > 0 && b > 0
        });
        p.until("blue", |p| p.pixel(20, 20) == [0, 0, 255]);
        p.rests();
    });
}

#[test]
fn a_page_without_scripts_moves() {
    let mut o = options();
    o.load.scripts = ScriptOptions { enabled: false, ..ScriptOptions::default() };
    let html = "<style>@keyframes go{from{background:rgb(255,0,0)}to{background:rgb(0,0,255)}} #a{height:50px;width:50px;animation:go .2s linear forwards}</style><div id=a></div>";
    with_options(html, o, |p| {
        p.until("blue", |p| p.pixel(20, 20) == [0, 0, 255]);
        p.rests();
    });
}

#[test]
fn what_nobody_sees_wakes_nobody() {
    let html = format!("{LOG}<style>{SPIN} #gap{{height:4000px}}</style><div id=gap></div><div id=a class=spin></div>");
    with(&html, |p| {
        p.rests();
        // It is right when a script looks, all the same.
        let turn = "getComputedStyle(a).transform";
        let first = p.eval(turn);
        std::thread::sleep(Duration::from_millis(80));
        assert_ne!(p.eval(turn), first);
        p.rests();
        p.send(Command::Scroll(0.0, 3800.0));
        p.frames = 0;
        p.run(200);
        assert!(p.frames > 5, "{}", p.frames);
        // In a hidden tab,
        p.send(Command::Visible(false));
        p.frames = 0;
        p.run(200);
        assert_eq!(p.frames, 0);
        assert!(!p.s.wants_animation());
        let first = p.eval(turn);
        std::thread::sleep(Duration::from_millis(80));
        assert_ne!(p.eval(turn), first);
        p.send(Command::Visible(true));
        p.run(200);
        assert!(p.frames > 5, "{}", p.frames);
        // and when it is gone.
        p.eval("a.style.display='none'");
        p.rests();
    });
}

#[test]
fn delays_and_steps_are_slept_through() {
    let html = "<style>@keyframes go{to{opacity:0}} div{width:50px;height:50px;background:red} #a{animation:go .1s 30s} #b{animation:go 40s steps(4) infinite}</style><div id=a></div><div id=b></div>";
    with(html, |p| {
        p.rests();
        let rest = p.rest().unwrap();
        assert!(rest > Duration::from_secs(5) && rest < Duration::from_secs(10), "{rest:?}");
    });
}

#[test]
fn moving_and_fading_lays_nothing_out() {
    let many = "<p>text</p>".repeat(3000);
    let html = format!("<style>{SPIN}</style><div class=spin></div><div id=n></div>{many}");
    with(&html, |p| {
        p.run(100);
        let before = (p.s.rebuilt(), p.s.generation());
        let from = Instant::now();
        p.frames = 0;
        for _ in 0..20 {
            p.turn();
            std::thread::sleep(Duration::from_millis(1));
        }
        let each = from.elapsed() / 20;
        assert!(p.frames > 10 && p.s.generation() > before.1);
        assert_eq!(p.s.rebuilt(), before.0);
        eprintln!("a frame of a spinner among 3000 paragraphs: {each:?}");
        assert!(each < Duration::from_millis(60), "{each:?}");
    });
}

#[test]
fn ten_thousand_that_move_are_one_frame() {
    let many = "<i></i>".repeat(10_000);
    let html = format!("{LOG}<style>{SPIN} i{{display:block;width:1px;height:1px;animation:spin 1s linear infinite}}</style>{many}");
    with(&html, |p| {
        p.run(300);
        let from = Instant::now();
        p.s.animate();
        p.s.refresh();
        let took = from.elapsed();
        eprintln!("10,000 spinners: {took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
        // Script looks at each of them, in a tab that nobody sees.
        p.send(Command::Visible(false));
        std::thread::sleep(Duration::from_millis(80));
        let from = Instant::now();
        p.eval("let n=0; for (const i of document.querySelectorAll('i')) n+=getComputedStyle(i).transform.length; n");
        eprintln!("all of them looked at: {:?}", from.elapsed());
        assert!(from.elapsed() < Duration::from_secs(4), "{:?}", from.elapsed());
    });
}

#[test]
fn less_motion_is_told_live() {
    let html = format!(
        "{LOG}<style>{SPIN} @media (prefers-reduced-motion: reduce) {{ .spin {{ animation: none; height: 30px }} }}</style><div id=a class=spin></div>
        <script>const m=matchMedia('(prefers-reduced-motion: reduce)'); note(m.matches); m.onchange=e=>note('change',e.matches)</script>"
    );
    with(&html, |p| {
        assert_eq!(p.eval("a.offsetHeight"), "20");
        p.send(Command::ReduceMotion(true));
        p.run(30);
        assert_eq!(p.eval("log.join(' ')+a.offsetHeight"), "false change:true30");
        p.rests();
        p.send(Command::ReduceMotion(false));
        p.run(30);
        assert_eq!(p.eval("log.join(' ')+a.offsetHeight"), "false change:true change:false20");
        assert!(p.s.wants_animation());
    });
    let mut o = options();
    o.reduced_motion = true;
    with_options(&html, o, |p| assert_eq!(p.eval("log.join(' ')+a.offsetHeight"), "true30"));
}

#[test]
fn without_animations_all_stays_still() {
    let mut o = options();
    o.animations = false;
    let html = format!("{LOG}<style>{SPIN} #b{{transition:opacity 9s}}</style><div id=a class=spin></div><div id=b></div>");
    with_options(&html, o, |p| {
        p.rests();
        assert_eq!(p.eval("b.style.opacity=0; getComputedStyle(b).opacity+getComputedStyle(a).transform"), "0none");
        p.rests();
    });
}

/// First the events, then the callbacks, and both see the same time.
#[test]
fn a_frame_has_its_order() {
    let html = format!(
        "{LOG}<style>@keyframes go{{from{{width:0}}to{{width:1000px}}}} #a{{height:9px;animation:go 1s linear .1s}}</style><div id=a></div><script>
        a.onanimationstart=()=>{{ note('start'); requestAnimationFrame(()=>note('after')) }};
        const f=()=>{{ const w=getComputedStyle(a).width; if(log.at(-1)==='start') {{ const t=performance.now(); while(performance.now()<t+20); note('frame',w===getComputedStyle(a).width) }} if(!log.includes('after')) requestAnimationFrame(f) }};
        requestAnimationFrame(f)</script>"
    );
    with(&html, |p| {
        p.until("all of it", |p| p.eval("log.includes('after')") == "true");
        assert_eq!(p.eval("log.join(' ')"), "start frame:true after");
    });
}

/// Changes to a page do not have what moves begin again, and what they start
/// goes with the rest.
#[test]
fn changes_leave_what_moves_alone() {
    let many = "<p>text</p>".repeat(1000);
    let html = format!("{LOG}<style>@keyframes go{{from{{width:0}}to{{width:1000px}}}} #a{{height:9px;animation:go 10s linear}}</style><div id=a></div><div id=n></div>{many}");
    with(&html, |p| {
        let mut last = p.number("parseFloat(getComputedStyle(a).width)");
        for i in 0..10 {
            p.eval(&format!("n.textContent='{i}'; n.style.width='{i}px'; for(const x of document.querySelectorAll('p')) x.className='c{i}'"));
            p.run(30);
            let now = p.number("parseFloat(getComputedStyle(a).width)");
            assert!(now > last && now < 990.0, "{last} {now}");
            last = now;
        }
    });
}

/// Frames have their own clock and see their own animations; what a foreign
/// one can find out is what it could before.
#[test]
fn frames_move_and_hear_of_less_motion() {
    let inner = format!(
        "<style>{SPIN}</style><div id=a class=spin></div><script>const m=matchMedia('(prefers-reduced-motion: reduce)');
         const say=x=>parent.postMessage(x,'*'); a.addEventListener('animationiteration',()=>say('round')); m.onchange=()=>say('less '+m.matches); say('here '+m.matches)</script>"
    )
    .replace("1s linear", ".1s linear")
    .replace('"', "&quot;");
    // Without `allow-same-origin` its origin is foreign to the page.
    for sandbox in ["", "sandbox=allow-scripts"] {
        let html = format!("{LOG}<script>onmessage=e=>note(e.data,e.origin)</script><iframe {sandbox} srcdoc=\"{inner}\"></iframe>");
        with(&html, |p| {
            p.until("rounds", |p| p.eval("log.filter(l=>l.startsWith('round')).length>2") == "true");
            assert!(p.eval("log[0]").starts_with("here false"));
            p.send(Command::ReduceMotion(true));
            p.until("less motion", |p| p.eval("log.some(l=>l.startsWith('less true'))") == "true");
        });
    }
    // A sandbox without scripts moves, as nothing of it is told to anybody.
    let still = format!("<style>{SPIN}</style><div class=spin></div>");
    with(&format!("{LOG}<iframe sandbox srcdoc=\"{still}\"></iframe>"), |p| {
        p.run(200);
        assert_eq!(p.eval("frames.length"), "1");
    });
}

/// Styling everything again is no new start, and a node with the id of one
/// that is gone does not take over what moved there.
#[test]
fn much_at_once_leaves_what_moves_alone() {
    let html = format!(
        "{LOG}<style>@keyframes go{{from{{width:0}}to{{width:1000px}}}} .go{{height:9px;animation:go 10s linear}}
        #t{{height:10px;transition:height 5s linear}} #t.tall{{height:1000px}}</style><div id=a class=go></div><div id=t></div><div id=n></div>"
    );
    with(&html, |p| {
        let mut last = p.number("parseFloat(getComputedStyle(a).width)");
        // By a script that looks at once, and by one that does not.
        for look in ["a.offsetWidth", "0"] {
            for count in [3000, 5000] {
                p.eval(&format!("n.replaceChildren(...Array.from({{length:{count}}},()=>document.createElement('p'))); {look}"));
                p.run(60);
                p.eval(&format!("n.textContent=''; {look}"));
                p.run(60);
                let now = p.number("parseFloat(getComputedStyle(a).width)");
                assert!(now > last && now < 990.0, "{look} {count}: {last} {now}");
                last = now;
            }
        }
        // What is different by then has its transition.
        p.eval("t.className='tall'; n.replaceChildren(...Array.from({length:5000},()=>document.createElement('p'))); 0");
        p.run(100);
        let height = p.number("t.offsetHeight");
        assert!((10.0..990.0).contains(&height), "{height}");
    });
}

#[test]
fn a_reused_id_starts_anew() {
    let html = format!(
        "{LOG}<style>@keyframes go{{from{{width:0}}to{{width:1000px}}}} .go{{height:9px;animation:go 10s linear}}
        .slow{{width:0;transition:width 10s linear}}</style><section id=n></section>"
    );
    for (count, look) in [(1, "0"), (1, "n.offsetWidth"), (5000, "0"), (5000, "n.offsetWidth")] {
        with(&html, |p| {
            let make = |class: &str, n: usize| format!("n.replaceChildren(...Array.from({{length:{n}}},()=>{{const e=document.createElement('div');e.className='{class}';return e}})); {look}; 0");
            p.eval(&make("go", count));
            p.run(400);
            let first = p.number("parseFloat(getComputedStyle(n.firstChild).width)");
            assert!(first > 20.0, "{first}");
            // They are gone, and others of the same kind come in their place.
            p.eval("n.textContent=''; 0");
            p.s.low_memory(lean_mem::MemoryPressure::Critical);
            p.eval(&make("go", count));
            p.run(1);
            let most = p.number("Math.max(...Array.from(n.children,e=>parseFloat(getComputedStyle(e).width)))");
            assert!(most < first, "{count} {look}: {first} {most}");
            p.eval("n.textContent=''; 0");
            p.s.low_memory(lean_mem::MemoryPressure::Critical);
            p.eval(&make("slow", count));
            p.run(30);
            assert_eq!(p.number("Math.max(...Array.from(n.children,e=>e.offsetWidth))"), 0.0, "{count} {look}");
        });
    }
}

/// What only a shadow or a blur brings into the window moves, too.
#[test]
fn a_shadow_that_is_seen_moves() {
    for (style, seen) in [("filter:drop-shadow(900px 0 0 red)", true), ("", false)] {
        let html = format!("{LOG}<style>{SPIN} #o{{position:absolute;left:-700px;width:20px;{style}}}</style><div id=o><div class=spin></div></div>");
        with(&html, |p| {
            p.frames = 0;
            p.run(200);
            assert_eq!(p.frames > 3, seen, "{style}: {}", p.frames);
        });
    }
}

/// `element.animate()`: what scripts see, what is painted, and that it ends.
#[test]
fn scripts_animate() {
    let html = format!("{LOG}<div id=a style='width:50px;height:50px;background:red'></div><div id=b></div>");
    with(&html, |p| {
        p.rests();
        p.eval(
            "x = a.animate({marginLeft:['0px','200px']}, {duration:300, fill:'forwards'});
             x.onfinish = () => note('finish', getComputedStyle(a).marginLeft); x.finished.then(() => note('finished')); x.ready.then(() => note('ready')); 0",
        );
        assert_eq!(p.eval("getComputedStyle(a).marginLeft"), "0px");
        p.until("the way", |p| p.number("parseFloat(getComputedStyle(a).marginLeft)") > 40.0);
        // Both clocks are the same.
        let off = p.number("const at = x.currentTime; Math.abs(parseFloat(getComputedStyle(a).marginLeft) - at / 300 * 200)");
        assert!(off < 0.01, "{off}");
        p.until("the end", |p| p.eval("log.length") == "3");
        assert_eq!(p.eval("log.join(' ')"), "ready finished finish:200px");
        assert_eq!(p.pixel(220, 20), [255, 0, 0]);
        p.rests();
        // Standing still at a time of its own, and gone.
        assert_eq!(p.eval("x.pause(); x.currentTime = 150; getComputedStyle(a).marginLeft"), "100px");
        assert_eq!(p.eval("x.effect.setKeyframes({marginLeft:['0px','40px']}); getComputedStyle(a).marginLeft"), "20px");
        assert_eq!(p.eval("x.effect.updateTiming({duration:600}); getComputedStyle(a).marginLeft"), "10px");
        assert_eq!(p.eval("x.cancel(); getComputedStyle(a).marginLeft + a.getAnimations().length"), "0px0");
        p.until("the picture", |p| p.pixel(220, 20) == [255, 255, 255]);
        p.rests();
        // It stays without the animation.
        assert_eq!(p.eval("y = a.animate({width:'80px'}, {duration:100, fill:'both'}); y.finish(); y.commitStyles(); y.cancel(); a.style.width"), "80px");
        assert_eq!(p.eval("a.animate({width:'bogus'}, 100).effect.getKeyframes().map(k => k.width).join()"), "");
    });
}

/// Those of style sheets are objects for scripts, too.
#[test]
fn scripts_find_those_of_style_sheets() {
    let html = format!(
        "{LOG}<style>@keyframes go{{from{{width:0}}to{{width:100px}}}} #a{{height:9px;animation:go 10s linear}} #b{{opacity:1;transition:opacity 10s linear}}</style><div id=a></div><div id=b></div>"
    );
    with(&html, |p| {
        assert_eq!(p.eval("x = a.getAnimations()[0]; x.animationName + x.playState + x.effect.getTiming().duration"), "gorunning10000");
        assert_eq!(p.eval("x.pause(); x.currentTime = 5000; getComputedStyle(a).width"), "50px");
        assert_eq!(p.eval("x.effect.getKeyframes().map(k => k.offset + k.width).join()"), "00px,1100px");
        assert_eq!(p.eval("getComputedStyle(b).opacity; b.style.opacity = 0; y = document.getAnimations(); y.length + y[0].transitionProperty"), "2opacity");
        p.eval("a.onanimationend = e => note(e.type, e.animationName, e.elapsedTime); x.onfinish = () => note('finish'); x.finish(); 0");
        p.until("the end", |p| p.eval("log.length") == "2");
        assert_eq!(p.eval("log.sort().join(' ')"), "animationend:go:10 finish");
        p.eval("log.length = 0; b.ontransitioncancel = e => note(e.type, e.propertyName); y[0].oncancel = () => note('cancel'); y[0].cancel(); 0");
        p.until("the cancel", |p| p.eval("log.length") == "2");
        assert_eq!(p.eval("getComputedStyle(b).opacity + log.sort().join(' ')"), "0cancel transitioncancel:opacity");
        p.rests();
    });
}

/// An end that no clock can tell, of something that nobody sees.
#[test]
fn an_end_beyond_all_time() {
    with(&format!("{LOG}<div style='height:9000px'></div><p id=a>a</p>"), |p| {
        for times in ["{duration:1e13,iterations:1.2e9}", "{duration:1e15,iterations:1e6}", "{duration:1,delay:1e22}", "1e300"] {
            p.eval(&format!("a.animate({{opacity:[0,1]}}, {times}); 0"));
            p.run(40);
        }
        assert_eq!(p.eval("a.getAnimations().length"), "4");
        p.rests();
    });
}

/// New elements that move at once, each of them, do not make a page slow.
#[test]
fn many_elements_animated_by_script() {
    let html = format!("{LOG}<style>i{{display:block;height:1px}}</style><section id=n></section>");
    with(&html, |p| {
        let t = Instant::now();
        let some = "for (let k = 0; k < 1000; k++) { const e = document.createElement('i'); n.append(e); e.animate({opacity:[0,1]}, 50) } 0";
        for _ in 0..3 {
            let t = Instant::now();
            p.eval(some);
            println!("1,000 more in {:?}", t.elapsed());
        }
        p.eval("for (let k = 0; k < 2000; k++) { const e = document.createElement('i'); n.append(e); e.animate({opacity:[0,1]}, {duration:200, fill:'forwards'}) } 0");
        let made = t.elapsed();
        p.until("the end", |p| p.eval("document.getAnimations().filter(a => a.playState === 'running').length") == "0");
        p.until("rest", |p| {
            p.frames = 0;
            p.run(100);
            p.frames == 0
        });
        p.rests();
        println!("made in {made:?}, all in {:?}", t.elapsed());
        assert!(made < Duration::from_secs(5), "{made:?}");
    });
}

/// What ends while a script looks at it is told with the next frame, and not
/// when something else moves some day.
#[test]
fn an_end_that_script_has_seen_is_told() {
    let html = format!(
        "{LOG}<style>i{{display:block;height:20px;transition:opacity 60ms linear}} .on{{opacity:0}}</style><i id=a></i><script>
        a.addEventListener('transitionend', () => note('end'));getComputedStyle(a).opacity;a.className='on'</script>"
    );
    with(&html, |p| {
        // Without a frame between the look and the end of the test's own wait.
        let seen = p.eval("(()=>{{const t=performance.now();while(performance.now()<t+120);}})();document.getAnimations().length+getComputedStyle(a).opacity");
        assert_eq!(seen, "00");
        p.run(80);
        assert_eq!(p.eval("log.join()"), "end");
        p.rests();
    });
}

/// What begins between two frames begins with the next one, all of it at the
/// same time, also where nobody sees it. Then the page rests again; hidden, it
/// is not woken for what waits.
#[test]
fn what_waits_for_a_frame_starts_together() {
    let html = format!(
        "{LOG}<style>@keyframes go{{to{{opacity:0}}}} i{{display:block;width:20px;height:20px;background:red}} .on{{animation:go .15s linear}}
        #b{{transition:opacity .15s linear}} #b.on{{animation:none;opacity:0}} #c{{margin-top:3000px}}</style><i id=a></i><i id=b></i><i id=c></i><script>
        for (const t of ['animationend','transitionend']) document.addEventListener(t, e => note(e.target.id));
        const wait=ms=>{{const t=performance.now();while(performance.now()<t+ms);}};
        const go=()=>{{for(const e of [a,b,c]){{getComputedStyle(e).opacity;e.className='on';getComputedStyle(e).opacity;wait(8)}}}};
        const all=()=>document.getAnimations();
        const starts=()=>new Set(all().map(e=>Math.round(e.startTime*100))).size+' of '+all().length</script>"
    );
    with(&html, |p| {
        for round in 0..2 {
            assert_eq!(p.eval("go();all().map(e=>e.playState+Math.round(e.currentTime)).join()"), "running0,running0,running0");
            p.run(30);
            assert_eq!(p.eval("starts()"), "1 of 3", "{round}");
            p.until("the end", |p| p.eval("log.length") == "3");
            assert_eq!(p.eval("log.sort().join()"), "a,b,c");
            p.rests();
            p.eval("for(const e of [a,b,c])e.className='';log.length=0");
            p.until("rest", |p| p.eval("all().length") == "0");
            p.rests();
            p.eval("log.length=0");
        }
        p.send(Command::Visible(false));
        p.eval("go()");
        p.rests();
        assert_eq!(p.eval("log.length"), "0");
        p.send(Command::Visible(true));
        p.until("the end", |p| p.eval("log.length") == "3");
        p.rests();
    });
}

/// What the window has a picture of is moved without a layout and without
/// painting the page, and comes back to it in the end.
#[test]
fn a_window_moves_its_pictures_itself() {
    let html = format!(
        "{LOG}<style>{SPIN} #a{{position:absolute;left:100px;top:100px}} #b{{position:absolute;left:200px;top:100px;width:20px;height:20px;background:blue}}</style>
        <div id=a class=spin></div><div id=b></div>"
    );
    with(&html, |p| {
        let offered = |p: &Page| p.s.may_be_apart();
        p.until("the offer", |p| offered(p).len() == 1);
        let own = offered(p)[0];
        // A square of 20 turns within 29.
        assert!(own.reach.x > 75.0 && own.reach.x < 96.0 && own.reach.right() > 124.0 && own.reach.right() < 145.0, "{:?}", own.reach);
        let split = |p: &Page| {
            let apart = p.s.may_be_apart();
            let view = lean_layout::View { viewport: Rect::new(0.0, 0.0, 400.0, 300.0), clip: Rect::new(0.0, 0.0, 400.0, 300.0), fixed: true };
            p.s.paint(|layout, fonts, _| layout.split(fonts, &view, &apart)).unwrap()
        };
        let first = split(p);
        assert_eq!((first.moving.len(), first.stay.len()), (1, 0), "{:?}", first.stay);
        let piece = (first.moving[0].node, first.moving[0].part);
        p.s.set_apart([piece]);
        let (generation, mut places) = (p.s.generation(), Vec::new());
        for _ in 0..10 {
            p.run(20);
            places.extend(p.s.take_moved());
        }
        assert!(places.len() > 5 && places.iter().all(|m| m.piece == piece && m.opacity == 1.0), "{places:?}");
        assert!(places.windows(2).any(|w| w[0].matrix != w[1].matrix));
        assert_eq!(p.s.generation(), generation, "nothing else has changed");
        // Scripts see the same.
        let seen = p.eval("getComputedStyle(a).transform !== 'none' && a.getBoundingClientRect().width > 20");
        assert_eq!(seen, "true");
        // Another colour is another picture.
        p.eval("a.style.background = 'lime'; 0");
        p.until("the change", |p| p.s.generation() != generation);
        // It ends, and is a part of the page again.
        p.eval("a.className = ''; a.style.cssText = 'width:20px;height:20px;background:lime'; 0");
        p.until("the end", |p| offered(p).is_empty());
        p.until("the page", |p| p.pixel(110, 110) == [0, 255, 0]);
        p.s.set_apart([]);
        p.rests();
    });
}

/// What a frame shows, what is inside of something transformed and what is not
/// only moved stays on the page.
#[test]
fn some_that_move_stay_on_the_page() {
    for (body, count) in [
        ("<div class=spin></div>", 1),
        ("<div class=spin><iframe srcdoc=x></iframe></div>", 0),
        ("<div style='transform:scale(2)'><div class=spin></div></div>", 0),
        ("<style>@keyframes wide{to{width:90px}}</style><div style='height:9px;animation:wide 1s infinite'></div>", 0),
        ("<style>@keyframes fade{to{opacity:0}}</style><p style='animation:fade 1s infinite'>text</p>", 1),
        // What style sheets put there moves like an element,
        ("<style>#a{position:relative} #a::before{content:'';position:absolute;width:9px;height:9px;animation:spin 1s infinite}</style><p id=a>text</p>", 1),
        ("<style>#a::after{content:'x';display:inline-block;animation:spin 1s infinite}</style><p id=a>text</p>", 1),
        // but not in what is transformed, or if it is not known how long it is.
        ("<style>#a{transform:scale(2)} #a::before{content:'';position:absolute;width:9px;height:9px;animation:spin 1s infinite}</style><p id=a>text</p>", 0),
        ("<style>#a::before{content:attr(id);display:block;width:9px;height:9px;animation:spin 1s infinite}</style><p id=a>text</p>", 0),
    ] {
        with(&format!("{LOG}<style>{SPIN}</style>{body}"), |p| {
            p.run(100);
            assert_eq!(p.s.may_be_apart().len(), count, "{body}");
        });
    }
}

/// A dot of a style sheet that pulses for ever: the window moves it, and nothing
/// goes on when it is a little out of sight.
#[test]
fn a_dot_that_pulses_is_moved_by_the_window() {
    let html = format!(
        "{LOG}<style>body{{margin:0}} @keyframes pulse{{0%{{transform:scale(0);opacity:0}}50%{{transform:scale(.1);opacity:.3}}100%{{transform:scale(1);opacity:0}}}}
        #a{{position:relative;margin-left:100px;width:50px;height:50px}} #a::before{{content:'';display:block;position:absolute;width:36px;height:36px;top:-18px;left:-18px;border-radius:50%;background:blue;opacity:0;animation:pulse .5s ease-out infinite}}
        #a::after{{content:'';position:absolute;width:12px;height:12px;top:-6px;left:-6px;background:blue}} #gap{{height:100px}} #far{{height:3000px}}</style>
        <div id=gap></div><div id=a><b>x</b></div><div id=far></div>"
    );
    with(&html, |p| {
        p.until("the offer", |p| p.s.may_be_apart().len() == 1);
        let own = p.s.may_be_apart()[0];
        assert_eq!(own.part, lean_style::AnimatedPart::Before);
        let r = own.reach;
        assert!(r.x > 70.0 && r.x <= 82.0 && r.y > 70.0 && r.y <= 82.0 && r.right() >= 118.0 && r.right() < 130.0, "{r:?}");
        p.s.set_apart([(own.node, own.part)]);
        let generation = p.s.generation();
        p.s.take_moved();
        let mut places = Vec::new();
        for _ in 0..10 {
            p.run(20);
            places.extend(p.s.take_moved());
        }
        assert!(places.len() > 5 && places.windows(2).any(|w| w[0].matrix != w[1].matrix), "{places:?}");
        assert_eq!(p.s.generation(), generation, "nothing else has changed");
        p.s.set_apart([]);
        p.send(Command::Scroll(0.0, 400.0));
        p.run(50);
        p.rests();
        p.send(Command::Scroll(0.0, 0.0));
        p.frames = 0;
        p.run(200);
        assert!(p.frames > 5, "{}", p.frames);
    });
}

/// `animate()` asks for no style: a change that is taken back starts nothing.
/// One of a new element that has the id of an old one is its own.
#[test]
fn an_animation_does_not_look_at_the_styles() {
    let html = format!("{LOG}<style>div{{opacity:1;transition:opacity 1s}}</style><div id=a>a</div><section id=n></section>");
    with(&html, |p| {
        let how = "a.offsetWidth; a.style.opacity = 0; a.animate({width: ['1px', '9px']}, 1000); a.style.opacity = ''; a.offsetWidth;
            document.getAnimations().map(x => x.constructor.name).join()";
        assert_eq!(p.eval(how), "Animation");
        let how = "a.getAnimations().forEach(x => x.cancel()); a.animate({opacity: [0.5, 0.5]}, 1000); a.style.opacity = 0; getComputedStyle(a).opacity";
        assert_eq!(p.eval(how), "0.5");
        for _ in 0..3 {
            p.eval("n.innerHTML = '<i>1</i><i>2</i><i>3</i>'; n.offsetWidth; 0");
            p.eval("n.innerHTML = ''; 0");
            p.run(50);
            let how = "n.innerHTML = '<b>1</b><b>2</b>'; const all = [...n.children].map(e => e.animate({opacity: [0.25, 0.25]}, 5000));
                all.map(x => getComputedStyle(x.effect.target).opacity) + ' ' + n.getAnimations({subtree: true}).length";
            assert_eq!(p.eval(&format!("{{ {how} }}")), "0.25,0.25 2");
        }
    });
}

#[test]
fn view_transition_blends_then_releases_both_pictures() {
    with(
        "<style>body{background:red}</style><script>let state=''</script>",
        |p| {
            let bytes = |p: &Page| {
                p.s.paint(|_, _, images| images.memory_usage().raw_bytes)
                    .unwrap()
            };
            let initial = bytes(p);
            p.eval("const t=document.startViewTransition(()=>document.body.style.background='blue'); t.ready.then(()=>state='ready'); t.finished.then(()=>state='done'); 0");
            p.until("ready", |p| p.eval("state") == "ready");
            assert!(bytes(p) >= initial + 2 * 400 * 300 * 4);
            p.run(65);
            let [red, green, blue] = p.pixel(20, 20);
            assert!(red > 0 && blue > 0 && green < 3, "{red} {green} {blue}");
            p.until("finished", |p| p.eval("state") == "done");
            assert_eq!(p.pixel(20, 20), [0, 0, 255]);
            assert_eq!(bytes(p), initial);
        },
    );
}

#[test]
fn view_transition_blocks_hidden_controls_and_refreshes_new_pixels() {
    with("<style>body{background:red}::view-transition-group(root){animation-duration:2s}</style><script>let resume, ready=false, clicks=0</script>", |p| {
        p.eval("const t=document.startViewTransition(()=>{document.body.innerHTML='<button style=width:100px;height:60px>go</button>'; document.body.onclick=()=>clicks++; return new Promise(r=>resume=r)}); t.ready.then(()=>ready=true); 0");
        p.until("old picture", |p| p.eval("typeof resume") == "function");
        let click = |p: &mut Page| {
            for kind in [MouseKind::Down(0), MouseKind::Up(0)] {
                p.send(Command::Mouse { kind, point: (10., 10.), mods: Mods::default() });
            }
        };
        click(p);
        assert_eq!(p.eval("clicks"), "0");
        p.eval("resume()");
        p.until("new picture", |p| p.eval("ready") == "true");
        p.eval("document.body.style.background='blue'");
        p.run(120);
        assert!(p.pixel(150, 100)[2] > 0);
        assert!(p.s.paint(|_, _, i| i.memory_usage().raw_bytes).unwrap() > 0);
        click(p);
        assert_eq!(p.eval("clicks"), "1");
    });
}

#[test]
fn view_transition_named_animation_and_skip() {
    with(
        "<style>#a{width:50px;height:40px;background:red;view-transition-name:card}
        ::view-transition-old(card){animation:stay 4s both}
        ::view-transition-new(card){animation:hide 4s both}
        @keyframes stay{from,to{opacity:1}} @keyframes hide{from,to{opacity:0}}
        </style><div id=a></div><script>let state=''</script>",
        |p| {
            p.eval("const t=document.startViewTransition(()=>a.style.background='blue'); t.ready.then(()=>state='ready'); t.finished.then(()=>state='done'); 0");
            p.until("ready", |p| p.eval("state") == "ready");
            p.run(300);
            assert_eq!(p.eval("getComputedStyle(document.documentElement,'::view-transition-new(card)').opacity"), "0");
            assert_eq!(p.pixel(20, 20), [255, 0, 0]);
            p.eval("t.skipTransition()");
            p.until("finished", |p| p.eval("state") == "done");
            assert_eq!(p.pixel(20, 20), [0, 0, 255]);
            assert_eq!(p.s.paint(|_, _, i| i.memory_usage().raw_bytes), Some(0));
        },
    );
}

#[test]
fn view_transition_reduced_motion_updates_without_images() {
    let mut o = options();
    o.reduced_motion = true;
    with_options("<script>let state=''</script>", o, |p| {
        p.eval("const t=document.startViewTransition(()=>document.body.style.background='red'); t.ready.then(()=>state+='ready'); t.finished.then(()=>state+='done'); 0");
        p.until("done", |p| p.eval("state") == "readydone");
        assert_eq!(p.pixel(20, 20), [255, 0, 0]);
        assert_eq!(p.s.paint(|_, _, i| i.memory_usage().raw_bytes), Some(0));
    });
}

#[test]
fn view_transition_duplicate_after_async_update_releases_old_capture() {
    with("<style>div{height:20px;view-transition-name:item}</style><div></div><script>let state='',resume</script>", |p| {
        p.eval("const t=document.startViewTransition(async()=>{state='waiting';await new Promise(r=>resume=r);document.body.append(document.createElement('div'))}); t.ready.catch(e=>state=e.name); t.finished.then(()=>state+=' done'); 0");
        p.until("old capture", |p| p.eval("state") == "waiting");
        assert!(p.s.paint(|_, _, i| i.memory_usage().raw_bytes).unwrap() > 0);
        p.eval("resume()");
        p.until("invalid names", |p| p.eval("state") == "InvalidStateError done");
        assert_eq!(p.s.paint(|_, _, i| i.memory_usage().raw_bytes), Some(0));
    });
}

#[test]
fn script_timelines_follow_the_same_boxes_as_css() {
    let html = "<style>@keyframes grow{from{width:0}to{width:100px}}
        #s{width:100px;height:100px;overflow:auto;scroll-timeline:--s}
        #subject{height:100px;margin:100px 0 0} #tail{height:100px}
        body{timeline-scope:--s} #a{animation:grow linear both;animation-timeline:--s}
        #a,#b,#c{height:5px}</style>
        <div id=s><div id=subject></div><div id=tail></div></div>
        <div id=a></div><div id=b></div><div id=c></div><script>1</script>";
    with(html, |p| {
        p.eval("const line = new ScrollTimeline({source:s}), view = new ViewTimeline({subject});
            const widths = {width:['0px','100px']};
            const anim = b.animate(widths, {timeline:line,fill:'both'});
            const other = new Animation(new KeyframeEffect(c,widths,{duration:500,fill:'both'}),view);
            other.play()");
        for at in [0, 100, 200, 0] {
            p.eval(&format!("s.scrollTop = {at}"));
            p.run(60);
            let n = at / 2;
            assert_eq!(p.eval("[line.currentTime,view.currentTime,anim.currentTime,a.offsetWidth,b.offsetWidth,c.offsetWidth].join()"),
                format!("{n}%,{n}%,{n}%,{n},{n},{n}"));
            p.rests();
        }
        p.eval("anim.playbackRate=-1; anim.startTime=1000; s.scrollTop=50");
        p.run(60);
        assert_eq!(p.eval("[anim.currentTime,b.offsetWidth].join()"), "75%,75");
        assert_eq!(
            p.eval(
                "view.source === s && view.subject === subject && view instanceof ScrollTimeline"
            ),
            "true"
        );
    });
}

#[test]
fn an_observer_and_a_moving_svg_do_not_rebuild_trimmed_text() {
    let html = format!(
        "{LOG}<style>{SPIN} p{{text-box:trim-end cap alphabetic}}</style>
         <svg id=icon class=spin width=20 height=20><rect width=20 height=20 /></svg>
         <p id=near>words</p><div class=spin id=far style='margin-top:5000px'></div>
         <script>const ro=new ResizeObserver(es=>note(es[0].target.id));ro.observe(near)</script>"
    );
    with(&html, |p| {
        p.until("observer", |p| p.eval("log.length") == "1");
        let before = p.s.rebuilt();
        for _ in 0..5 {
            p.eval("ro.unobserve(near);ro.observe(near);0");
            let generation = p.s.generation();
            p.s.animate();
            p.s.refresh();
            assert!(p.s.generation() <= generation + 1);
        }
        assert_eq!(p.s.rebuilt(), before);
        assert_eq!(p.eval("log.length"), "6");
        assert_eq!(p.eval("getComputedStyle(far).transform !== 'none'"), "true");
    });
}
