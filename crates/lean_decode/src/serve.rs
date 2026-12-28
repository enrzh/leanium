//! What `leanium-decode` does. It is one thread that answers one question after
//! the other. The browser checks all that comes from here; the checks here only
//! keep mistakes of the browser from looking like damaged files.

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lean_ipc::control::{begin, Control, FromBrowser, FromHelper, Role, Sent};
use lean_ipc::media::{self, FilmCodec, News, Order, BUILD, MAX_DATA, MAX_SHEETS, MAX_SHEET_AREA, MAX_SHEET_SIDE, MAX_WANT};
use lean_ipc::{Port, Receiver, SendError};
use lean_sys::audio::{self, Source};
use lean_sys::papers::{Cut, Goal, Paper, Refused, Words};
use lean_sys::video::{self, Coding};
use lean_sys::{aac, Decodes};

use crate::client::{lock, name, WIDE};
use crate::vp8;

/// How long the browser may not read.
const PATIENCE: Duration = Duration::from_secs(10);
/// So much memory a PDF file may take. A small file can ask for any amount.
const MAX_MEMORY: u64 = 1 << 30;
/// How often that is looked at.
const LOOK: Duration = Duration::from_millis(50);
/// Pictures of a film that the browser may keep.
const MAX_KEPT: usize = 64;

fn told<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

/// The browser.
struct Link {
    port: Port,
    from: Receiver,
    /// What is answered now.
    about: u64,
}

impl Link {
    /// The next order; `None` when there will be no more.
    fn next(&mut self) -> Result<Option<Order>, String> {
        loop {
            let Some(message) = self.from.next::<FromBrowser<Order>>().map_err(told)? else { return Ok(None) };
            match message.message {
                Sent::Control(Control::Stop) => return Ok(None),
                Sent::Control(_) => {}
                Sent::Own(order) => {
                    self.about = message.about;
                    return Ok(Some(order));
                }
            }
        }
    }

    fn say(&self, news: News) -> Result<(), String> {
        let message: FromHelper<News> = Sent::Own(news);
        loop {
            match self.port.send(self.about, &message) {
                Err(SendError::Full) if self.port.flush(PATIENCE) => {}
                sent => return sent.map_err(told),
            }
        }
    }

    fn pieces(&self, bytes: &[u8]) -> Result<(), String> {
        bytes.chunks(MAX_DATA).try_for_each(|piece| self.say(News::Piece(piece.to_vec())))
    }

    /// The bytes that follow an order.
    fn data(&mut self, length: u32) -> Result<Vec<u8>, String> {
        let length = length as usize;
        let mut out = Vec::new();
        out.try_reserve_exact(length).map_err(told)?;
        while out.len() < length {
            match self.next()? {
                Some(Order::Data(bytes)) if !bytes.is_empty() && bytes.len() <= length - out.len() => out.extend_from_slice(&bytes),
                _ => return Err("not the bytes that were announced".into()),
            }
        }
        Ok(out)
    }
}

/// The program: `what` is its argument. Returns when the browser is done.
pub fn serve(what: Option<&str>) -> Result<(), String> {
    // Closes all but the standard files.
    let socket = lean_ipc::helper::inherited().map_err(told)?;
    let all = [Decodes::Pictures, Decodes::Films, Decodes::Sound, Decodes::Papers];
    let what = all.into_iter().find(|&w| Some(name(w)) == what).ok_or("started without a kind of decoder")?;
    // Before the fence, which forbids it.
    lean_sys::widen_socket(socket.as_fd(), WIDE);
    let (port, mut from) = lean_ipc::connect(socket, PATIENCE).map_err(told)?;
    begin(&port, &mut from, BUILD, |welcome| {
        if welcome.role != Role::Media {
            return Err("this program only decodes media".into());
        }
        lean_sys::confine_decoder(what).map_err(told)
    })
    .map_err(told)?;

    // Behind the fence from here on.
    let mut link = Link { port, from, about: 0 };
    let Some(first) = link.next()? else { return Ok(()) };
    match (what, first) {
        (Decodes::Pictures, first) => pictures(link, first),
        (Decodes::Films, Order::Film { sps, pps, prefix, width, height }) => {
            film(link, &Coding::Avc { length: prefix, sps, pps }, width, height)
        }
        (Decodes::Films, Order::Coded { codec, config, width, height }) => match codec {
            FilmCodec::Vp8 => match vp8::Decoder::open(width, height) {
                Some(decoder) => pictures_of(link, decoder),
                None => finish(&link),
            },
            FilmCodec::Vp9 => film(link, &Coding::Vp9, width, height),
            FilmCodec::Hevc => film(link, &Coding::Hevc(config), width, height),
            FilmCodec::Av1 => film(link, &Coding::Av1(config), width, height),
        },
        (Decodes::Sound, Order::Sound(length)) => sound(link, length),
        (Decodes::Sound, Order::Packets(codec, config)) => match aac::Codec::of(codec).and_then(|c| aac::Config::of(c, &config)).and_then(|c| aac::Decoder::open(&c)) {
            Some(decoder) => packets(link, decoder),
            None => finish(&link),
        },
        (Decodes::Papers, Order::Paper(length)) => papers(link, length),
        _ => Err("not an order to begin with".into()),
    }
}

/// Says that it cannot be decoded, and that is all.
fn finish(link: &Link) -> Result<(), String> {
    link.say(News::Nothing)?;
    // The process ends now, and what is not written with it.
    link.port.flush(PATIENCE);
    Ok(())
}

fn pictures(mut link: Link, first: Order) -> Result<(), String> {
    let mut next = Some(first);
    while let Some(order) = next {
        let Order::Picture { width, height, most, length } = order else { return Err("not a picture".into()) };
        let data = link.data(length)?;
        match lean_sys::decode_avif(&data, width, height, most) {
            Some(pixels) => link.pieces(&pixels)?,
            None => link.say(News::Nothing)?,
        }
        next = link.next()?;
    }
    Ok(())
}

/// Ends the process when it takes too much memory. The browser sees a crash then.
fn bound_memory() -> Result<(), String> {
    let thread = std::thread::Builder::new().name("memory".into()).stack_size(64 << 10);
    let look = || loop {
        if lean_sys::memory().footprint_bytes.is_some_and(|bytes| bytes > MAX_MEMORY) {
            std::process::exit(1);
        }
        std::thread::sleep(LOOK);
    };
    thread.spawn(look).map(drop).map_err(told)
}

mod acro;

fn papers(mut link: Link, length: u32) -> Result<(), String> {
    let data = link.data(length)?;
    bound_memory()?;
    let paper = match Paper::open(&data) {
        Ok(paper) => paper,
        Err(Refused::Damaged) => return finish(&link),
        Err(Refused::Locked) => {
            link.say(News::Locked)?;
            link.port.flush(PATIENCE);
            return Ok(());
        }
    };
    // One that is damaged gets the usual size, so that the others keep their
    // numbers.
    let size = |page| paper.size(page).filter(|s| s.0.max(s.1) <= MAX_SHEET_SIDE && s.0.min(s.1) > 0.0).unwrap_or((595.0, 842.0));
    let sizes: Vec<(f32, f32)> = (0..paper.count().min(MAX_SHEETS)).map(size).collect();
    // The system has a copy. For a form the bytes are wanted once more.
    let has_form = paper.has_form();
    let data = if has_form { data } else { Vec::new() };
    let mut form: Option<acro::Form> = None;
    link.say(News::Sheets { all: u32::try_from(paper.count()).unwrap_or(u32::MAX), sizes, form: has_form })?;
    while let Some(order) = link.next()? {
        let (number, page, corner, size) = match order {
            Order::Sheet { number, page, corner, size } => (number, page, corner, size),
            Order::Fill(values) => {
                let form = form.get_or_insert_with(|| acro::Form::read(&data, &paper));
                let revision = form.fill(&data, &paper, &values);
                link.say(revision.map_or(News::Nothing, News::Revision))?;
                continue;
            }
            Order::Fields => {
                let form = form.get_or_insert_with(|| acro::Form::read(&data, &paper));
                link.say(News::Fields(form.notes(), form.fields()))?;
                continue;
            }
            Order::Words(number) => {
                link.say(paper.words(number as usize).map_or(News::Nothing, |words| News::Words(told_of(words))))?;
                continue;
            }
            _ => return Err("not an order about a page".into()),
        };
        let both = |v: [u32; 2]| (f32::from_bits(v[0]), f32::from_bits(v[1]));
        let cut = Cut { page: both(page), corner: both(corner), size: (size[0], size[1]) };
        match cut.is_sound(MAX_SHEET_AREA).then(|| paper.draw(number as usize, &cut)).flatten() {
            Some(pixels) => link.pieces(&pixels)?,
            None => link.say(News::Nothing)?,
        }
    }
    Ok(())
}

/// The same as the browser gets it.
fn told_of(words: Words) -> media::Words {
    let area = |v: [f32; 4]| v.map(|v| (v * f32::from(u16::MAX)).round() as u16);
    let links = words.links.into_iter().take(media::MAX_LINKS).filter_map(|(place, goal)| {
        let to = match goal {
            Goal::Web(address) => media::To::Web(address),
            Goal::Page(number, down) => {
                let down = down.map(|v| (v.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16);
                media::To::Sheet(u32::try_from(number).ok()?, down)
            }
        };
        Some(media::Link { area: area(place), to })
    });
    media::Words { boxes: words.boxes.into_iter().map(area).collect(), links: links.collect(), text: words.text }
}

/// What decodes a film: the system, or this crate.
trait Film {
    type Picture;
    fn decode(&mut self, data: &[u8]) -> Option<Self::Picture>;
    /// Whether nothing more will come of it.
    fn is_stuck(&self) -> bool;
    fn rgba(picture: &Self::Picture) -> Option<(u32, u32, Vec<u8>)>;
}

impl Film for video::Decoder {
    type Picture = video::Picture;

    fn decode(&mut self, data: &[u8]) -> Option<video::Picture> {
        video::Decoder::decode(self, data)
    }

    fn is_stuck(&self) -> bool {
        video::Decoder::is_stuck(self)
    }

    fn rgba(picture: &video::Picture) -> Option<(u32, u32, Vec<u8>)> {
        picture.rgba()
    }
}

impl Film for vp8::Decoder {
    type Picture = vp8::Picture;

    fn decode(&mut self, data: &[u8]) -> Option<vp8::Picture> {
        vp8::Decoder::decode(self, data)
    }

    fn is_stuck(&self) -> bool {
        false
    }

    fn rgba(picture: &vp8::Picture) -> Option<(u32, u32, Vec<u8>)> {
        picture.rgba()
    }
}

fn film(link: Link, coding: &Coding, width: u32, height: u32) -> Result<(), String> {
    match video::Decoder::open(coding, width, height) {
        Some(decoder) => pictures_of(link, decoder),
        None => finish(&link),
    }
}

fn pictures_of<F: Film>(mut link: Link, mut decoder: F) -> Result<(), String> {
    let mut kept: HashMap<u64, F::Picture> = HashMap::new();
    link.say(News::Done)?;
    while let Some(order) = link.next()? {
        match order {
            Order::Frame(length) => {
                let number = link.about;
                let data = link.data(length)?;
                match decoder.decode(&data) {
                    Some(picture) => {
                        if kept.len() >= MAX_KEPT {
                            return Err("too many pictures are kept".into());
                        }
                        kept.insert(number, picture);
                        link.say(News::Done)?;
                    }
                    // The browser sees a film that is lost, which it is.
                    None if decoder.is_stuck() => return Err("the system does not take this film".into()),
                    None => link.say(News::Nothing)?,
                }
            }
            Order::Draw(number) => match kept.get(&number).and_then(F::rgba) {
                Some((width, height, pixels)) => {
                    link.say(News::Size(width, height))?;
                    link.pieces(&pixels)?;
                }
                None => link.say(News::Nothing)?,
            },
            Order::Forget(number) => drop(kept.remove(&number)),
            _ => return Err("not an order about a film".into()),
        }
    }
    Ok(())
}

fn packets(mut link: Link, mut decoder: aac::Decoder) -> Result<(), String> {
    let mut samples = Vec::new();
    link.say(News::Done)?;
    while let Some(order) = link.next()? {
        let Order::Packet(packet) = order else { return Err("not a packet of a sound".into()) };
        samples.clear();
        link.say(match decoder.decode(&packet, &mut samples) {
            true => News::Samples(samples.iter().flat_map(|s| s.to_le_bytes()).collect()),
            false => News::Nothing,
        })?;
    }
    Ok(())
}

/// The file, whose bytes the browser has.
struct File {
    link: Arc<Mutex<Link>>,
    length: u64,
    /// The last blocks: the system often reads a few bytes at a time, and goes
    /// back and forth between a table and the samples.
    blocks: Mutex<[(u64, Vec<u8>); 4]>,
}

const BLOCK: u64 = MAX_WANT as u64;

impl File {
    /// The bytes of a block; fewer if there are no more. After an error there
    /// are none, and the main loop will hear of the error itself.
    fn block(&self, number: u64) -> Vec<u8> {
        let at = number.saturating_mul(BLOCK);
        let length = self.length.saturating_sub(at).min(BLOCK) as u32;
        if length == 0 {
            return Vec::new();
        }
        let mut link = lock(&self.link);
        match link.say(News::Want { at, length }).and_then(|()| link.next()) {
            Ok(Some(Order::Bytes(bytes))) if bytes.len() <= length as usize => bytes,
            _ => {
                link.port.close();
                Vec::new()
            }
        }
    }
}

impl Source for File {
    fn len(&self) -> u64 {
        self.length
    }

    fn read_at(&self, at: u64, into: &mut [u8]) -> usize {
        let mut blocks = lock(&self.blocks);
        let mut done = 0;
        while done < into.len() {
            let place = at.saturating_add(done as u64);
            let (number, within) = (place / BLOCK, (place % BLOCK) as usize);
            match blocks.iter().position(|(n, bytes)| *n == number && !bytes.is_empty()) {
                // The one that was used last is the first.
                Some(i) => blocks[..=i].rotate_right(1),
                None => {
                    blocks.rotate_right(1);
                    blocks[0] = (number, self.block(number));
                }
            }
            let here = blocks[0].1.get(within..).unwrap_or_default();
            let n = here.len().min(into.len() - done);
            if n == 0 {
                break;
            }
            into[done..done + n].copy_from_slice(&here[..n]);
            done += n;
        }
        done
    }
}

fn sound(link: Link, length: u64) -> Result<(), String> {
    let link = Arc::new(Mutex::new(link));
    let file = File { link: link.clone(), length, blocks: Mutex::default() };
    // While the decoder is at work it asks for bytes, so nobody may hold the
    // link then.
    let opened = crate::ogg_flac::unwrap_file(Arc::new(file)).and_then(audio::Decoder::open);
    let Some(mut decoder) = opened else { return finish(&lock(&link)) };
    let (rate, channels, frames) = (decoder.rate(), decoder.channels(), decoder.frames());
    lock(&link).say(News::Opened { rate, channels, frames })?;
    let mut samples = Vec::new();
    loop {
        let order = lock(&link).next()?;
        let news = match order {
            None => return Ok(()),
            Some(Order::Seek(frame)) => match decoder.seek(frame) {
                true => News::Done,
                false => News::Nothing,
            },
            Some(Order::Read(frames)) => {
                let count = frames as usize * channels as usize;
                samples.resize(count, 0i16);
                let read = decoder.read(&mut samples).min(frames as usize) * channels as usize;
                News::Samples(samples.iter().take(read).flat_map(|s| s.to_le_bytes()).collect())
            }
            Some(_) => return Err("not an order about a sound".into()),
        };
        lock(&link).say(news)?;
    }
}
