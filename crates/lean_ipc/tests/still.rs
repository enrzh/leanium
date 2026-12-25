//! The messages of a page as still pictures.

use lean_ipc::devices::{asked, question, DecoderAct, DecoderNews, SpeakerAct, SpeakerNews};
use lean_ipc::frame_want::{Framed, Shown, MAX_SANDBOXES, UNKNOWN};
use lean_ipc::media;
use lean_ipc::socket::{SocketAct, SocketNews, MAX_PART};
use lean_ipc::still::{Down, Laid, Open, Up, Window};
use lean_ipc::want::{Got, Want};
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
    there_and_back(Down::Got(Got { status: 200, headers, charset: Some("utf-8".into()), length: 1, ..Got::default() }));
    // The document of a frame.
    let frame = Framed { sandbox: vec!["allow-scripts".into(), String::new()], led_by: UNKNOWN, form: true };
    there_and_back(Up::Want(Want { document: 2, frame: Some(frame), ..Want::default() }));
    there_and_back(Down::Got(Got { shown: Some(Shown { document: 3, kind: 2, referrer: "http://a.test/".into() }), ..Got::default() }));
    let much = Framed { sandbox: vec![String::new(); MAX_SANDBOXES + 1], ..Framed::default() };
    assert!(is_refused(&Up::Want(Want { frame: Some(much), ..Want::default() })));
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
