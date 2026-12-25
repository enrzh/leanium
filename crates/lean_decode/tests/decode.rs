//! With the real program, which cargo builds for this test.
#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lean_decode::audio::Decoder;
use lean_decode::{decode_avif, end_idle};
use lean_ipc::control::{greet, Role, Welcome, PROTOCOL};
use lean_ipc::helper::Helper;
use lean_ipc::media::BUILD;
use lean_ipc::LinkError;

const PROGRAM: &str = env!("CARGO_BIN_EXE_leanium-decode");
const RED_BLUE: &[u8] = include_bytes!("../../lean_paint/tests/data/red-blue.avif");

/// `end_idle` is for all processes of this one.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Mono, 8000 Hz; the samples count up.
fn wav(frames: u16) -> Vec<u8> {
    let data = u32::from(frames) * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(8000u32.to_le_bytes());
    out.extend(16000u32.to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.extend((0..frames).flat_map(u16::to_le_bytes));
    out
}

fn end(process: u32) {
    assert!(Command::new("/bin/kill").args(["-9", &process.to_string()]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(200));
}

#[test]
fn a_picture() {
    let _alone = alone();
    // The second one gets the process of the first.
    for _ in 0..2 {
        let p = decode_avif(RED_BLUE, 33, 17, 33 * 17 * 4).expect("decodes");
        assert_eq!(p.len(), 33 * 17 * 4);
        assert!(p[0] > 250 && p[2] < 5 && p[3] == 255, "{:?}", &p[..4]);
    }
    assert!(decode_avif(b"no picture at all", 4, 4, 1 << 20).is_none());
    assert!(decode_avif(RED_BLUE, 0, 17, 1 << 20).is_none());
    // Larger than allowed.
    assert!(decode_avif(RED_BLUE, 4, 4, 16).is_none());
    end_idle();
    assert!(decode_avif(RED_BLUE, 33, 17, 1 << 20).is_some());
}

#[test]
fn a_sound_goes_on_in_a_new_process() {
    let _alone = alone();
    let mut sound = Decoder::open(Arc::new(wav(30_000))).expect("opens");
    assert_eq!((sound.rate(), sound.channels(), sound.frames()), (8000.0, 1, 30_000));
    let mut some = [0; 100];
    assert_eq!(sound.read(&mut some), 100);
    assert_eq!((some[0], some[99]), (0, 99));
    let first = sound.process().unwrap();
    end_idle();
    assert_eq!(sound.process(), None);
    assert_eq!(sound.read(&mut some), 100);
    assert_eq!((some[0], some[99]), (100, 199));
    assert_ne!(sound.process(), Some(first));
    assert!(sound.seek(29_950));
    assert_eq!(sound.read(&mut some), 50);
    assert_eq!(some[49], 29_999);
    assert_eq!(sound.read(&mut some), 0);
}

#[test]
fn a_crash_costs_one_medium() {
    let _alone = alone();
    let open = || Decoder::open(Arc::new(wav(1000))).expect("opens");
    let (mut lost, mut other) = (open(), open());
    assert_ne!(lost.process(), other.process());
    end(lost.process().unwrap());
    let mut some = [0; 100];
    assert_eq!(lost.read(&mut some), 0);
    assert!(!lost.seek(0));
    assert_eq!(lost.process(), None);
    assert_eq!(other.read(&mut some), 100);
    assert!(decode_avif(RED_BLUE, 33, 17, 1 << 20).is_some());
}

#[test]
fn rubbish_gives_nothing() {
    let _alone = alone();
    assert!(Decoder::open(Arc::new(b"OggS and so on".to_vec())).is_none());
    assert!(Decoder::open(Arc::new(b"\0\0\0\x20ftypM4A and so on, but no file".to_vec())).is_none());
    assert!(lean_decode::video::Decoder::open(&[&[0x67, 1, 2]], &[&[0x68]], 4, 64, 32).is_none());
}

/// What does not come from this build, or is to be a page, does not begin; what
/// says that it is ready has tried its fence.
#[test]
fn it_only_begins_as_it_should() {
    let _alone = alone();
    let patience = Duration::from_secs(10);
    for (what, build, role, good) in [
        ("sound", BUILD, Role::Media, true),
        ("film", BUILD, Role::Media, true),
        ("pictures", BUILD, Role::Media, true),
        ("sound", BUILD + 1, Role::Media, false),
        ("sound", BUILD, Role::Page, false),
        ("anything", BUILD, Role::Media, false),
    ] {
        let (_helper, socket) = Helper::start(Path::new(PROGRAM), &[what], None).unwrap();
        let (port, mut from) = lean_ipc::connect(socket, patience).unwrap();
        let said = greet(&port, &mut from, &Welcome { protocol: PROTOCOL, build, role, instance: 1 }, patience);
        assert_eq!(said.is_ok(), good, "{what}: {said:?}");
        assert!(!matches!(said, Err(LinkError::Late)));
    }
}
