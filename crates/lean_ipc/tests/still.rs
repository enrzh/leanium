//! The messages of a page as still pictures.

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
