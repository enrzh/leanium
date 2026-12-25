//! The messages of a page as still pictures.

use lean_ipc::favor::{Ask, Deed, Favor, List, Marks, Picked, Post, Question, Reply, Saved};
use lean_ipc::still::{Down, Laid, Open, Up, Window};
use lean_ipc::want::{Got, Meta, Want};
use lean_ipc::{frame, Frames, Message};

fn there_and_back<M: Message + PartialEq + std::fmt::Debug + Clone>(message: M) {
    let (bytes, _) = frame::encode(7, &message, 0).expect("fits");
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    let got = frames.next::<M>().expect("right").expect("whole");
    assert_eq!((got.about, got.message), (7, message));
}

#[test]
fn messages_arrive_as_sent() {
    let window = Window { width: 800.0, height: 600.0, scale: 2.0 };
    there_and_back(Down::Open(Open {
        url: "http://127.0.0.1/".into(),
        kind: 0,
        charset: Some("utf-8".into()),
        headers: vec![("content-security-policy".into(), "default-src 'none'".into())],
        sandbox: vec!["allow-scripts".into(), String::new()],
        window,
        dark: false,
        images: true,
        length: 3,
    }));
    there_and_back(Down::Data(vec![1, 2, 3]));
    there_and_back(Down::Row(9));
    there_and_back(Down::Resize(window));
    there_and_back(Up::Laid(Laid { content: (1600, 9000), background: 0xffffff, title: "t".into(), window }));
    let headers = vec![("accept".to_owned(), "*/*".to_owned())];
    there_and_back(Up::Want(Want { url: "http://127.0.0.1/a".into(), headers: headers.clone(), body: vec![1], ..Want::default() }));
    there_and_back(Up::Meta(Meta::Policy("img-src 'none'".into())));
    there_and_back(Up::Meta(Meta::Referrer("no-referrer".into())));
    there_and_back(Down::Got(Got { status: 200, headers, charset: Some("utf-8".into()), length: 1, ..Got::default() }));
    there_and_back(Down::Piece(vec![7]));
    there_and_back(Down::Refused("no".into()));
}

#[test]
fn impossible_sizes_are_refused() {
    let wide = Up::Laid(Laid { content: (1 << 20, 1), background: 0, title: String::new(), window: Window { width: 1.0, height: 1.0, scale: 1.0 } });
    let (bytes, _) = frame::encode(0, &wide, 0).expect("fits");
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    assert!(frames.next::<Up>().is_err());
}

/// Reads what a page process could have sent, with bytes changed on the way.
fn hostile(message: &Up, change: impl FnOnce(&mut Vec<u8>)) -> Result<Up, lean_ipc::Fault> {
    let (mut bytes, _) = frame::encode(7, message, 0).expect("fits");
    change(&mut bytes);
    let mut frames = Frames::default();
    frames.push(&bytes, &mut Vec::new());
    frames.next::<Up>().map(|m| m.expect("whole").message)
}

fn post(files: Vec<(u32, u64)>) -> Up {
    Up::Favor(Favor::Post(Post { url: "http://127.0.0.1/".into(), kind: "k".into(), body: vec![1; 10], files, new_tab: false, replace: true }))
}

#[test]
fn favors_and_deeds_arrive_as_sent() {
    let list = List { area: [1.0, 2.0, 3.0, 4.0], fixed: true, options: vec![("a".into(), true), ("b".into(), false)], selected: Some(1) };
    there_and_back(Up::Favor(Favor::List(Some(list))));
    there_and_back(Up::Favor(Favor::List(None)));
    let area = [1.0, 2.0, 3.0, 4.0];
    let marks = Marks { fixed: true, caret: Some(area), caret_ink: [1, 2, 3, 4], ink: [5, 6, 7], ring: None, selection: vec![area], found: vec![area; 3], found_now: vec![area], composed: Vec::new() };
    there_and_back(Up::Favor(Favor::Marks(marks)));
    there_and_back(Up::Favor(Favor::Found { count: 3, more: true, at: Some(2) }));
    assert!(hostile(&Up::Favor(Favor::Found { count: 3, more: true, at: Some(3) }), |_| {}).is_err());
    there_and_back(Down::Deed(Deed::Find("words".into())));
    there_and_back(Down::Deed(Deed::FindNext { back: true }));
    there_and_back(Down::Deed(Deed::Print));
    there_and_back(Up::Favor(Favor::Save { url: "data:,a".into(), name: "a".into() }));
    there_and_back(Up::Saved(Saved::Head { name: "a".into(), mime: "text/plain".into(), length: 1 }));
    there_and_back(Up::Saved(Saved::Piece(vec![1])));
    assert!(hostile(&Up::Saved(Saved::Piece(Vec::new())), |_| {}).is_err());
    there_and_back(Up::Favor(Favor::Files { ask: 7, multiple: true }));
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
        there_and_back(Up::Ask(Question { number: 3, ask, message: "m".into(), default: "d".into() }));
    }
    there_and_back(Down::Answer(Reply { number: 3, accept: true, text: "t".into(), stop: true }));
    let long = Up::Ask(Question { number: 3, ask: Ask::Alert, message: "ä".repeat(50_000), default: String::new() });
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
