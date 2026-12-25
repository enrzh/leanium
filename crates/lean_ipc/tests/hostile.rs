//! Whatever arrives, it is a message or a fault: no panic, and no more memory
//! than was agreed on.

mod common;

use std::fmt::Debug;
use std::fs::File;
use std::os::fd::OwnedFd;

use common::{answers, bytes, from_browser, from_helper, Random, WELCOME};
use lean_ipc::frame::{HEAD, MAX_BODY};
use lean_ipc::scene::{News, Order};
use lean_ipc::wire::{MAX_DEPTH, MAX_MEMORY};
use lean_ipc::{Answer, Envelope, Fault, Frames, FromBrowser, FromHelper, Lane, Message, Reader, Rule, Welcome, Writer};

fn all<M: Message>(data: &[u8]) -> Result<Vec<Envelope<M>>, Fault> {
    let mut frames = Frames::default();
    frames.push(data, &mut Vec::new());
    let mut out = Vec::new();
    while let Some(e) = frames.next()? {
        out.push(e);
    }
    if frames.is_empty() { Ok(out) } else { Err(Fault::Short) }
}

fn there_and_back<M: Message + PartialEq + Debug>(messages: &[M]) {
    let mut together = Vec::new();
    for (i, m) in messages.iter().enumerate() {
        together.extend(bytes(i as u64, m));
    }
    let back = all::<M>(&together).unwrap();
    assert_eq!(back.len(), messages.len());
    for (i, (e, m)) in back.iter().zip(messages).enumerate() {
        assert_eq!((e.about, &e.message), (i as u64, m));
    }
    // In pieces of all sizes.
    for size in [1, 2, 7, 15, 16, 17, 100] {
        let (mut frames, mut count) = (Frames::default(), 0);
        for piece in together.chunks(size) {
            frames.push(piece, &mut Vec::new());
            while let Some(e) = frames.next::<M>().unwrap() {
                assert_eq!(e.message, messages[count]);
                count += 1;
            }
        }
        assert_eq!(count, messages.len());
    }
}

#[test]
fn messages_come_out_as_they_went_in() {
    there_and_back(&from_helper());
    there_and_back(&from_browser());
    there_and_back(&answers());
    there_and_back(&[WELCOME]);
}

fn damage<M: Message>(messages: &[M]) {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    for m in messages {
        let good = bytes(9, m);
        for n in 1..good.len() {
            // Cut off, it is not there yet.
            assert!(matches!(all::<M>(&good[..n]), Err(Fault::Short)));
            // With a head that says so, it is wrong. What is shorter could be
            // right only if a text or list were the last thing.
            if n >= HEAD {
                let mut cut = good[..n].to_vec();
                cut[..4].copy_from_slice(&((n - HEAD) as u32).to_le_bytes());
                assert!(all::<M>(&cut).is_err());
            }
        }
        let mut longer = good.clone();
        longer.push(0);
        let length = (longer.len() - HEAD) as u32;
        longer[..4].copy_from_slice(&length.to_le_bytes());
        assert!(all::<M>(&longer).is_err());
        for bit in 0..good.len() * 8 {
            let mut bad = good.clone();
            bad[bit / 8] ^= 1 << (bit % 8);
            let _ = all::<M>(&bad);
        }
        for _ in 0..2_000 {
            let mut bad = good.clone();
            for _ in 0..=random.below(8) {
                let at = random.below(bad.len());
                bad[at] = [0, 1, 0x7F, 0x80, 0xFF, random.next() as u8][random.below(6)];
            }
            let _ = all::<M>(&bad);
        }
    }
}

#[test]
fn damaged_messages() {
    damage(&from_helper());
    damage(&from_browser());
    damage(&answers());
    damage(&[WELCOME]);
}

#[test]
fn random_bytes() {
    let mut random = Random(1);
    let kinds = [1, 2, 3, 8, 9, 10, 64, 65, 66, 67, 68, 0xFFFF];
    for _ in 0..50_000 {
        let n = random.below(300);
        let mut data: Vec<u8> = (0..n).map(|_| random.next() as u8).collect();
        let _ = all::<FromHelper<News>>(&data);
        // With a proper head, or nearly none would come further.
        if n >= HEAD {
            data[..4].copy_from_slice(&((n - HEAD) as u32).to_le_bytes());
            data[4..6].copy_from_slice(&(kinds[random.below(kinds.len())] as u16).to_le_bytes());
            data[6..8].fill(0);
            // Small numbers are lengths that fit.
            data[HEAD..].iter_mut().for_each(|b| *b = if random.below(3) == 0 { *b } else { 0 });
            let _ = all::<FromHelper<News>>(&data);
            let _ = all::<FromBrowser<Order>>(&data);
            let _ = all::<Answer>(&data);
            let _ = all::<Welcome>(&data);
        }
    }
}

#[test]
fn only_what_may_come_from_there() {
    // An end can send neither what only the other one may, nor a greeting later.
    let stop = bytes(0, &from_browser()[3]);
    assert!(matches!(all::<FromHelper<News>>(&stop), Err(Fault::Kind(8))));
    let ready = bytes(0, &answers()[0]);
    assert!(matches!(all::<FromHelper<News>>(&ready), Err(Fault::Kind(2))));
    assert!(matches!(all::<FromBrowser<Order>>(&bytes(0, &WELCOME)), Err(Fault::Kind(1))));
    // Nothing comes after a fault, however good it is.
    let mut frames = Frames::default();
    frames.push(&stop, &mut Vec::new());
    assert!(frames.next::<FromHelper<News>>().is_err());
    frames.push(&bytes(0, &from_helper()[6]), &mut Vec::new());
    assert!(matches!(frames.next::<FromHelper<News>>(), Err(Fault::Kind(8))));
}

#[test]
fn a_length_alone_decides_nothing() {
    // A head that is too long is refused before its body arrives.
    let mut head = bytes(0, &from_helper()[0])[..HEAD].to_vec();
    head[..4].copy_from_slice(&(MAX_BODY as u32 + 1).to_le_bytes());
    assert!(matches!(all::<FromHelper<News>>(&head), Err(Fault::Long(_))));
    // A list that cannot be there.
    let many = u32::MAX.to_le_bytes();
    assert_eq!(Reader::new(&many).list(usize::MAX, "x", Reader::u8), Err(Fault::Short));
    assert_eq!(Reader::new(&many).list(10, "x", Reader::u8), Err(Fault::Long("x")));
    assert_eq!(Reader::new(&many).bytes(10, "x"), Err(Fault::Long("x")));
    assert_eq!(Reader::new(&many).bytes(usize::MAX, "x"), Err(Fault::Short));
    // One whose entries are far larger than the bytes they come from.
    let n = MAX_MEMORY / 1024 + 1;
    let mut to = Writer::default();
    to.list(&vec![0u8; n], |to, b| to.u8(*b));
    let data = to.finish();
    let big = |from: &mut Reader<'_>| from.u8().map(|b| [b; 1024]);
    assert_eq!(Reader::new(&data).list(n, "big", big).map(|l| l.len()), Err(Fault::Long("big")));
}

#[test]
fn values_that_cannot_be() {
    for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(Reader::new(&v.to_bits().to_le_bytes()).f32().is_err());
        let mut to = Writer::default();
        to.f32(v);
        assert_eq!(Reader::new(&to.finish()).f32(), Ok(0.0));
    }
    assert!(Reader::new(&[2]).bool().is_err());
    assert!(Reader::new(&[1, 0, 0, 0, 0xFF]).text(9, "x").is_err());
    assert_eq!(Reader::new(&[0]).finish(), Err(Fault::Rest));
}

#[test]
fn deep_ones_end() {
    fn read(from: &mut Reader<'_>) -> Result<u32, Fault> {
        from.nested(|from| if from.bool()? { read(from).map(|n| n + 1) } else { Ok(1) })
    }
    let deep = |n: usize| [vec![1; n - 1], vec![0]].concat();
    assert_eq!(read(&mut Reader::new(&deep(MAX_DEPTH as usize))), Ok(MAX_DEPTH));
    assert_eq!(read(&mut Reader::new(&deep(MAX_DEPTH as usize + 1))), Err(Fault::Deep));
    assert_eq!(read(&mut Reader::new(&deep(1 << 20))), Err(Fault::Deep));
}

/// A message that brings an open file.
#[derive(Debug, PartialEq)]
struct Gift;

impl Message for Gift {
    fn kind(&self) -> u16 {
        64
    }
    fn write(&self, to: &mut Writer) {
        to.u8(7);
    }
    fn rule(kind: u16) -> Option<Rule> {
        (kind == 64).then_some(Rule { max: 1, handles: 1, lane: Lane::Urgent })
    }
    fn read(_: u16, from: &mut Reader<'_>) -> Result<Gift, Fault> {
        from.u8().map(|_| Gift)
    }
}

#[test]
fn open_files_only_with_their_message() {
    let file = || -> Vec<OwnedFd> { vec![File::open("/dev/null").unwrap().into()] };
    assert_eq!(lean_ipc::frame::encode(0, &Gift, 0).unwrap_err(), Fault::Handles);
    let gift = lean_ipc::frame::encode(0, &Gift, 1).unwrap().0;
    let mut frames = Frames::default();
    frames.push(&gift[..3], &mut file());
    assert!(frames.next::<Gift>().unwrap().is_none());
    frames.push(&gift[3..], &mut Vec::new());
    assert_eq!(frames.next::<Gift>().unwrap().unwrap().handles.len(), 1);
    assert!(frames.next::<Gift>().unwrap().is_none());
    // One is missing.
    frames.push(&gift, &mut Vec::new());
    assert!(matches!(frames.next::<Gift>(), Err(Fault::Handles)));
    // One too many.
    let mut frames = Frames::default();
    frames.push(&gift, &mut [file(), file()].into_iter().flatten().collect());
    assert!(frames.next::<Gift>().unwrap().is_some());
    assert!(matches!(frames.next::<Gift>(), Err(Fault::Handles)));
    // One with a message that has none.
    let mut frames = Frames::default();
    frames.push(&bytes(0, &WELCOME), &mut file());
    assert!(frames.next::<Welcome>().unwrap().is_some());
    assert!(matches!(frames.next::<Welcome>(), Err(Fault::Handles)));
}
