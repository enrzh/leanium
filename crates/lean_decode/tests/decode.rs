//! With the real program, which cargo builds for this test.
#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lean_decode::audio::Decoder;
use lean_decode::{aac, decode_avif, end_idle, memory, Denied};
use lean_ipc::control::{greet, Role, Welcome, PROTOCOL};
use lean_ipc::helper::Helper;
use lean_ipc::media::BUILD;
use lean_ipc::LinkError;
use lean_sys::audio::Source;
use lean_sys::video::{decodes, Codec, Coding};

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
    // The second one gets the process of the first, which is of the same site.
    for _ in 0..2 {
        let p = decode_avif(RED_BLUE, 33, 17, 33 * 17 * 4, Some("a.test")).expect("decodes");
        assert_eq!(p.len(), 33 * 17 * 4);
        assert!(p[0] > 250 && p[2] < 5 && p[3] == 255, "{:?}", &p[..4]);
    }
    assert!(decode_avif(b"no picture at all", 4, 4, 1 << 20, Some("a.test")).is_none());
    assert!(decode_avif(RED_BLUE, 0, 17, 1 << 20, Some("a.test")).is_none());
    // Larger than allowed.
    assert!(decode_avif(RED_BLUE, 4, 4, 16, Some("a.test")).is_none());
    end_idle();
    assert!(decode_avif(RED_BLUE, 33, 17, 1 << 20, Some("a.test")).is_some());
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
    sound.rest();
    assert_eq!((sound.process(), sound.is_lost()), (None, false));
    assert_eq!(sound.read(&mut some), 100);
    assert_eq!((some[0], some[99]), (200, 299));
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
    assert!(!lost.is_lost());
    assert_eq!(lost.read(&mut some), 0);
    assert!(lost.is_lost() && !other.is_lost());
    assert!(!lost.seek(0));
    assert_eq!(lost.process(), None);
    assert_eq!(other.read(&mut some), 100);
    assert!(decode_avif(RED_BLUE, 33, 17, 1 << 20, Some("a.test")).is_some());
}

/// Only a process that has a site waits for another picture. Two sites never
/// share one, so the second one adds a process.
#[test]
fn sites_do_not_share_processes() {
    let _alone = alone();
    let picture = |site| assert!(decode_avif(RED_BLUE, 33, 17, 1 << 20, site).is_some());
    end_idle();
    picture(None);
    assert_eq!(memory(), 0);
    picture(Some("a.test"));
    let one = memory();
    assert!(one > 0);
    picture(Some("a.test"));
    assert!(memory() < one * 3 / 2, "{one} {}", memory());
    picture(Some("a.test|b.test"));
    assert!(memory() > one * 3 / 2, "{one} {}", memory());
    // That of another page is not counted here.
    let _job = lean_sys::Job::begin(7);
    assert_eq!(memory(), 0);
    end_idle();
}

#[test]
fn packets_and_their_loss() {
    let _alone = alone();
    let config = lean_sys::aac::Config::parse(&[0x12, 0x10]).unwrap();
    let mut sound = aac::Decoder::open(&config).expect("opens");
    let mut out = Vec::new();
    // Damage is silence of the right length, and no harm.
    assert!(!sound.decode(&[], &mut out));
    for i in 0..32u8 {
        sound.decode(&vec![i.wrapping_mul(37); 1 + usize::from(i)], &mut out);
    }
    assert!(!sound.is_lost());
    assert_eq!(out.len(), 33 * 2048);
    assert!(!sound.decode(&vec![0; lean_sys::aac::MAX_PACKET + 1], &mut out));
    end(sound.process().unwrap());
    assert!(!sound.decode(&[1], &mut out));
    assert!(sound.is_lost());
    assert_eq!(out.len(), 35 * 2048);
}

/// Packets of Opus have the length that they say, and one of Vorbis has none
/// before it is decoded.
#[test]
fn packets_of_opus() {
    let _alone = alone();
    let head = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
    let config = lean_sys::aac::Config::of(lean_sys::aac::Codec::Opus, head).unwrap();
    let mut sound = aac::Decoder::open(&config).expect("opens");
    let mut out = Vec::new();
    // 20 ms and 2.5 ms of nothing, as an encoder writes it.
    assert!(sound.decode(&[0xfc, 0xff, 0xfe], &mut out));
    assert_eq!(out.len(), 2 * 960);
    assert!(sound.decode(&[0xe4, 0xff, 0xfe], &mut out));
    assert_eq!(out.len(), 2 * (960 + 120));
    assert!(!sound.is_lost() && out.iter().all(|s| s.unsigned_abs() < 9));
}

/// The system takes no VP9 picture that is this small. The film is lost then,
/// and nothing else is.
#[test]
fn a_film_that_the_system_refuses() {
    let _alone = alone();
    if !decodes(Codec::Vp9) {
        return;
    }
    let mut film = lean_decode::video::Decoder::open(&Coding::Vp9, 64, 64).expect("opens");
    assert!(film.decode(&[0x86]).is_none() && !film.is_lost());
    assert!(film.decode(&[0x82, 0x49, 0x83, 0x42, 0, 0, 0xf0, 0, 0xf0, 0]).is_none());
    assert!(film.is_lost());
}

/// VP8 is decoded by our own code, in the same process behind the same fence.
#[test]
fn a_film_that_the_system_does_not_know() {
    let _alone = alone();
    let file: &[u8] = include_bytes!("data/moves.ivf");
    let mut film = lean_decode::video::Decoder::open(&Coding::Vp8, 50, 38).expect("opens");
    let mut rest = &file[32..];
    let mut shown = 0;
    while let Some((head, after)) = rest.split_first_chunk::<12>() {
        let (frame, after) = after.split_at(u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize);
        rest = after;
        if let Some(picture) = film.decode(frame) {
            let (width, height, pixels) = picture.rgba().expect("has pixels");
            assert_eq!((width, height, pixels.len()), (50, 38, 50 * 38 * 4));
            shown += 1;
        }
    }
    assert_eq!(shown, 40);
    assert!(film.decode(b"rubbish").is_none() && !film.is_lost());
}

#[test]
fn rubbish_gives_nothing() {
    let _alone = alone();
    assert!(Decoder::open(Arc::new(b"OggS and so on".to_vec())).is_err());
    assert!(Decoder::open(Arc::new(b"\0\0\0\x20ftypM4A and so on, but no file".to_vec())).is_err());
    assert!(lean_decode::video::Decoder::open(&Coding::Avc { length: 4, sps: vec![vec![0x67, 1, 2]], pps: vec![vec![0x68]] }, 64, 32).is_none());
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
        ("papers", BUILD, Role::Media, true),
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

/// A page with many media gets no more after its share. Another one does, and so
/// does the first when some of its own are gone.
#[test]
fn a_page_has_a_share_of_the_processes() {
    let _alone = alone();
    let config = lean_sys::aac::Config::parse(&[0x12, 0x10]).unwrap();
    let mut held = Vec::new();
    {
        let _job = lean_sys::Job::begin(50);
        while let Some(sound) = aac::Decoder::open(&config) {
            held.push(sound);
            assert!(held.len() <= 20);
        }
        assert_eq!(held.len(), 20);
        assert_eq!(Decoder::open(Arc::new(wav(100))).err(), Some(Denied::Busy));
        // Pictures have seats of their own.
        assert!(decode_avif(RED_BLUE, 33, 17, 1 << 20, Some("a.test")).is_some());
    }
    {
        let _job = lean_sys::Job::begin(51);
        assert!(aac::Decoder::open(&config).is_some());
    }
    let _job = lean_sys::Job::begin(50);
    drop(held.pop());
    assert!(aac::Decoder::open(&config).is_some());
    drop(held);
    end_idle();
    assert_eq!(memory(), 0);
}

/// A file during whose opening the process is killed.
struct Deadly(Vec<u8>, std::sync::atomic::AtomicUsize);

impl Source for Deadly {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, at: u64, into: &mut [u8]) -> usize {
        // The first time is before there is a process.
        if self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1 {
            let own = std::process::id().to_string();
            let killed = Command::new("/usr/bin/pkill").args(["-9", "-P", &own, "-f", "leanium-decode sound"]).status().unwrap();
            assert!(killed.success());
        }
        self.0.read_at(at, into)
    }
}

/// A crash is told apart from a file that has no sound.
#[test]
fn a_crash_while_opening_is_told() {
    let _alone = alone();
    end_idle();
    assert_eq!(Decoder::open(Arc::new(Deadly(wav(1000), Default::default()))).err(), Some(Denied::Lost));
    assert_eq!(Decoder::open(Arc::new(b"OggS and so on".to_vec())).err(), Some(Denied::Unfit));
}

#[test]
fn avc3_follows_in_band_parameter_sets() {
    let _alone = alone();
    let coding = Coding::Avc {
        length: 4,
        sps: vec![],
        pps: vec![],
    };
    let mut film = lean_decode::video::Decoder::open(&coding, 64, 32).unwrap();
    // Move the SPS and PPS from each avcC ahead of its first IDR. Main to High.
    let main = include_bytes!("../../lean_shell/tests/data/red-frag.mp4");
    let high = include_bytes!("../../lean_shell/tests/data/red.mp4");
    for (sps, pps, idr) in [
        (&main[519..542], &main[545..550], &main[1638..1669]),
        (&high[559..583], &high[586..592], &high[2216..2248]),
    ] {
        let mut frame = Vec::new();
        for nal in [sps, pps, idr] {
            frame.extend((nal.len() as u32).to_be_bytes());
            frame.extend_from_slice(nal);
        }
        let picture = film.decode(&frame).expect("key picture");
        let (w, h, _) = picture.rgba().unwrap();
        assert_eq!((w, h), (64, 32));
    }
}

#[test]
fn packets_of_mp3() {
    let _alone = alone();
    let mut packet = vec![255, 251, 144, 0];
    let (config, size) = lean_sys::aac::Config::mp3(&packet).unwrap();
    packet.resize(size, 0);
    let mut decoder = aac::Decoder::open(&config).unwrap();
    let mut out = Vec::new();
    for _ in 0..4 {
        assert!(decoder.decode(&packet, &mut out));
    }
    assert_eq!(out.len(), 4 * 1152 * 2);
}

/// One mono constant subframe, 4096 samples of value 256, in both containers.
/// Mapping header, Vorbis comment and frame each have their own Ogg page.
#[test]
fn native_and_ogg_flac_use_the_sound_fence() {
    let _alone = alone();
    let ogg: &[u8] = &[
        79, 103, 103, 83, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0,
        0, 0, 0, 0, 0, 0, 0, 150, 212, 240, 1, 51, 127, 70, 76, 65,
        67, 1, 0, 0, 1, 102, 76, 97, 67, 0, 0, 0, 34, 16, 0, 16,
        0, 0, 0, 0, 0, 0, 0, 10, 196, 64, 240, 0, 0, 16, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 79,
        103, 103, 83, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0,
        0, 1, 0, 0, 0, 96, 209, 246, 1, 1, 12, 132, 0, 0, 8, 0,
        0, 0, 0, 0, 0, 0, 0, 79, 103, 103, 83, 0, 4, 0, 16, 0,
        0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 189, 96, 11,
        223, 1, 11, 255, 248, 201, 8, 0, 149, 0, 1, 0, 167, 190,
    ];
    let native = [&ogg[37..79], &ogg[107..119], &ogg[147..]].concat();
    for file in [native, ogg.to_vec()] {
        let mut sound = Decoder::open(Arc::new(file)).expect("opens FLAC");
        assert!(sound.process().is_some());
        assert_eq!((sound.rate(), sound.channels(), sound.frames()), (44100.0, 1, 4096));
        let mut samples = [0; 128];
        assert_eq!(sound.read(&mut samples), samples.len());
        assert!(samples.iter().all(|&v| v == 256));
    }
}
