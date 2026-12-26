//! The messages of the decoders.

mod common;

use common::{bytes, Random};
use lean_ipc::media::{News, Order, MAX_CONFIG, MAX_FRAME, MAX_PACKET, MAX_PAPER, MAX_SHEETS, MAX_WANT};
use lean_ipc::{Fault, Frames, Message};

fn one<M: Message>(data: &[u8]) -> Result<Option<M>, Fault> {
    let mut frames = Frames::default();
    frames.push(data, &mut Vec::new());
    frames.next().map(|e| e.map(|e| e.message))
}

fn orders() -> Vec<Order> {
    vec![
        Order::Picture { width: 3, height: 4, most: 12, length: 5 },
        Order::Sound(1 << 33),
        Order::Bytes(vec![1; MAX_WANT]),
        Order::Seek(7),
        Order::Read(4096),
        Order::Film { sps: vec![vec![1, 2], vec![3]], pps: vec![vec![]], prefix: 4, width: 64, height: 32 },
        Order::Coded { av1: true, config: vec![0x81; 9], width: 64, height: 32 },
        Order::Packets(1, vec![0x12, 0x10]),
        Order::Packet(vec![7; MAX_PACKET]),
        Order::Frame(9),
        Order::Draw(3),
        Order::Forget(3),
        Order::Paper(77),
        Order::Sheet { number: 4, page: [1.5f32.to_bits(), 2f32.to_bits()], corner: [(-3f32).to_bits(), 0], size: [5, 6] },
        Order::Data(vec![1, 2, 3]),
    ]
}

fn news() -> Vec<News> {
    vec![
        News::Nothing,
        News::Done,
        News::Want { at: 5, length: 100 },
        News::Opened { rate: 44_100.0, channels: 2, frames: 88_200 },
        News::Samples(vec![1, 2, 3, 4]),
        News::Samples(vec![]),
        News::Size(64, 32),
        News::Piece(vec![9; 100]),
        News::Sheets { all: 9000, sizes: vec![(595.0, 842.5); MAX_SHEETS] },
        News::Locked,
    ]
}

#[test]
fn there_and_back() {
    for m in orders() {
        assert_eq!(one(&bytes(1, &m)), Ok(Some(m)));
    }
    for m in news() {
        assert_eq!(one(&bytes(1, &m)), Ok(Some(m)));
    }
}

#[test]
fn what_cannot_be_is_refused() {
    for m in [
        News::Opened { rate: f64::NAN, channels: 2, frames: 1 },
        News::Opened { rate: 1e9, channels: 2, frames: 1 },
        News::Opened { rate: 44_100.0, channels: 3, frames: 1 },
        News::Opened { rate: 44_100.0, channels: 1, frames: 0 },
        News::Opened { rate: 44_100.0, channels: 1, frames: u64::MAX },
        News::Want { at: 0, length: 0 },
        News::Want { at: 0, length: MAX_WANT as u32 + 1 },
        News::Piece(vec![]),
        News::Sheets { all: 1, sizes: vec![] },
        News::Sheets { all: 1, sizes: vec![(1.0, 1.0); 2] },
        News::Sheets { all: 1, sizes: vec![(0.0, 1.0)] },
        News::Sheets { all: 1, sizes: vec![(1.0, f32::NAN)] },
        News::Sheets { all: 1, sizes: vec![(1e9, 1.0)] },
    ] {
        assert!(one::<News>(&bytes(1, &m)).is_err(), "{m:?}");
    }
    assert!(one::<Order>(&bytes(1, &Order::Frame(MAX_FRAME as u32 + 1))).is_err());
    assert!(one::<Order>(&bytes(1, &Order::Paper(MAX_PAPER as u32 + 1))).is_err());
    // One byte too many is not even sent, and not taken from someone who sends it.
    assert!(lean_ipc::frame::encode(1, &Order::Packets(0, vec![0; MAX_CONFIG + 1]), 0).is_err());
    let mut long = bytes(1, &Order::Packets(0, vec![0; MAX_CONFIG]));
    assert!(one::<Order>(&long).is_ok());
    let body = long.len() - MAX_CONFIG - 4;
    long[0] += 1;
    long[body] += 1;
    long.push(0);
    assert!(matches!(one::<Order>(&long), Err(Fault::Long(_))), "{:?}", one::<Order>(&long));
    // Damaged ones are a message or a fault.
    let mut random = Random(77);
    for m in news() {
        let good = bytes(1, &m);
        for _ in 0..2000 {
            let mut bad = good.clone();
            let at = random.below(bad.len());
            bad[at] = random.next() as u8;
            let _ = one::<News>(&bad);
        }
    }
}
