//! The messages of a page as still pictures.

use lean_ipc::access::{Node, Role, Touch, Tree, Words};
use lean_ipc::act::{Act, Field, Key, Tell, MAX_PASTE};
use lean_ipc::devices::{asked, question, DecoderAct, DecoderNews, Refusal, SpeakerAct, SpeakerNews};
use lean_ipc::drag::{Drag, Start, Step, COPY, MOVE};
use lean_ipc::favor::{Ask, Deed, Favor, List, Marks, Picked, PlayerMark, Post, Question, Reply, Saved, ScrollMark};
use lean_ipc::fresh::{FieldRules, NewField};
use lean_ipc::frame_want::{Framed, Lent, Lets, Shown, MAX_LET, MAX_LET_ORIGIN, MAX_SANDBOXES, UNKNOWN};
use lean_ipc::icon::{self, Icon};
use lean_ipc::media;
use lean_ipc::pad::{Axis, Moves, Pad, Shift, MAX_PADS};
use lean_ipc::rest::{self, Hold, State};
use lean_ipc::secret::{Secret, MAX_PASSWORD};
use lean_ipc::scene::{look, looks};
use lean_ipc::socket::{SocketAct, SocketNews, MAX_PART};
use lean_ipc::still::{Came, Down, Laid, Open, Sharp, Up, Window};
use lean_ipc::store::{self, Change, Cookies, Keep, Kept, Note, Query};
use lean_ipc::want::{self, Flow, Got, Meta, Timed, Want, MAX_UPLOAD};
use lean_ipc::{frame, Frames, Message};

fn there_and_back<M: Message + PartialEq + std::fmt::Debug + Clone>(message: M) {
    let (bytes, _) = frame::encode(7, &message, 0).expect("fits");
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    let got = frames.next::<M>().expect("right").expect("whole");
    assert_eq!((got.about, got.message), (7, message));
}

#[test]
fn the_two_ends_have_numbers_of_their_own() {
    there_and_back(Up::Done { quiet: true });
    // Both have a kind of their own, and that of the answer is not that of `Down::Data`.
    assert_ne!(Down::Done.kind(), Up::Done { quiet: true }.kind());
    assert_ne!(Down::Done.kind(), Down::Data(Vec::new()).kind());
}

#[test]
fn a_long_body_has_its_limits() {
    assert!(frame::encode(1, &Up::Part(vec![0; want::MAX_PART + 1]), 0).is_err());
    // Too long, or here already.
    assert!(hostile(&Up::Want(Want { length: MAX_UPLOAD as u32 + 1, ..Want::default() }), |_| {}).is_err());
    assert!(hostile(&Up::Want(Want { length: 1, body: vec![1], ..Want::default() }), |_| {}).is_err());
}

#[test]
fn messages_arrive_as_sent() {
    there_and_back(Down::Probe);
    there_and_back(Up::Alive);
    let window = Window { width: 800.0, height: 600.0, scale: 2.0 };
    there_and_back(Down::Open(Open {
        url: "http://127.0.0.1/".into(),
        made: Some("blob:http://127.0.0.1/1".into()),
        kind: 0,
        charset: Some("utf-8".into()),
        headers: vec![("content-security-policy".into(), "default-src 'none'".into())],
        sandbox: vec!["allow-scripts".into(), String::new()],
        window,
        dark: false,
        less_motion: true,
        notifications: 1,
        images: true,
        freeze_after: 30_000,
        hides: true,
        came: Came { referrer: "http://a.test/".into(), status: 404, waited: 17, passage: Some("text=a%20b".into()) },
        world: Some((true, "{}".into())),
    }));
    there_and_back(Down::Act(Act::Extension("{}".into())));
    there_and_back(Up::Tell(Tell::Extension("{}".into())));
    there_and_back(Down::Act(Act::ExtensionIn { frame: 3, text: "{}".into() }));
    there_and_back(Up::Tell(Tell::ExtensionIn { frame: 1 << 30, parent: 2, document: 7, gone: true, text: "{}".into() }));
    there_and_back(Down::Act(Act::Watch(true)));
    there_and_back(Up::Tell(Tell::Console("Log: a".into())));
    there_and_back(Down::Data(vec![1, 2, 3]));
    there_and_back(Down::All(None));
    there_and_back(Down::All(Some("cut off".into())));
    there_and_back(Down::Row(9, None));
    there_and_back(Down::Row(9, Some(u64::MAX)));
    there_and_back(Down::Pad(3));
    there_and_back(Down::Sharp(Sharp { fixed: true, scale: 4.0, at: (0, 9000), size: (512, 1) }));
    there_and_back(Down::Act(Act::Look { scale: 2.5, left: 10.0, top: 0.0 }));
    there_and_back(Down::Act(Act::Block(1.0, 2.0)));
    there_and_back(Up::Tell(Tell::Block(Some([1.0, 2.0, 3.0, 4.0]))));
    there_and_back(Down::Resize(window));
    let bars = lean_ipc::favor::BarStyle { hide_vertical: true, ..Default::default() };
    there_and_back(Up::Laid(Laid { bars, content: (1600, 9000), background: 0xffffff, title: "t".into(), anchor: Some(12.5), window, pads: vec![fixed(), sticky(), animated()] }));
    let shift = Shift { id: 7, matrix: [1.0, 0.0, 0.0, 1.0, 30.0, 0.0], opacity: 0.25 };
    there_and_back(Up::Shifts(vec![shift; MAX_PADS]));
    let headers = vec![("accept".to_owned(), "*/*".to_owned())];
    there_and_back(Up::Want(Want { url: "http://127.0.0.1/a".into(), headers: headers.clone(), body: vec![1], ..Want::default() }));
    there_and_back(Up::Want(Want { url: "http://127.0.0.1/a".into(), stream: true, outlives: true, ..Want::default() }));
    there_and_back(Up::Want(Want { length: MAX_UPLOAD as u32, ..Want::default() }));
    there_and_back(Down::Send { from: want::MAX_PART as u32, length: 7 });
    there_and_back(Up::Part(vec![7; want::MAX_PART]));
    there_and_back(Up::Flow(Flow::Taken(u32::MAX)));
    there_and_back(Up::Flow(Flow::Stop));
    there_and_back(Down::Done);
    there_and_back(Down::Bye);
    there_and_back(Up::Meta(0, Meta::Policy("img-src 'none'".into())));
    there_and_back(Up::Meta(7, Meta::Referrer("no-referrer".into())));
    there_and_back(Down::Got(Got { status: 200, headers, charset: Some("utf-8".into()), length: 1, ..Got::default() }));
    // The document of a frame.
    let frame = Framed { sandbox: vec!["allow-scripts".into(), String::new()], led_by: UNKNOWN, form: true, replace: true, lent: Lent { wakes: Lets { all: false, origins: vec!["http://b.test".into()] }, places: Lets { all: true, origins: Vec::new() }, ..Lent::default() } };
    there_and_back(Up::Want(Want { document: 2, frame: Some(frame), ..Want::default() }));
    there_and_back(Down::Got(Got { timed: Some(Timed { sent: 1, answered: u32::MAX, protocol: 2, sizes: [3, u64::MAX, 5], detailed: true }), ..Got::default() }));
    there_and_back(Down::Got(Got { shown: Some(Shown { document: 3, kind: 2, referrer: "http://a.test/".into(), hides: true }), ..Got::default() }));
    let much = Framed { sandbox: vec![String::new(); MAX_SANDBOXES + 1], ..Framed::default() };
    assert!(is_refused(&Up::Want(Want { frame: Some(much), ..Want::default() })));
    // Too many origins, or too long ones, are left out.
    let much = Framed { lent: Lent { fullscreen: Lets { all: false, origins: vec!["o".into(); MAX_LET + 1] }, ..Lent::default() }, ..Framed::default() };
    let long = Framed { lent: Lent { fullscreen: Lets { all: false, origins: vec!["o".repeat(MAX_LET_ORIGIN + 1)] }, ..Lent::default() }, ..Framed::default() };
    for (frame, kept) in [(much, MAX_LET), (long, 0)] {
        let sent = hostile(&Up::Want(Want { frame: Some(frame), ..Want::default() }), |_| {});
        assert!(matches!(sent, Ok(Up::Want(Want { frame: Some(f), .. })) if f.lent.fullscreen.origins.len() == kept));
    }
    there_and_back(Down::Piece(vec![7]));
    there_and_back(Down::Refused("no".into()));
    there_and_back(Down::FindLink("next".into()));
    there_and_back(Up::Link(Some([1.0, 2.0, 3.0, 4.0])));
    there_and_back(Up::Link(None));
}

#[test]
fn windows_of_pages_that_are_larger_or_smaller() {
    for scale in [0.0625, 2.2, 10.0, 40.0] {
        there_and_back(Down::Resize(Window { width: 60.0, height: 40.0, scale }));
    }
    for scale in [0.0, -1.0, 41.0, f32::NAN, f32::INFINITY] {
        let (bytes, _) = frame::encode(7, &Down::Resize(Window { width: 60.0, height: 40.0, scale }), 0).expect("fits");
        let mut frames = Frames::default();
        frames.push(&bytes, &mut Vec::new());
        assert!(frames.next::<Down>().is_err(), "{scale}");
    }
}

#[test]
fn what_is_under_the_pointer() {
    use lean_ipc::act::{Tell, MAX_EXCERPT, MAX_URL};
    let link = Some("http://a.test/".to_owned());
    let video = lean_ipc::act::Video {
        token: 7,
        source: link.clone(),
        playing: true,
        looping: false,
        controls: false,
        picture: true,
    };
    there_and_back(Down::Act(lean_ipc::act::Act::Video(
        7,
        lean_ipc::act::VideoAction::Loop,
    )));
    for field in [None, Some(false), Some(true)] {
        there_and_back(Up::Tell(Tell::Menu {
            video: Some(video.clone()),
            link: link.clone(),
            image: None,
            selected: "words".into(),
            field,
            by: 3,
        }));
    }
    there_and_back(Up::Tell(Tell::Permission { number: 7, what: 2, title: "t".into(), body: "b".into() }));
    let text = "x".repeat(lean_ipc::act::MAX_PASTE);
    there_and_back(Up::Tell(Tell::Permission { number: 7, what: 3, title: String::new(), body: text }));
    let item = "a".repeat(lean_ipc::act::MAX_RICH);
    there_and_back(Up::Tell(Tell::Permission { number: 7, what: 19, title: String::new(), body: item.clone() }));
    for answer in [None, Some("granted".to_owned()), Some(item)] {
        there_and_back(Down::Act(lean_ipc::act::Act::Permission { number: 7, answer }));
    }
    for (what, title) in [(18, ""), (20, ""), (21, "42"), (22, "1"), (23, "1"), (24, "1")] {
        there_and_back(Up::Tell(Tell::Permission { number: 7, what, title: title.into(), body: String::new() }));
    }
    let (bytes, _) = frame::encode(7, &Up::Tell(Tell::Permission { number: 7, what: 25, title: String::new(), body: String::new() }), 0).expect("fits");
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    assert!(frames.next::<Up>().is_err());
    // What is too long is cut, but no address.
    let long = Tell::Menu {
        video: None,
        link,
        image: Some("a".repeat(MAX_URL + 1)),
        selected: "\u{e4}".repeat(MAX_EXCERPT),
        field: None,
        by: 0,
    };
    let (bytes, _) = frame::encode(7, &Up::Tell(long), 0).expect("fits");
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    let got = frames.next::<Up>().expect("right").expect("whole").message;
    assert!(matches!(got, Up::Tell(Tell::Menu { link: Some(_), image: None, selected, .. }) if selected.len() == MAX_EXCERPT));
}

/// A header as wide as a window of 800 px with two pixels each.
fn fixed() -> Pad {
    Pad { look: 1, holes: true, at: (0, 0), size: (1600, 100), moves: None }
}

fn animated() -> Pad {
    let own = sticky();
    Pad { moves: own.moves.map(|m| Moves { stick: None, ..m }), ..own }
}

fn sticky() -> Pad {
    let axis = Axis { at: 40.0, size: 20.0, start: Some(0.0), end: None, hold: (0.0, 900.0) };
    let moves = Moves { id: 9, matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], stick: Some([axis; 2]), opacity: 0.5, clip: Some([0.0, 0.0, 10.0, 10.0]) };
    Pad { look: 2, holes: false, at: (80, 8000), size: (40, 40), moves: Some(moves) }
}

#[test]
fn a_row_is_known_by_its_look() {
    // Three tiles, the last one a column wide.
    let width = 513;
    let pixels = vec![9u8; width as usize * 4 * 3];
    let all = looks(&pixels, width);
    assert_eq!((all.len(), look(&all)), (3, look(&looks(&pixels, width))));
    for (at, tile) in [(0, 0), (255 * 4, 0), (256 * 4 + 3, 1), (512 * 4, 2), (pixels.len() - 1, 2), (513 * 4 * 2 + 300 * 4, 1)] {
        let mut other = pixels.clone();
        other[at] = 8;
        let now = looks(&other, width);
        assert!((0..3).all(|i| (now[i] == all[i]) == (i != tile)) && look(&now) != look(&all), "{at}");
    }
    // Another size is another picture.
    assert_ne!(looks(&pixels[..width as usize * 8], width), all);
    assert!(looks(&[], 0).is_empty());
}

#[test]
fn an_icon_has_one_size() {
    there_and_back(Up::Icon(None));
    there_and_back(Up::Icon(Icon::new(vec![7; icon::BYTES])));
    assert!(Icon::new(vec![0; icon::BYTES - 4]).is_none());
}

#[test]
fn parts_that_do_not_scroll_stay_in_the_window() {
    let laid = |pads: Vec<Pad>| {
        let window = Window { width: 800.0, height: 600.0, scale: 2.0 };
        Up::Laid(Laid { bars: Default::default(), content: (1600, 9000), background: 0, title: String::new(), anchor: None, window, pads })
    };
    let read = |pads| hostile(&laid(pads), |_| {});
    assert!(read(vec![fixed(), sticky()]).is_ok());
    // Over the bars of the window, or beside the page.
    for at in [(0, -1), (1, 0), (0, 1101), (i32::MAX, 0)] {
        assert!(read(vec![Pad { at, ..fixed() }]).is_err(), "{at:?}");
    }
    assert!(read(vec![Pad { size: (0, 10), ..fixed() }]).is_err() && read(vec![Pad { size: (40_000, 1), ..sticky() }]).is_err());
    // Together they are too large.
    let large = Pad { size: (1600, 1200), ..fixed() };
    assert!(read(vec![large.clone(); 13]).is_ok() && read(vec![large; 14]).is_err());
    assert!(matches!(read(vec![fixed(); MAX_PADS + 1]), Ok(Up::Laid(l)) if l.pads.len() == MAX_PADS));
    let mut wild = sticky();
    let m = wild.moves.as_mut().unwrap();
    (m.opacity, m.matrix[4]) = (7.0, 1e30);
    let Ok(Up::Laid(l)) = read(vec![wild]) else { panic!("refused") };
    let m = l.pads[0].moves.as_ref().unwrap();
    assert_eq!((m.opacity, m.matrix[4]), (1.0, 1e8));
}

#[test]
fn impossible_sizes_are_refused() {
    let wide = Up::Laid(Laid { bars: Default::default(), content: (1 << 20, 1), background: 0, title: String::new(), anchor: None, window: Window { width: 1.0, height: 1.0, scale: 1.0 }, pads: Vec::new() });
    let (bytes, _) = frame::encode(0, &wide, 0).expect("fits");
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    assert!(frames.next::<Up>().is_err());
}

#[test]
fn parts_that_cannot_be_are_refused() {
    let part = Sharp { fixed: false, scale: 2.0, at: (0, 0), size: (512, 256) };
    let bad = [
        Sharp { scale: f32::NAN, ..part },
        Sharp { scale: 0.0, ..part },
        Sharp { scale: 1e9, ..part },
        Sharp { at: (-1, 0), ..part },
        Sharp { size: (0, 1), ..part },
        Sharp { size: (513, 1), ..part },
    ];
    for part in bad {
        let (bytes, _) = frame::encode(0, &Down::Sharp(part), 0).expect("fits");
        let mut frames = Frames::default();
        frames.push(&bytes, &mut Vec::new());
        assert!(frames.next::<Down>().is_err(), "{part:?}");
    }
}

/// Reads what a page process could have sent, with bytes changed on the way.
fn hostile(message: &Up, change: impl FnOnce(&mut Vec<u8>)) -> Result<Up, lean_ipc::Fault> {
    let (mut bytes, _) = frame::encode(7, message, 0).expect("fits");
    change(&mut bytes);
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    frames.next::<Up>().map(|m| m.expect("whole").message)
}

#[test]
fn a_link_is_somewhere() {
    let far = hostile(&Up::Link(Some([f32::INFINITY, f32::NAN, -5.0, 1e30])), |_| {});
    // Either refused or cut to places that can be reckoned with.
    if let Ok(got) = far {
        let Up::Link(Some(area)) = got else { panic!("{got:?}") };
        assert!(area.iter().all(|v| v.abs() <= 1e8) && area[2] >= 0.0, "{area:?}");
    }
}

fn post(files: Vec<(u32, u64)>) -> Up {
    Up::Favor(Favor::Post(Post { url: "http://127.0.0.1/".into(), kind: "k".into(), body: vec![1; 10], files, new_tab: false, replace: true, by: 2 }))
}

#[test]
fn favors_and_deeds_arrive_as_sent() {
    let list = List { area: [1.0, 2.0, 3.0, 4.0], fixed: true, options: vec![("a".into(), true), ("b".into(), false)], selected: Some(1) };
    there_and_back(Up::Favor(Favor::List(Some(list))));
    there_and_back(Up::Favor(Favor::List(None)));
    let area = [1.0, 2.0, 3.0, 4.0];
    let marks = Marks { service: Some(lean_ipc::favor::ServiceText { text: "Grüße".into(), field: Some(1), ends: [1,0,1,7] }), fixed: true, caret: Some(area), caret_ink: [1, 2, 3, 4], ink: [5, 6, 7], ring: None, selection: vec![area], found: vec![area; 3], found_now: vec![area], composed: Vec::new(), bars: Vec::new(), players: Vec::new() };
    let bar = ScrollMark { style: lean_ipc::favor::BarStyle { thin: true, sizes: [8, 12], colors: Some([123, 456]), hide_vertical: false, hide_horizontal: true }, area, clip: area, content: 900.0, offset: 12.5, vertical: true, both: false, wide: true, dark: false, fixed: true, held: false, age: 40 };
    let player = PlayerMark { area, fixed: false, playing: true, at: 1.5, duration: 60.0, volume: 0.5 };
    there_and_back(Up::Favor(Favor::Marks(Marks { bars: vec![bar; 2], players: vec![player], ..Marks::default() })));
    there_and_back(Up::Favor(Favor::Marks(marks)));
    there_and_back(Up::Favor(Favor::Found { count: 3, more: true, at: Some(2) }));
    assert!(hostile(&Up::Favor(Favor::Found { count: 3, more: true, at: Some(3) }), |_| {}).is_err());
    there_and_back(Down::Deed(Deed::Find("words".into())));
    there_and_back(Down::Deed(Deed::FindNext { back: true }));
    there_and_back(Down::Deed(Deed::Print { job: 42, keep: false, backgrounds: true, percent: 75 }));
    there_and_back(Down::Deed(Deed::Print { job: 42, keep: true, backgrounds: false, percent: 100 }));
    for language in [None, Some("zh-TW".to_owned())] {
        there_and_back(Up::Favor(Favor::Family { script: *b"Hani", language }));
    }
    // Any four bytes are a script here; what they mean is for the browser to say.
    there_and_back(Up::Favor(Favor::Family { script: [0, 255, 7, 32], language: None }));
    there_and_back(Up::Favor(Favor::Save { url: "data:,a".into(), name: "a".into(), by: 3 }));
    there_and_back(Up::Saved(Saved::Printed { job: 42, name: "out.pdf".into(), length: 10 }));
    there_and_back(Up::Saved(Saved::PrintFailed { job: 42, why: "too large".into() }));
    there_and_back(Up::Saved(Saved::Head { name: "a".into(), mime: "text/plain".into(), length: 1, by: 3 }));
    there_and_back(Up::Saved(Saved::Page {
        url: "blob:http://127.0.0.1/1".into(),
        mime: "text/html".into(),
        length: 1,
        by: 3,
        new_tab: true,
        replace: false,
    }));
    let form = |body: Vec<u8>, at, length| {
        Up::Saved(Saved::Form { post: Post { url: "http://127.0.0.1/".into(), kind: "k".into(), body, files: vec![(0, 1), (at, 2)], new_tab: false, replace: true, by: 2 }, length })
    };
    there_and_back(form(Vec::new(), 3 << 20, 3 << 20));
    assert!(hostile(&form(Vec::new(), 8, 7), |_| {}).is_err(), "a file behind the end");
    assert!(hostile(&form(vec![1], 0, 7), |_| {}).is_err(), "the body comes by itself");
    there_and_back(Up::Saved(Saved::Piece(vec![1])));
    there_and_back(Up::Saved(Saved::Lost { name: "a".into(), by: 3, large: true }));
    assert!(hostile(&Up::Saved(Saved::Piece(Vec::new())), |_| {}).is_err());
    there_and_back(Up::Favor(Favor::Files { ask: 7, multiple: true, folder: false }));
    there_and_back(Up::Favor(Favor::Read { file: 1, start: 2, length: 3 }));
    there_and_back(post(vec![(3, 1), (3, 2), (10, 1)]));
    there_and_back(Down::Deed(Deed::Choose(Some(1))));
    let file = Picked { number: 1, name: "a.txt".into(), size: 5, modified: Some(6) };
    there_and_back(Down::Deed(Deed::Files { ask: 7, files: vec![file.clone(), Picked { modified: None, ..file }] }));
    there_and_back(Down::Bytes(Some(vec![1, 2])));
    there_and_back(Down::Bytes(None));
}

#[test]
fn dialogs_arrive_as_sent() {
    for ask in [Ask::Alert, Ask::Confirm, Ask::Prompt, Ask::Leave] {
        there_and_back(Up::Ask(Question { number: 3, ask, message: "m".into(), default: "d".into(), document: 4 }));
    }
    there_and_back(Down::Answer(Reply { number: 3, accept: true, text: "t".into(), stop: true }));
    let long = Up::Ask(Question { number: 3, ask: Ask::Alert, message: "ä".repeat(50_000), default: String::new(), document: 0 });
    assert!(matches!(hostile(&long, |_| {}), Ok(Up::Ask(q)) if q.message.len() == 16 << 10));
}

#[test]
fn favors_that_cannot_be_are_refused() {
    // The body of the form would be cut backwards, or behind its end.
    assert!(hostile(&post(vec![(3, 1), (2, 1)]), |_| {}).is_err());
    assert!(hostile(&post(vec![(11, 1)]), |_| {}).is_err());
    assert!(hostile(&Up::Favor(Favor::Read { file: 1, start: 0, length: u32::MAX }), |_| {}).is_err());
    // An entry that is not in the list: the last byte but three.
    let list = List { area: [0.0; 4], fixed: false, options: vec![("a".into(), true)], selected: Some(0) };
    let far = hostile(&Up::Favor(Favor::List(Some(list))), |b| {
        let at = b.len() - 4;
        b[at] = 1;
    });
    assert!(far.is_err());
}

#[test]
fn a_long_list_is_cut() {
    let options = vec![("x".repeat(5000), true); 5000];
    let list = List { area: [f32::MAX, f32::NAN, -5.0, 1.0], fixed: false, options, selected: Some(4999) };
    let Ok(Up::Favor(Favor::List(Some(got)))) = hostile(&Up::Favor(Favor::List(Some(list))), |_| {}) else { panic!("no list") };
    assert!(got.options.len() < 5000 && got.options.iter().all(|o| o.0.len() == 1024));
    assert_eq!((got.area, got.selected), ([1e8, 0.0, 0.0, 1.0], None));
}

fn is_refused<M: Message + std::fmt::Debug>(message: &M) -> bool {
    let (bytes, _) = frame::encode(1, message, 0).expect("fits");
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    frames.next::<M>().is_err()
}

#[test]
fn sockets() {
    there_and_back(Up::Socket(SocketAct::Open { url: "ws://a.test/".into(), protocols: vec!["p".into()], document: 0 }));
    there_and_back(Up::Socket(SocketAct::Part { binary: true, last: false, bytes: vec![1] }));
    there_and_back(Up::Socket(SocketAct::Read(9)));
    there_and_back(Up::Socket(SocketAct::Close { code: Some(1000), reason: "r".into() }));
    there_and_back(Up::Socket(SocketAct::Drop));
    there_and_back(Down::Socket(SocketNews::Opened { protocol: "p".into(), extensions: String::new() }));
    there_and_back(Down::Socket(SocketNews::Part { binary: false, last: true, bytes: Vec::new() }));
    there_and_back(Down::Socket(SocketNews::Left(1 << 40)));
    there_and_back(Down::Socket(SocketNews::Failed("no".into())));
    there_and_back(Down::Socket(SocketNews::Closed { code: 1005, reason: String::new() }));
    // One could send these for ever, or too much at once.
    assert!(is_refused(&Up::Socket(SocketAct::Part { binary: true, last: false, bytes: Vec::new() })));
    let bytes = vec![0; MAX_PART + 1];
    assert!(is_refused(&Up::Socket(SocketAct::Part { binary: true, last: true, bytes })));
}

#[test]
fn decoders_and_loudspeakers() {
    there_and_back(Up::Decoder(DecoderAct::Start(2)));
    there_and_back(Up::Decoder(DecoderAct::End));
    there_and_back(Up::Decode(media::Order::Draw(3)));
    there_and_back(Up::Decode(media::Order::Data(vec![1, 2])));
    there_and_back(Down::Decoder(DecoderNews::Started));
    there_and_back(Down::Decoder(DecoderNews::Ended));
    there_and_back(Down::Decoder(DecoderNews::Dismissed));
    for why in [Refusal::Unfit, Refusal::Busy, Refusal::Lost] {
        there_and_back(Down::Decoder(DecoderNews::Refused(why)));
    }
    there_and_back(Down::Decoded(media::News::Size(64, 32)));
    there_and_back(Down::Decoded(media::News::Nothing));
    let open = |rate, volume| Up::Speaker(SpeakerAct::Open { rate, channels: 2, volume, speed: 1.5, keeps_pitch: true });
    there_and_back(open(44_100.0, 0.5));
    there_and_back(Up::Speaker(SpeakerAct::Samples(vec![0; 8])));
    there_and_back(Up::Speaker(SpeakerAct::Volume(1.0)));
    there_and_back(Up::Speaker(SpeakerAct::End));
    there_and_back(Down::Speaker(SpeakerNews::Opened));
    there_and_back(Down::Speaker(SpeakerNews::Played(1 << 33)));
    there_and_back(Down::Speaker(SpeakerNews::Ended));
    assert!(is_refused(&open(f64::NAN, 0.5)) && is_refused(&open(1e9, 0.5)) && is_refused(&open(44_100.0, 7.0)));
    assert_eq!(question(7, 9).map(asked), Some((7, 9)));
    assert_eq!(question(7, 1 << 32), None);
}

#[test]
fn words_about_far_frames() {
    use lean_ipc::act::Tell;
    use lean_ipc::far_frame::{block, Letter, Near, Opened, Place, Screen, State, Word, MAX_FRAMES, MAX_LETTER, MAX_PIXELS};
    use lean_ipc::paper::Sheets;
    use lean_ipc::turn::Turn;
    let window = Window { width: 300.0, height: 150.0, scale: 2.0 };
    let around = vec![
        Near { id: 0, around: None, name: String::new(), origin: Some(Some("http://a.test".into())) },
        Near { id: 1, around: Some(0), name: "one".into(), origin: Some(None) },
        Near { id: 2, around: Some(0), name: "two".into(), origin: None },
    ];
    let opened = Opened {
        document: 1,
        url: "http://b.test/".into(),
        kind: 0,
        charset: None,
        headers: vec![("content-security-policy".into(), "default-src 'self'".into())],
        sandbox: vec!["allow-scripts".into()],
        lent: Lent { fullscreen: Lets { all: true, origins: Vec::new() }, ..Lent::default() },
        referrer: "http://a.test/".into(),
        me: 2,
        depth: 1,
        safe: true,
        around: around.clone(),
        window,
        dark: true,
        less_motion: true,
        images: true,
        hides: true,
    };
    let letter = Letter { from: 2, to: 0, by: 1, origin: String::new(), target: "*".into(), port: Some("0>2.1".into()), text: "\"hi\"".into() };
    let state = State { document: 1, loads: 1, busy: true, scroll: (0.0, 5.0), most: (0.0, 9.0), ..State::default() };
    let sheets = Sheets { job: 42, name: "a.pdf".into(), scale: 1.5, number: 0, last: false, geometry: [612.,792.,36.,36.,540.], slice: (0.0, 600, 1025), places: vec![Place::new(1, [1.0, 2.0, 3.0, 4.0])] };
    for word in [
        Word::Size(window),
        Word::Shown(true),
        Word::EmbedderDark(true),
        Word::Freeze,
        Word::Focus(7, true),
        Word::Take(8),
        Word::Act(1 << 40, Act::Wheel { point: (1.0, 2.0), delta: (0.0, 3.0), mods: 0, notched: true }),
        Word::Wheel(8, (0.0, -3.0), true),
        Word::Kept(9, true),
        Word::Unused(10),
        Word::Around(around),
        Word::Close,
        Word::Claim(2),
        Word::Places(vec![Place { frame: 1, area: [1.0, 2.0, 3.0, 4.0], clip: [1.0, 2.0, 2.0, 0.0], turn: Turn::new([0.0, 1.0, -1.0, 0.0]), fixed: true }]),
        Word::Detail(2.0, false),
        Word::Detail(1.0, true),
        Word::Paper(2, 1.5),
        Word::Relieve(true),
        Word::Sheet(None),
        Word::Sheet(Some((1, 2))),
        Word::Printed(2, 300, 150),
        Word::Sheets(Box::new(sheets.clone())),
        Word::Sheets(Box::new(Sheets { number: 64, last: true, ..sheets.clone() })),
        Word::Open(Box::new(opened)),
        Word::Choose(Some(1)),
        Word::Taken,
        Word::State(state),
        Word::Travel(-2),
        Word::Out(11, false),
        Word::Tell(Tell::KeyDefault),
        Word::List(None),
        Word::Screen(Screen::Ask(1 << 40, 3)),
        Word::Screen(Screen::Granted(1)),
        Word::Screen(Screen::Refused(2)),
        Word::Screen(Screen::Left),
        Word::Picture(300, 150),
        Word::Origin(None),
        Word::Home(Box::default(), true),
        Word::Bytes(vec![1, 2, 3]),
        Word::All(None),
        Word::All(Some("broken off".into())),
        Word::Pixels(vec![0; 8]),
        Word::Letter(Box::new(letter.clone())),
    ] {
        there_and_back(Up::Far(word.clone()));
        there_and_back(Down::Far(word));
    }
    assert!(is_refused(&Up::Far(Word::Picture(0, 1))) && is_refused(&Up::Far(Word::Picture(MAX_PIXELS, 2))));
    let many = Word::Places(vec![Place::new(1, [0.0; 4]); MAX_FRAMES + 1]);
    assert!(matches!(hostile(&Up::Far(many), |_| {}), Ok(Up::Far(Word::Places(all))) if all.len() == MAX_FRAMES));
    // Strips of a sheet, and none that it does not have.
    assert_eq!([sheets.strip(0, 0), sheets.strip(0, 1), sheets.strip(0, 2), sheets.strip(1, 0), sheets.strip(0, u32::MAX)], [Some((600, 1024)), Some((600, 1)), None, None, None]);
    for wrong in [Sheets { scale: 0.0, ..sheets.clone() }, Sheets { slice: (0.0, 1 << 16, 1 << 16), ..sheets.clone() }] {
        assert!(is_refused(&Up::Far(Word::Sheets(Box::new(wrong)))));
    }
    // In a frame at 10,20 that is as large as what is seen of it.
    let inner = Place::new(1, [50.0, -5.0, 100.0, 40.0]).within(&Place::new(2, [10.0, 20.0, 80.0, 30.0]));
    assert_eq!(inner, Place { frame: 1, area: [60.0, 15.0, 100.0, 40.0], clip: [60.0, 20.0, 30.0, 30.0], turn: None, fixed: false });
    // One in a frame that is twice as large on the page.
    let outer = Place::turned(2, [10.0, 20.0, 80.0, 30.0], Turn::new([2.0, 0.0, 0.0, 2.0]));
    assert_eq!(outer.clip, [10.0, 20.0, 160.0, 60.0]);
    let large = Place::new(1, [50.0, 5.0, 100.0, 40.0]).within(&outer);
    assert_eq!((large.area, large.turn, large.clip), ([110.0, 30.0, 100.0, 40.0], outer.turn, [110.0, 30.0, 60.0, 50.0]));
    assert_eq!(inner.within(&Place::new(3, [100.0, 0.0, 200.0, 35.0])).clip, [160.0, 20.0, 30.0, 15.0]);
    assert_eq!(inner.within(&Place::new(3, [0.0, 0.0, 20.0, 20.0])).clip[2..], [0.0, 0.0]);
    let blocks: Vec<_> = (1..4).filter_map(block).collect();
    assert!(blocks.len() == 3 && blocks.windows(2).all(|b| b[0].end == b[1].start) && block(u32::MAX).is_none());
    assert!(letter.fits() && !Letter { text: "a".repeat(MAX_LETTER + 1), ..letter }.fits());
}

#[test]
fn what_is_read_aloud_and_checked_arrives() {
    let selected = lean_ipc::favor::ServiceText { text: "Grüße".into(), field: Some(1), ends: [1, 0, 1, 7] };
    there_and_back(Down::Act(Act::Service(selected, "Hello".into())));
    there_and_back(Down::Act(Act::Touch(1, Touch::Select(5, 0))));
    for act in [Act::Access(true), Act::Touch(9, Touch::Press), Act::Touch(9, Touch::Show), Act::Touch(9, Touch::More), Act::Touch(9, Touch::Less), Act::Enter { node: 9, text: "\u{e4}b\n".into() }, Act::Spell(false), Act::Respell("word".into())] {
        there_and_back(Down::Act(act));
    }
    let paste = |text: String, html: String| Act::Paste { key: Key { code: 0, f: 0, text: "v".into() }, mods: 8, text, html, files: Vec::new() };
    let mut image = paste(String::new(), String::new());
    if let Act::Paste { files, .. } = &mut image { files.push(("image.png".into(), vec![0xff; MAX_PASTE + 1].into())); }
    there_and_back(Down::Act(image));
    there_and_back(Down::Act(paste("a".into(), "<b>a</b>".into())));
    // Both are as long as one may be.
    there_and_back(Down::Act(paste("a".repeat(MAX_PASTE), "b".repeat(MAX_PASTE))));
    let text = Node { id: 2, role: Role::Text, name: "Hello".into(), metrics: vec![[0., 8., 2., 12.]; 5], ..Node::default() };
    let nodes = vec![Node { id: 1, role: Role::Page, ..Node::default() }, text];
    there_and_back(Up::Access(Tree { nodes, focus: Some(2), cut: false }));
    there_and_back(Up::Tell(Tell::Words(Some(Words { text: "a wrd".into(), ..Words::default() }))));
    there_and_back(Up::Tell(Tell::Words(None)));
    there_and_back(Up::Tell(Tell::Copied { text: "a".into(), html: "<b>a</b>".into() }));
    there_and_back(Up::Tell(Tell::Copied { text: "a".repeat(MAX_PASTE), html: "b".repeat(MAX_PASTE) }));
}

#[test]
fn passwords_arrive_and_are_never_printed() {
    let (name, password) = ("me".to_owned(), Secret::new("made up"));
    let fill = Down::Act(Act::Fill { field: 7, name: name.clone(), password: password.clone() });
    let login = Up::Tell(Tell::Login { name, password });
    assert!(fill.is_secret() && login.is_secret() && !Down::Act(Act::Fragment("x".into())).is_secret());
    assert!(!format!("{fill:?} {login:?}").contains("made up"));
    there_and_back(fill.clone());
    there_and_back(login);
    there_and_back(Up::Tell(Tell::LoginField(Some(Field { number: 1, area: [1.0, 2.0, 3.0, 4.0], fixed: true, led: false }))));
    there_and_back(Up::Tell(Tell::LoginField(Some(Field { number: 2, area: [0.0; 4], fixed: false, led: true }))));
    there_and_back(Up::Tell(Tell::LoginField(None)));
    let new = Down::Act(Act::FillNew { field: 8, password: Secret::new("made up") });
    assert!(new.is_secret() && !format!("{new:?}").contains("made up"));
    there_and_back(new);
    let field = Field { number: 3, area: [0.0; 4], fixed: false, led: true };
    let rules = FieldRules { least: Some(8), most: None, rules: "required: digit".into(), pattern: ".{8,}".into() };
    there_and_back(Up::Tell(Tell::NewField(Some(Box::new(NewField { field, sure: true, rules })))));
    there_and_back(Up::Tell(Tell::NewField(None)));
    // The next message in the same buffer is still read.
    let mut both = frame::encode(1, &fill, 0).expect("fits").0;
    both.extend(frame::encode(2, &Down::Act(Act::Fragment("x".into())), 0).expect("fits").0);
    let mut frames = Frames::default();
    frames.push(&both, &mut Vec::new());
    assert_eq!(frames.next::<Down>().expect("right").expect("whole").message, fill);
    assert_eq!(frames.next::<Down>().expect("right").expect("whole").about, 2);
    // One that is too long is refused.
    let long = Up::Tell(Tell::Login { name: String::new(), password: Secret::new(&"x".repeat(MAX_PASSWORD + 1)) });
    if let Ok((bytes, _)) = frame::encode(1, &long, 0) {
        let mut frames = Frames::default();
        frames.push(&bytes, &mut Vec::new());
        assert!(frames.next::<Up>().is_err());
    }
}

fn field(state: State) -> rest::Field {
    rest::Field { index: 3, name: ["input".into(), "text".into(), String::new(), "i".into()], state }
}

#[test]
fn a_page_at_rest() {
    let fields = vec![field(State::Text("t".into())), field(State::Checked(true)), field(State::Chosen(vec![0, 7]))];
    assert!(rest::fits(&fields));
    for order in [rest::Order::Freeze { force: true }, rest::Order::Part, rest::Order::Relieve { critical: false }, rest::Order::Fill(fields.clone())] {
        there_and_back(Down::Rest(order));
    }
    there_and_back(Up::Rest(rest::Reply::Frozen(true)));
    for hold in [None, Some(Hold::Fetching), Some(Hold::Leaving), Some(Hold::Edited), Some(Hold::Playing)] {
        there_and_back(Up::Rest(rest::Reply::Parting { hold, fields: fields.clone() }));
    }
    // An unknown reason, after the head of 16 bytes and the kind of answer.
    let parting = Up::Rest(rest::Reply::Parting { hold: None, fields: Vec::new() });
    assert!(hostile(&parting, |bytes| bytes[17] = 5).is_err());
    // More fields than there are bytes.
    assert!(hostile(&parting, |bytes| bytes[18] = 200).is_err());
}

#[test]
fn what_a_page_keeps_has_a_limit() {
    let long = field(State::Text("x".repeat(rest::MAX_TEXT + 1)));
    assert!(!rest::fits(&[long]));
    assert!(!rest::fits(&vec![field(State::Checked(true)); rest::MAX_FIELDS + 1]));
    // What fits is sent, however much it is.
    let mut most = Vec::new();
    while rest::fits(&most) {
        most.push(field(State::Text("x".repeat(rest::MAX_TEXT))));
    }
    most.pop();
    assert!(!most.is_empty());
    there_and_back(Up::Rest(rest::Reply::Parting { hold: None, fields: most }));
}

#[test]
fn what_documents_keep() {
    let url = || "http://127.0.0.1/".to_owned();
    for keep in [
        Keep::Cookie { document: 2, url: url() },
        Keep::SetCookie { document: 2, url: url(), cookie: "a=1".into() },
        Keep::Area { ear: 1 << 40, document: 2, engine: 3, area: 1, items: true },
        Keep::Change { bytes: vec![1; store::MAX_PIECE], last: false },
        Keep::Shut(1),
        Keep::Sync,
        Keep::Desk { desk: 4, document: 2 },
        Keep::Leave(4),
        Keep::Code { document: 2, key: std::array::from_fn(|i| i as u8) },
        Keep::Made { document: 2, key: [7; 32], bytes: vec![1; store::MAX_PIECE], last: true },
    ] {
        there_and_back(Up::Keep(keep));
    }
    there_and_back(Up::Query(Query { desk: 4, bytes: vec![1; store::MAX_PIECE], last: true }));
    there_and_back(Down::Kept(Kept::No));
    there_and_back(Down::Kept(Kept::Part { bytes: vec![1; store::MAX_PIECE], last: true }));
    there_and_back(Down::Kept(Kept::News { area: 0, lost: true, bytes: Vec::new(), last: true }));
    there_and_back(Down::Note(Note::Stale(u64::MAX)));
    there_and_back(Down::Note(Note::Poll));
    use lean_ipc::cast::{self, Cast, Heard};
    there_and_back(Up::Cast(Cast::Join { channel: 1, document: 2, name: "\u{e4}".into() }));
    there_and_back(Up::Cast(Cast::Locks { channel: u64::MAX, document: 7 }));
    there_and_back(Up::Cast(Cast::Leave(u64::MAX)));
    there_and_back(Up::Cast(Cast::Say { channel: 1, bytes: vec![0; cast::MAX_PIECE], last: false }));
    there_and_back(Down::Cast(Heard { bytes: vec![1], last: true }));
    use lean_ipc::serve::{self, Piece, Serve};
    let piece = |length: usize| Piece { bytes: vec![7; length], last: length < serve::MAX_PIECE };
    for serve in [Serve::Listen(1), Serve::Controller(2), Serve::Gone(3), Serve::Say(4, piece(serve::MAX_PIECE))] {
        there_and_back(Up::Serve(serve));
    }
    there_and_back(Up::Work(piece(9)));
    there_and_back(Down::Work(piece(serve::MAX_PIECE)));
    there_and_back(Down::Serve(piece(0)));
    assert!(is_refused(&Up::Work(piece(serve::MAX_PIECE + 1))));
    assert!(is_refused(&Up::Serve(Serve::Say(1, piece(serve::MAX_PIECE + 1)))));

    let change = Change { ear: 9, area: 1, url: "\"x\"".into(), key: Some("\"k\"".into()), value: None };
    assert_eq!(Change::unpack(&change.pack()), Ok(change.clone()));
    assert!(Change::unpack(&Change { area: 2, ..change.clone() }.pack()).is_err());
    let mut longer = change.pack();
    longer.push(0);
    assert!(Change::unpack(&longer).is_err());
    let cookies = Cookies { number: 3, text: "a=1; b=2".into() };
    assert_eq!(Cookies::unpack(&cookies.pack()), Ok(cookies));

    assert!(is_refused(&Up::Keep(Keep::Area { ear: 1, document: 0, engine: 0, area: 2, items: false })));
    assert!(is_refused(&Up::Cast(Cast::Say { channel: 1, bytes: vec![0; cast::MAX_PIECE + 1], last: true })));
    assert!(is_refused(&Up::Keep(Keep::Change { bytes: vec![0; store::MAX_PIECE + 1], last: true })));
    assert!(is_refused(&Up::Keep(Keep::SetCookie { document: 0, url: url(), cookie: "a".repeat(store::MAX_COOKIE + 1) })));
    assert!(is_refused(&Up::Keep(Keep::Cookie { document: 0, url: "a".repeat(store::MAX_URL + 1) })));
}

#[test]
fn drags() {
    let drag = |step| Drag {
        step,
        point: (1.5, -2.0),
        allowed: COPY | MOVE,
        effect: COPY,
        items: vec![("text/plain".into(), "a".into()), ("x".into(), String::new())],
        kinds: vec!["image/png".into(), String::new()],
    };
    for step in [Step::Over, Step::Leave, Step::Drop, Step::Going, Step::End] {
        let files = vec![Picked { number: 7, name: "a.png".into(), size: 5, modified: Some(1) }];
        there_and_back(Down::Act(Act::Drag { drag: drag(step), mods: 4, files }));
    }
    assert!(drag(Step::Over).hushed().items.iter().all(|i| i.1.is_empty()));
    let start = Start { allowed: 15, items: vec![("text/plain".into(), "a".into())], label: "a".into(), image: Some([1.0, 2.0, 3.0, 4.0]) };
    there_and_back(Up::Tell(Tell::Drag(start)));
    there_and_back(Up::Tell(Tell::Drag(Start::default())));
    there_and_back(Up::Tell(Tell::DragTold { effect: COPY, dropped: true }));
    there_and_back(Up::Tell(Tell::Outside { url: "mailto:a@b.test".into(), by: 3 }));
}

#[test]
fn what_plays() {
    use lean_ipc::stage::{Do, Film, Playing, MAX_HEIGHT, MAX_NAME, MAX_WIDTH, NEXT};
    for d in [
        Do::Play,
        Do::Pause,
        Do::Next,
        Do::Previous,
        Do::Seek(1.5),
        Do::Shown,
        Do::Toggle,
        Do::Picture(1234),
    ] {
        there_and_back(Down::Act(Act::Stage(d)));
    }
    let playing = Playing {
        title: "a".into(),
        artist: "b".into(),
        album: String::new(),
        plays: true,
        at: 1.5,
        long: 60.0,
        actions: NEXT | lean_ipc::stage::VIDEO | lean_ipc::stage::MENU_ONLY,
    };
    there_and_back(Up::Tell(Tell::Playing(Some(playing.clone()))));
    there_and_back(Up::Tell(Tell::Playing(None)));
    assert!(is_refused(&Up::Tell(Tell::Playing(Some(Playing { actions: 16, ..playing.clone() })))));
    assert!(is_refused(&Up::Tell(Tell::Playing(Some(Playing { at: -1.0, ..playing.clone() })))));
    // A long name is cut, not refused.
    assert!(!is_refused(&Up::Tell(Tell::Playing(Some(Playing { title: "a".repeat(MAX_NAME + 9), ..playing })))));
    let film = |width: u32, height: u32, bytes: usize| Up::Tell(Tell::Film(Film { width, height, pixels: vec![7; bytes] }));
    there_and_back(film(2, 3, 24));
    there_and_back(film(MAX_WIDTH, MAX_HEIGHT, (MAX_WIDTH * MAX_HEIGHT * 4) as usize));
    for bad in [film(2, 3, 23), film(0, 3, 0), film(MAX_WIDTH + 1, 1, (MAX_WIDTH as usize + 1) * 4), film(1, MAX_HEIGHT + 1, (MAX_HEIGHT as usize + 1) * 4)] {
        assert!(is_refused(&bad));
    }
}

#[test]
fn address_messages_are_bounded_and_secret() {
    use lean_ipc::address::{Address, Part, LIMIT};
    let mut a = Box::new(Address::default());
    assert!(a.set(Part::Street, "Teststraße 42"));
    assert!(!a.set(Part::City, &"x".repeat(LIMIT + 1)));
    assert!(!a.set(Part::City, "a\nb"));
    let fill = Down::Act(Act::FillAddress(7, a.clone()));
    let sent = Up::Tell(Tell::Address(a));
    assert!(fill.is_secret() && sent.is_secret());
    assert!(!format!("{fill:?} {sent:?}").contains("Teststraße"));
    there_and_back(fill);
    there_and_back(sent);
    there_and_back(Up::Tell(Tell::AddressField(Some(Field { number: 7, area: [1.0; 4], fixed: false, led: true }))));
    there_and_back(Up::Tell(Tell::AddressField(None)));
}
