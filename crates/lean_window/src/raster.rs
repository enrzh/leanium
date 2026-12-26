//! Threads that paint tiles.
//!
//! One pool, by default of a single thread, serves the whole window: only the
//! active tab needs tiles, so threads per tab would hold stacks and glyph
//! caches for nothing. The UI thread hands it a list of [`Job`]s, most urgent first. A new list replaces
//! the old one, which is how work is cancelled that nobody needs any more.
//!
//! Jobs carry immutable display lists. The threads never wait for the page or
//! the UI and hold the lock only to take a job and to deliver a tile. They
//! start with the first job and end, with all their caches, when there was
//! nothing to do for a while.
//!
//! No tile waits for a large image: it is painted without at first, and again
//! once another thread has decoded the image. Pages of PDF files have a thread of
//! their own, as a file can take seconds for one, and the pictures of other tabs
//! would wait for that.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use lean_mem::Compressor;
use lean_paint::{recycle, Color, DecodedImages, DeviceRect, Rasterizer, Undecoded};

use crate::page::Waker;
use crate::scene::Band;
use crate::tiles::{Tile, TileKey};

/// Threads for a window. More of them do paint faster: in
/// `examples/raster_bench.rs`, two need up to 40 % less time for a view and
/// the one below it, and four up to 60 %. But that is 1 to 6 ms on one thread
/// for pages of text. In the window, scrolling and flings showed no fewer blank
/// tiles with two or four, not even next to images of 37 megapixels.
pub const DEFAULT_THREADS: usize = 1;
/// How long threads wait for more work before they end.
const PATIENCE: Duration = Duration::from_secs(3);
/// Threads while the window changes its size, when every frame needs all tiles
/// of the view anew.
const HURRY: usize = 4;
/// Glyph images that each thread keeps.
const GLYPHS: usize = 1 << 20;

/// A tile to paint.
pub struct Job {
    /// Names the result.
    pub key: TileKey,
    /// What to paint.
    pub band: Arc<Band>,
    /// Which part of it, in device pixels.
    pub region: DeviceRect,
    /// What is below.
    pub background: Color,
    /// The tile is not on screen yet, so it may be packed.
    pub pack: bool,
}

#[derive(Default)]
struct State {
    wanted: VecDeque<Job>,
    busy: Vec<TileKey>,
    ready: Vec<(TileKey, Tile)>,
    /// Tiles that were painted without some images.
    drafts: Vec<(Job, Vec<Undecoded>)>,
    /// Those whose images are here now.
    again: VecDeque<Job>,
    quit: bool,
    hurry: bool,
    threads: usize,
    idle: usize,
    /// Whether there is a thread that decodes pictures, and one for pages of PDF
    /// files.
    decodes: [bool; 2],
}

impl State {
    /// The next tile to paint, and whether it may be without images. What is on
    /// screen comes first.
    fn next(&mut self) -> Option<(Job, bool)> {
        if self.again.is_empty() || self.wanted.front().is_some_and(|j| !j.pack) {
            return self.wanted.pop_front().map(|j| (j, true));
        }
        self.again.pop_front().map(|j| (j, false))
    }
}

struct Pool {
    state: Mutex<State>,
    work: Condvar,
    /// Signalled when there are images to decode.
    decode: Condvar,
    images: DecodedImages,
    waker: Waker,
    limit: usize,
}

impl Pool {
    fn limit(&self, s: &State) -> usize {
        if s.hurry { self.limit.max(HURRY) } else { self.limit }
    }

    /// Starts as many threads as there is work for.
    fn staff(self: &Arc<Self>, s: &mut State) {
        let count = s.wanted.len() + s.again.len();
        while s.idle < count && s.threads < self.limit(s) {
            let pool = self.clone();
            let thread = std::thread::Builder::new().name("raster".into()).spawn(move || work(&pool));
            if thread.is_err() {
                // The threads there are will do it. Without any, the page
                // stays blank until there are resources again.
                break;
            }
            s.threads += 1;
            s.idle += 1;
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The UI thread's end of the pool. Dropping it ends the threads.
pub struct Raster {
    pool: Arc<Pool>,
}

impl Drop for Raster {
    fn drop(&mut self) {
        let mut s = self.pool.lock();
        s.quit = true;
        s.wanted.clear();
        drop(s);
        self.pool.work.notify_all();
        self.pool.decode.notify_all();
    }
}

impl Raster {
    /// A pool of up to `threads` threads that keep `image_budget` bytes of
    /// decoded images. `waker` is called when there are tiles to collect.
    pub fn new(threads: usize, image_budget: usize, waker: Waker) -> Raster {
        Raster {
            pool: Arc::new(Pool {
                state: Mutex::default(),
                work: Condvar::new(),
                images: DecodedImages::new(image_budget),
                waker,
                limit: threads.clamp(1, 16),
                decode: Condvar::new(),
            }),
        }
    }

    /// Replaces the list of tiles to paint, most urgent first. Tiles that are
    /// being painted or wait to be collected are not painted twice. Of those
    /// that wait for images, the ones in `keep` are still needed.
    pub fn want(&self, jobs: Vec<Job>, keep: &HashSet<TileKey>) {
        let mut s = self.pool.lock();
        if !s.drafts.is_empty() || !s.again.is_empty() {
            s.drafts.retain(|(j, _)| keep.contains(&j.key));
            s.again.retain(|j| keep.contains(&j.key));
            for new in &jobs {
                let s = &mut *s;
                let waiting = s.drafts.iter_mut().map(|d| &mut d.0).chain(&mut s.again);
                waiting.filter(|j| j.key == new.key).for_each(|j| j.pack &= new.pack);
            }
        }
        if jobs.is_empty() && s.wanted.is_empty() {
            return;
        }
        let new: VecDeque<Job> = jobs
            .into_iter()
            .filter(|j| !s.busy.contains(&j.key) && !s.ready.iter().any(|(k, _)| *k == j.key))
            .collect();
        let old = std::mem::replace(&mut s.wanted, new);
        let count = s.wanted.len();
        self.pool.staff(&mut s);
        let limit = self.pool.limit(&s);
        drop(s);
        // Dropping display lists takes a while; not under the lock.
        drop(old);
        for _ in 0..count.min(limit) {
            self.pool.work.notify_one();
        }
    }

    /// Allows more threads for a while, or ends those.
    pub fn hurry(&self, on: bool) {
        let mut s = self.pool.lock();
        if s.hurry != on {
            s.hurry = on;
            drop(s);
            self.pool.work.notify_all();
        }
    }

    /// Takes the tiles painted so far.
    pub fn take(&self) -> Vec<(TileKey, Tile)> {
        std::mem::take(&mut self.pool.lock().ready)
    }

    /// Drops decoded images that no tile is being painted from.
    pub fn trim(&self) {
        if self.idle() {
            self.pool.images.trim(0);
        }
    }

    /// Whether all work is done and collected.
    pub fn idle(&self) -> bool {
        let s = self.pool.lock();
        s.wanted.is_empty() && s.busy.is_empty() && s.ready.is_empty() && s.drafts.is_empty() && s.again.is_empty()
    }

    /// Number of threads, and bytes of decoded images.
    pub fn usage(&self) -> (usize, usize) {
        let threads = self.pool.lock().threads;
        (threads, self.pool.images.bytes())
    }
}

/// What to decode next: something that `fits`, for a tile on screen if there is
/// one. Each draft says whether it is not, and what it waits for.
fn choose<'a, T: 'a>(drafts: impl Iterator<Item = (bool, &'a [T])>, fits: impl Fn(&T) -> bool) -> Option<(usize, &'a T)> {
    let mut later = None;
    for (i, (hidden, images)) in drafts.enumerate() {
        let Some(image) = images.iter().find(|image| fits(image)) else { continue };
        if !hidden {
            return Some((i, image));
        }
        later = later.or(Some((i, image)));
    }
    later
}

/// Decodes images that tiles wait for, those on screen first: pages of PDF files,
/// or all others.
fn decode(pool: &Arc<Pool>, sheets: bool) {
    let mut s = pool.lock();
    while !s.quit {
        let next = choose(s.drafts.iter().map(|d| (d.0.pack, &d.1[..])), |i| i.is_sheet() == sheets);
        let next = next.map(|(i, image)| (s.drafts[i].0.band.page, image.clone()));
        let Some((page, image)) = next else {
            let (state, wait) = pool.decode.wait_timeout(s, PATIENCE).unwrap_or_else(|e| e.into_inner());
            s = state;
            if wait.timed_out() && !s.drafts.iter().any(|d| d.1.iter().any(|i| i.is_sheet() == sheets)) {
                break;
            }
            continue;
        };
        drop(s);
        let doing = lean_sys::Job::begin(page);
        pool.images.decode(&image);
        drop(doing);
        s = pool.lock();
        s.drafts.iter_mut().for_each(|d| d.1.retain(|i| *i != image));
        let (done, waiting) = std::mem::take(&mut s.drafts).into_iter().partition(|d| d.1.is_empty());
        s.drafts = waiting;
        let done: Vec<(Job, _)> = done;
        s.again.extend(done.into_iter().map(|d| d.0));
        pool.staff(&mut s);
        pool.work.notify_all();
    }
    s.decodes[usize::from(sheets)] = false;
}

fn work(pool: &Arc<Pool>) {
    let rasterizer = Rasterizer::new(GLYPHS, pool.images.clone());
    let mut packer = Compressor::new();
    let mut s = pool.lock();
    loop {
        if s.quit {
            break;
        }
        if s.threads > pool.limit(&s) {
            break;
        }
        let Some((job, draft)) = s.next() else {
            let (state, wait) = pool.work.wait_timeout(s, PATIENCE).unwrap_or_else(|e| e.into_inner());
            s = state;
            if wait.timed_out() && s.wanted.is_empty() && s.again.is_empty() {
                break;
            }
            continue;
        };
        s.idle -= 1;
        s.busy.push(job.key);
        drop(s);
        let band = &job.band;
        // Until the tile is delivered.
        let _doing = lean_sys::Job::begin(band.page);
        let (list, assets, below) = (&band.list, &band.assets, job.background);
        let painted = if draft {
            rasterizer.render_draft(list, assets, band.scale, below, job.region)
        } else {
            rasterizer.render_region(list, assets, band.scale, below, job.region).map(|p| (p, Vec::new()))
        };
        let (tile, missing) = match painted {
            Ok((p, missing)) => {
                let tile = Tile::new(&p, job.pack.then_some(&mut packer));
                recycle(p);
                (Some(tile), missing)
            }
            Err(_) => (None, Vec::new()),
        };
        let key = job.key;
        let job = (!missing.is_empty()).then_some(job);
        s = pool.lock();
        if let Some(job) = job {
            s.drafts.push((job, missing));
            for sheets in [false, true] {
                let needs = |d: &(Job, Vec<Undecoded>)| d.1.iter().any(|i| i.is_sheet() == sheets);
                if !s.drafts.iter().any(needs) {
                    continue;
                }
                let at = usize::from(sheets);
                if !s.decodes[at] {
                    let pool = pool.clone();
                    let name = if sheets { "decode sheets" } else { "decode" };
                    s.decodes[at] = std::thread::Builder::new().name(name.into()).spawn(move || decode(&pool, sheets)).is_ok();
                }
                if !s.decodes[at] {
                    // Then this thread has to do it.
                    let (again, others) = std::mem::take(&mut s.drafts).into_iter().partition(needs);
                    s.drafts = others;
                    let again: Vec<(Job, _)> = again;
                    s.again.extend(again.into_iter().map(|d| d.0));
                }
            }
            pool.decode.notify_all();
        }
        s.idle += 1;
        s.busy.retain(|k| *k != key);
        if let Some(tile) = tile {
            s.ready.push((key, tile));
            if s.ready.len() == 1 {
                drop(s);
                (pool.waker)();
                s = pool.lock();
            }
        }
    }
    s.threads -= 1;
    s.idle -= 1;
    let last = s.threads == 0;
    drop(s);
    drop(rasterizer);
    if last {
        pool.images.trim(0);
        lean_sys::release_free_memory();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_paint::{DisplayList, RasterAssets};

    /// A PDF file that is slow does not hold up pictures, not even of tiles that
    /// are less urgent.
    #[test]
    fn each_thread_takes_what_is_for_it() {
        let drafts = [(false, vec!["sheet 1"]), (true, vec!["picture 1"]), (false, vec!["sheet 2", "picture 2"])];
        let all = || drafts.iter().map(|(hidden, images)| (*hidden, &images[..]));
        let fits = |what: &'static str| move |image: &&'static str| image.starts_with(what);
        assert_eq!(choose(all(), fits("picture")), Some((2, &"picture 2")));
        assert_eq!(choose(all().take(2), fits("picture")), Some((1, &"picture 1")));
        assert_eq!(choose(all(), fits("sheet")), Some((0, &"sheet 1")));
        assert_eq!(choose(all().skip(1).take(1), fits("sheet")), None);
    }

    /// A tile is painted in the name of its page, for the record of a crash.
    #[test]
    fn tiles_are_painted_for_their_page() {
        let (tell, told) = std::sync::mpsc::channel();
        let tell = move || {
            let _ = tell.send(lean_sys::current_job());
        };
        let raster = Raster::new(1, 0, Arc::new(tell));
        for page in [71, 72] {
            let band = Arc::new(Band { list: Arc::new(DisplayList::new()), assets: RasterAssets::default(), scale: 1.0, page });
            let region = DeviceRect { x: 0, y: 0, width: 8, height: 8 };
            raster.want(vec![Job { key: TileKey::layer(page), band, region, background: Color::WHITE, pack: false }], &HashSet::new());
            assert_eq!(told.recv_timeout(Duration::from_secs(20)), Ok(page));
            assert_eq!(raster.take().len(), 1);
        }
    }
}
