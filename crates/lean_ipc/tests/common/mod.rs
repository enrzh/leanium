//! Messages to try things with.
#![allow(dead_code)]

use lean_ipc::scene::{Change, Geometry, Head, Layer, Moving, News, Order, Part, Pixels, PxRect, Row, Stick};
use lean_ipc::{Answer, Control, FromBrowser, FromHelper, Message, Role, Welcome, PROTOCOL};

#[cfg(unix)]
use std::os::fd::OwnedFd as OwnedHandle;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle;

/// A real open file for testing frame ownership without a socket.
pub fn null_file() -> OwnedHandle {
    std::fs::File::open(if cfg!(windows) { "NUL" } else { "/dev/null" }).unwrap().into()
}

/// Numbers that look random and are the same each time.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

pub const WELCOME: Welcome = Welcome { protocol: PROTOCOL, build: 77, role: Role::Page, instance: 5 };

pub fn change(revision: u64) -> Change {
    let stick = Stick { at: 1.0, size: 20.0, start: Some(0.0), end: None, hold: (0.0, 900.0) };
    Change {
        revision,
        layout: 3,
        geometry: Geometry { content: (600, 1000), scale: 2.0, shift: 100 },
        rows: vec![
            Row { row: 0, looks: vec![1, 2, 3], before: vec![], fresh: true },
            Row { row: 1, looks: vec![4, 5, 6], before: vec![7, 8, 9], fresh: false },
        ],
        gone: vec![3],
        layers: Some(vec![Layer { rect: PxRect { x: -5, y: 0, width: 600, height: 80 }, look: 10, before: Some(1) }]),
        moving: Some(vec![Moving {
            id: 1,
            look: 11,
            area: [0.0, 1.5, 100.0, 50.0],
            matrix: [1.0, 0.0, 0.0, 1.0, 3.0, 4.0],
            stick: Some([stick, stick]),
            opacity: 0.5,
            clip: Some([0.0, 0.0, 10.0, 10.0]),
            fixed: false,
        }]),
    }
}

pub fn from_helper() -> Vec<FromHelper<News>> {
    let bare = Change { rows: vec![], gone: vec![], layers: None, moving: None, ..change(1) };
    let own = [
        News::Change(change(1)),
        News::Change(bare),
        News::Head(Head { size: (256, 10), pixels: Pixels::Solid([1, 2, 3, 4]) }),
        News::Head(Head { size: (256, 10), pixels: Pixels::Plain }),
        News::Head(Head { size: (256, 10), pixels: Pixels::Layered }),
        News::Head(Head { size: (256, 10), pixels: Pixels::Lz4(9) }),
        News::Piece(vec![1, 2, 3]),
        News::Nothing,
        News::Same,
    ];
    let shared = [Control::Grant(5), Control::Cancel].map(FromHelper::Control);
    own.into_iter().map(FromHelper::Own).chain(shared).collect()
}

pub fn from_browser() -> Vec<FromBrowser<Order>> {
    let region = PxRect { x: -1, y: -1, width: 10, height: 20 };
    let parts = [
        Part::Tile { look: 1, column: 2, row: 3 },
        Part::Layer { look: 4 },
        Part::Moving { id: 1, look: 11, scale: 1.5, region },
    ];
    let own = parts.map(|part| FromBrowser::Own(Order::Paint { part, pack: true }));
    let shared = [Control::Stop, Control::Grant(u64::MAX), Control::Cancel].map(FromBrowser::Control);
    own.into_iter().chain(shared).collect()
}

pub fn answers() -> Vec<Answer> {
    vec![Answer::Ready { protocol: 1, build: 2 }, Answer::Refused("no fence".into())]
}

/// The bytes of a message without open files.
pub fn bytes<M: Message>(about: u64, message: &M) -> Vec<u8> {
    lean_ipc::frame::encode(about, message, 0).unwrap().0
}
