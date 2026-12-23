//! What becomes of a document in a frame when the frame is gone before its
//! session has heard of it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_js::FrameId;
use lean_net::Client;

use super::*;
use crate::frames::{Seat, TOP};

fn texts(d: &Document) -> String {
    d.descendants(d.root()).filter_map(|n| d.text(n)).collect()
}

/// It keeps what is its own: nothing is read from the document around it, and
/// nothing is done to that.
#[test]
fn no_other_document_stands_for_one_that_is_gone() {
    let client = Arc::new(Client::new(Default::default()));
    let page = "<!doctype html><style>p { color: red }</style><p id=a>one<p><input id=i><script>
        const a = document.querySelector('p'); let n = 0; setInterval(() => a.append(++n % 2 ? '.' : ','), 1);
        document.addEventListener('mousemove', () => a.append('moved'))</script>";
    let coded: String = page.bytes().map(|b| format!("%{b:02x}")).collect();
    for noticed in [false, true] {
        let to = Navigation::to(format!("data:text/html;charset=utf-8,{coded}"));
        let mut arrived = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
        let seat = Seat::default();
        let group = seat.group.clone();
        let me = group.add(TOP, "x");
        arrived.seat = Seat { me, depth: 1, ..seat };
        let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        s.run(Instant::now());
        s.refresh();
        let Engine::Live(l) = &s.engine else { panic!("scripts run") };
        let (own, around) = (l.js().clone(), l.js().of(FrameId::MAIN));
        assert!(own.frame() != FrameId::MAIN && !own.is_gone());
        around.with_document_mut(|d| {
            let body = d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("body")).unwrap();
            for _ in 0..200 {
                let e = d.create_element("p");
                let text = d.create_text("around");
                let _ = (d.append_child(e, text), d.append_child(body, e));
            }
        });
        let before = around.with_document(texts);
        let (last, version) = (own.with_document(texts), s.generation());
        assert!(last.contains("one") && !before.contains("one"));
        group.remove(me);
        if noticed {
            // Something else in the engine has noticed first.
            own.windows().borrow_mut().sync(&own);
            assert!(own.is_gone());
        }
        for i in 0..5 {
            let now = Instant::now() + Duration::from_millis(20 * i);
            s.command(Command::Eval("document.body.append('evil')".into()), now);
            s.command(Command::Mouse { kind: MouseKind::Move, point: (10.0, 10.0), mods: Mods::default() }, now);
            s.run(now);
            s.animate();
            s.refresh();
            let _ = (s.take_updates(), s.memory(), s.pending(Duration::ZERO), s.listens(), s.overlay());
        }
        if !noticed {
            // It hears of it when it looks for the others.
            own.windows().borrow_mut().sync(&own);
        }
        assert!(own.is_gone() && own.with_document(texts).contains("one"));
        assert!(!noticed || (own.with_document(texts) == last && s.generation() == version));
        // The tests of the engine itself, for what sessions seldom do.
        own.with_document_mut(|d| {
            let text = d.create_text("late");
            let html = d.children(d.root()).filter(|&n| d.is_element(n)).last().unwrap();
            d.append_child(html, text).unwrap();
        });
        own.run_parser(|d| assert!(texts(d).ends_with("late")));
        assert!(own.on(|_| ()).is_none() && own.with_view(|_| ()).is_none() && own.take_mutations().records.is_empty());
        own.look(|d, view| assert!(view.is_none() && texts(d).contains("one")));
        assert_eq!((s.wake_at(Instant::now()), s.is_dirty(), s.refresh()), (None, false, false));
        s.command(Command::Visible(false), Instant::now());
        s.command(Command::Freeze, Instant::now());
        assert_eq!(around.with_document(texts), before);
        s.close();
    }
}
