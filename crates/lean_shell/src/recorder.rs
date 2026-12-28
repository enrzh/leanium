//! One worker per recording. Capture callbacks never wait for the encoders,
//! and a suspended page cannot leave an unbounded queue of Blobs.
mod container;

use crate::tracks::{self, Sink, Track, Tracks};
use lean_js::{RecordCommand, RecordEar, RecordEvent, Recorder, Recording};
use lean_sys::{
    aac::OpusEncoder,
    capture::Picture,
    encode::{Coded, Encoder},
};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender},
    Arc, OnceLock,
};
use std::time::{Duration, Instant};

const MAX_BYTES: usize = 32 << 20;

pub(crate) fn codecs() -> u32 {
    static CODECS: OnceLock<u32> = OnceLock::new();
    *CODECS.get_or_init(|| {
        let opus = OpusEncoder::open().is_some();
        let aac = OpusEncoder::aac().is_some();
        let video = Encoder::open(640, 480, 1_000_000, Box::new(|_| {})).is_some();
        u32::from(opus) | u32::from(aac) << 1 | u32::from(video) << 2
    })
}

enum Input {
    Sound(Arc<[f32]>),
    Picture(Arc<Picture>),
    Control(RecordCommand),
}

struct Incoming {
    send: SyncSender<(Instant, Input)>,
    failed: AtomicBool,
    pictures: AtomicUsize,
}

impl Incoming {
    fn put(&self, input: Input) {
        if self.send.try_send((Instant::now(), input)).is_err() {
            self.failed.store(true, Ordering::Release);
        }
    }
}

impl Sink for Incoming {
    fn sound(&self, _: u64, samples: &Arc<[f32]>) {
        if samples.len() > 48000 {
            self.failed.store(true, Ordering::Release);
        } else {
            self.put(Input::Sound(samples.clone()));
        }
    }
    fn picture(&self, _: u64, picture: &Arc<Picture>) {
        // Drop frames under pressure, leaving room for sound and commands.
        if self.pictures.fetch_add(1, Ordering::Relaxed) >= 2 {
            self.pictures.fetch_sub(1, Ordering::Relaxed);
        } else {
            self.put(Input::Picture(picture.clone()));
        }
    }
}

struct Handle {
    key: u64,
    tracks: Vec<Arc<Track>>,
    input: Arc<Incoming>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        for track in &self.tracks {
            track.detach(self.key);
        }
    }
}

pub(crate) fn start(tracks: &Tracks, options: Recording, ear: RecordEar) -> Option<Recorder> {
    let mut sources = Vec::new();
    for (id, sound) in [(options.audio, true), (options.video, false)] {
        if id != 0 {
            sources.push(
                tracks
                    .get(id)
                    .filter(|t| t.is_sound == sound && !t.is_over())?,
            );
        }
    }
    if sources.is_empty() || options.webm && options.video != 0 {
        return None;
    }
    let (send, recv) = sync_channel(128);
    let input = Arc::new(Incoming {
        send,
        failed: AtomicBool::new(false),
        pictures: AtomicUsize::new(0),
    });
    let cancelled = Arc::<AtomicBool>::default();
    let handle = Handle {
        key: tracks::number(),
        tracks: sources,
        input: input.clone(),
        cancelled: cancelled.clone(),
    };
    let begin = Instant::now();
    for track in &handle.tracks {
        track.attach(handle.key, input.clone());
    }
    let work = move || {
        let mut writer = Writer::new(options);
        let failure = writer.run(begin, &input, &recv, &cancelled, &ear).err();
        if !cancelled.load(Ordering::Acquire) {
            let bytes = if writer.ready {
                writer.bytes
            } else {
                Vec::new()
            };
            ear(RecordEvent::End(writer.timecode, bytes, failure));
        }
    };
    std::thread::Builder::new()
        .name("recorder".into())
        .spawn(lean_sys::same_job(work))
        .ok()?;
    // Keep the entire guard alive until the page receives End or goes away.
    Some(Box::new(move |command| handle.command(command)))
}

impl Handle {
    fn command(&self, command: RecordCommand) {
        self.input.put(Input::Control(command));
    }
}

type Result<T = ()> = std::result::Result<T, &'static str>;
const FAILED: &str = "UnknownError";

struct Video {
    size: (u32, u32),
    encoder: Encoder,
    frames: Receiver<Coded>,
    last_key: u64,
    next: u64,
    pending: Option<Coded>,
}

struct Writer {
    options: Recording,
    audio: Option<OpusEncoder>,
    samples: Vec<f32>,
    sound_at: u64,
    submitted: u64,
    video: Option<Video>,
    seq: u32,
    ready: bool,
    bytes: Vec<u8>,
    timecode: f64,
}

impl Writer {
    fn new(options: Recording) -> Self {
        Self {
            options,
            audio: None,
            samples: Vec::new(),
            sound_at: 0,
            submitted: 0,
            video: None,
            seq: 0,
            ready: options.video == 0,
            bytes: Vec::new(),
            timecode: 0.,
        }
    }

    fn flush(&mut self, ear: &RecordEar, at: Duration) -> Result {
        self.write_frame(ticks(at));
        let bytes = if self.ready {
            std::mem::take(&mut self.bytes)
        } else {
            Vec::new()
        };
        if !ear(RecordEvent::Data(self.timecode, bytes)) {
            return Err(FAILED);
        }
        self.timecode = at.as_secs_f64() * 1000.;
        Ok(())
    }

    fn run(
        &mut self,
        mut origin: Instant,
        input: &Incoming,
        recv: &Receiver<(Instant, Input)>,
        cancelled: &AtomicBool,
        ear: &RecordEar,
    ) -> Result {
        let opt = self.options;
        if opt.audio != 0 {
            let mut audio = if opt.webm {
                OpusEncoder::open()
            } else {
                OpusEncoder::aac()
            }
            .ok_or("NotSupportedError")?;
            audio.set_rate(opt.sound_rate);
            self.audio = Some(audio);
            if self.ready {
                self.bytes = if opt.webm {
                    container::webm()
                } else {
                    container::mp4(None, true)
                };
            }
        }
        let slice = Duration::from_millis(u64::from(opt.slice.max(10)));
        let mut paused = None;
        let mut last = Duration::ZERO;
        if !ear(RecordEvent::Start) {
            return Err(FAILED);
        }
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Ok(());
            }
            if input.failed.load(Ordering::Acquire) || self.bytes.len() > MAX_BYTES {
                return Err(FAILED);
            }
            let (now, piece) = match recv.recv_timeout(Duration::from_millis(100)) {
                Ok((now, piece)) => (now, Some(piece)),
                Err(RecvTimeoutError::Timeout) => (Instant::now(), None),
                Err(_) => return Err(FAILED),
            };
            let at = paused.unwrap_or(now).saturating_duration_since(origin);
            if matches!(piece, Some(Input::Picture(_))) {
                input.pictures.fetch_sub(1, Ordering::Relaxed);
            }
            match piece {
                Some(Input::Control(command)) => match command {
                    RecordCommand::Pause => {
                        paused = Some(now);
                        if !ear(RecordEvent::Pause) {
                            return Err(FAILED);
                        }
                    }
                    RecordCommand::Resume => {
                        if let Some(start) = paused.take() {
                            origin = origin
                                .checked_add(now.saturating_duration_since(start))
                                .ok_or(FAILED)?;
                        }
                        if !ear(RecordEvent::Resume) {
                            return Err(FAILED);
                        }
                    }
                    RecordCommand::Flush => {
                        self.flush(ear, at)?;
                        last = at;
                    }
                    RecordCommand::Stop(error) => {
                        self.finish(at)?;
                        return error.map_or(Ok(()), Err);
                    }
                },
                Some(Input::Sound(samples)) if paused.is_none() => self.sound(&samples, false)?,
                Some(Input::Picture(frame)) if paused.is_none() => {
                    self.picture(&frame, ticks(at))?
                }
                _ => {}
            }
            if opt.slice != u32::MAX
                && paused.is_none()
                && at.saturating_sub(last) >= slice
                && self.ready
                && !self.bytes.is_empty()
            {
                self.flush(ear, at)?;
                last = at;
            }
        }
    }

    fn sound(&mut self, samples: &[f32], end: bool) -> Result {
        let Some(audio) = self.audio.as_mut() else {
            return Ok(());
        };
        let frames = if self.options.webm { 960 } else { 1024 };
        self.samples.extend(samples);
        self.submitted = self.submitted.saturating_add(samples.len() as u64);
        // Flush the partial packet and delayed samples of AudioConverter.
        if end && self.submitted > 0 {
            self.samples.resize(self.samples.len() + frames * 8, 0.);
        }
        let mut chunks = self.samples.chunks_exact(frames);
        for step in &mut chunks {
            if let Some(packet) = audio.encode(step) {
                if self.options.webm {
                    container::opus(&mut self.bytes, self.sound_at, &packet);
                } else {
                    container::fragment(
                        &mut self.bytes,
                        &mut self.seq,
                        2,
                        self.sound_at,
                        1024,
                        true,
                        &packet,
                    );
                }
                self.sound_at = self.sound_at.saturating_add(frames as u64);
                if end
                    && self.sound_at
                        >= self
                            .submitted
                            .saturating_add(if self.options.webm { 312 } else { 2112 })
                {
                    break;
                }
            }
        }
        self.samples = chunks.remainder().to_vec();
        if self.submitted > self.sound_at.saturating_add(if end { 0 } else { 48000 }) {
            return Err(FAILED);
        }
        Ok(())
    }

    fn picture(&mut self, p: &Picture, time: u64) -> Result {
        if self.video.is_none() {
            if p.width == 0 || p.height == 0 || p.width > 4096 || p.height > 4096 {
                return Err(FAILED);
            }
            let scale = (1920. / f64::from(p.width.max(p.height))).min(1.);
            let side = |n| ((f64::from(n) * scale) as u32 & !1).max(32);
            let size = (side(p.width), side(p.height));
            let (tx, frames) = sync_channel(1);
            let encoder = Encoder::open(
                size.0,
                size.1,
                self.options.picture_rate,
                Box::new(move |f| {
                    let _ = tx.try_send(f);
                }),
            )
            .ok_or(FAILED)?;
            self.video = Some(Video {
                size,
                encoder,
                frames,
                last_key: 0,
                next: 0,
                pending: None,
            });
        }
        let video = self.video.as_mut().ok_or(FAILED)?;
        let resized = tracks::shrunk(p, video.size);
        let time = time.max(video.next);
        video.next = time.saturating_add(1);
        let key = !self.ready || time.saturating_sub(video.last_key) >= 180000;
        if !video
            .encoder
            .encode(&resized.as_ref().unwrap_or(p).pixels, time, key)
            || !video.encoder.complete()
        {
            return Err(FAILED);
        }
        // A single outstanding frame also bounds VideoToolbox's pool.
        let mut coded = video.frames.try_recv().map_err(|_| FAILED)?;
        let config = container::avc(&mut coded).ok_or(FAILED)?;
        if coded.is_key {
            video.last_key = time;
        }
        if !self.ready {
            if !coded.is_key || config.is_empty() {
                return Err(FAILED);
            }
            let mut header = container::mp4(
                Some((video.size.0, video.size.1, &config)),
                self.audio.is_some(),
            );
            header.append(&mut self.bytes);
            self.bytes = header;
            self.ready = true;
        }
        self.write_frame(time);
        self.video.as_mut().ok_or(FAILED)?.pending = Some(coded);
        Ok(())
    }

    fn write_frame(&mut self, until: u64) {
        let Some(video) = self.video.as_mut() else {
            return;
        };
        if let Some(frame) = video.pending.take() {
            video.next = video.next.max(until);
            let duration = until
                .saturating_sub(frame.time)
                .clamp(1, u64::from(u32::MAX)) as u32;
            container::fragment(
                &mut self.bytes,
                &mut self.seq,
                1,
                frame.time,
                duration,
                frame.is_key,
                &frame.bytes,
            );
        }
    }

    fn finish(&mut self, at: Duration) -> Result {
        self.sound(&[], true)?;
        self.write_frame(ticks(at));
        if !self.ready && self.audio.is_some() {
            let mut header = container::mp4(None, true);
            header.append(&mut self.bytes);
            self.bytes = header;
            self.ready = true;
        }
        Ok(())
    }
}

fn ticks(time: Duration) -> u64 {
    (time.as_secs_f64() * 90000.) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_js::TrackHost;
    #[cfg(target_os = "macos")]
    use lean_sys::capture::Caught;

    #[test]
    fn recorder_limits_the_input_and_releases_tracks() {
        let tracks = Tracks::default();
        let feed = tracks.generated(1, false, Box::new(|_| {})).unwrap();
        let options = Recording {
            audio: 0,
            video: 1,
            webm: false,
            sound_rate: 0,
            picture_rate: 500000,
            slice: u32::MAX,
        };
        assert!(start(
            &tracks,
            Recording {
                webm: true,
                ..options
            },
            Box::new(|_| true)
        )
        .is_none());
        let control = start(&tracks, options, Box::new(|_| true)).unwrap();
        assert!(feed.wanted());
        drop(control);
        assert!(!feed.wanted());

        let (send, recv) = sync_channel(3);
        let input = Incoming {
            send,
            failed: AtomicBool::new(false),
            pictures: AtomicUsize::new(0),
        };
        let frame = Arc::new(Picture {
            width: 32,
            height: 32,
            pixels: vec![0; 4096],
        });
        for _ in 0..100 {
            input.picture(1, &frame);
        }
        input.put(Input::Control(RecordCommand::Pause));
        assert!(!input.failed.load(Ordering::Acquire));
        input.put(Input::Control(RecordCommand::Resume));
        assert!(input.failed.load(Ordering::Acquire));
        assert_eq!(recv.try_iter().count(), 3);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn recorder_thirty_seconds_of_microphone_chunks_form_one_webm() {
        use crate::{matroska, segments};
        let tracks = Tracks::default();
        let mic = tracks.generated(1, true, Box::new(|_| {})).unwrap();
        let options = Recording {
            audio: 1,
            video: 0,
            webm: true,
            sound_rate: 64000,
            picture_rate: 0,
            slice: u32::MAX,
        };
        let (send, recv) = std::sync::mpsc::channel();
        let control = start(&tracks, options, Box::new(move |e| send.send(e).is_ok())).unwrap();
        let next = || recv.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(next(), RecordEvent::Start));
        let second = Caught::Sound((0..48000).map(|i| (i as f32 * 0.05).sin() * 0.2).collect());
        let mut file = Vec::new();
        for _ in 0..30 {
            mic.send(second.clone());
            control(RecordCommand::Flush);
            let RecordEvent::Data(_, bytes) = next() else {
                panic!("no data")
            };
            assert!(!bytes.is_empty());
            file.extend(bytes);
        }
        control(RecordCommand::Stop(None));
        let RecordEvent::End(_, bytes, None) = next() else {
            panic!("no final data")
        };
        file.extend(bytes);
        let mut parser = matroska::Parser::new(matroska::Use::Sound);
        let (mut headers, mut duration) = (0, 0);
        let mut take = |event| {
            match event {
                segments::Event::Init(..) => headers += 1,
                segments::Event::Sample(sample) => duration += sample.long,
            }
            true
        };
        assert!(parser.push(file, &mut take) && parser.finish(&mut take));
        assert_eq!(headers, 1);
        assert!((30_000_000..=30_040_000).contains(&duration), "{duration}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn recorder_encodes_tracks_and_drains_on_stop() {
        use crate::{matroska, segments};
        for webm in [true, false] {
            let tracks = Tracks::default();
            let audio = tracks.generated(1, true, Box::new(|_| {})).unwrap();
            let video = tracks.generated(2, false, Box::new(|_| {})).unwrap();
            let options = Recording {
                audio: 1,
                video: if webm { 0 } else { 2 },
                webm,
                sound_rate: 64000,
                picture_rate: 500000,
                slice: 20,
            };
            let (send, recv) = std::sync::mpsc::channel();
            let control = start(&tracks, options, Box::new(move |e| send.send(e).is_ok())).unwrap();
            let next = || recv.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(matches!(next(), RecordEvent::Start));
            let frame = Arc::new(Picture {
                width: 320,
                height: 240,
                pixels: [100, 0, 0, 255].repeat(320 * 240),
            });
            video.send(Caught::Picture(frame.clone()));
            let samples = Caught::Sound(vec![0.1; 9600].into());
            audio.send(samples.clone());
            let mut chunks = Vec::new();
            if let RecordEvent::Data(_, bytes) = next() {
                chunks.push(bytes);
            } else {
                panic!("no timeslice")
            }
            control(RecordCommand::Pause);
            audio.send(samples.clone());
            control(RecordCommand::Flush);
            control(RecordCommand::Resume);
            video.send(Caught::Picture(frame));
            audio.send(samples);
            control(RecordCommand::Stop(None));
            let mut order = Vec::new();
            loop {
                match next() {
                    RecordEvent::Data(_, bytes) => {
                        chunks.push(bytes);
                        order.push("data");
                    }
                    RecordEvent::Pause => order.push("pause"),
                    RecordEvent::Resume => order.push("resume"),
                    RecordEvent::End(_, bytes, None) => {
                        chunks.push(bytes);
                        break;
                    }
                    _ => panic!("encoding failed"),
                }
            }
            assert!(order.windows(3).any(|w| w == ["pause", "data", "resume"]));
            let mut counts = [0; 2];
            let mut take = |event| {
                if let segments::Event::Sample(sample) = event {
                    counts[sample.kind] += 1;
                }
                true
            };
            if webm {
                let mut parser = matroska::Parser::new(matroska::Use::Sound);
                for bytes in chunks {
                    assert!(parser.push(bytes, &mut take));
                }
                assert!(parser.finish(&mut take));
            } else {
                let mut parser = segments::Parser::default();
                for bytes in chunks {
                    assert!(parser.push(bytes, &mut take));
                }
            }
            assert_eq!(counts[segments::VIDEO], if webm { 0 } else { 2 });
            assert!((19..=23).contains(&counts[segments::AUDIO]), "{counts:?}");
        }
    }
}
