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

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use lean_mem::Compressor;
use lean_paint::{Color, DecodedImages, DeviceRect, Rasterizer};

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
    quit: bool,
    threads: usize,
    idle: usize,
}

struct Pool {
    state: Mutex<State>,
    work: Condvar,
    images: DecodedImages,
    waker: Waker,
}

impl Pool {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The UI thread's end of the pool. Dropping it ends the threads.
pub struct Raster {
    pool: Arc<Pool>,
    limit: usize,
}

impl Drop for Raster {
    fn drop(&mut self) {
        let mut s = self.pool.lock();
        s.quit = true;
        s.wanted.clear();
        drop(s);
        self.pool.work.notify_all();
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
            }),
            limit: threads.clamp(1, 16),
        }
    }

    /// Replaces the list of tiles to paint, most urgent first. Tiles that are
    /// being painted or wait to be collected are not painted twice.
    pub fn want(&self, jobs: Vec<Job>) {
        let mut s = self.pool.lock();
        if jobs.is_empty() && s.wanted.is_empty() {
            return;
        }
        let new: VecDeque<Job> = jobs
            .into_iter()
            .filter(|j| !s.busy.contains(&j.key) && !s.ready.iter().any(|(k, _)| *k == j.key))
            .collect();
        let old = std::mem::replace(&mut s.wanted, new);
        let count = s.wanted.len();
        while s.idle < count && s.threads < self.limit {
            let pool = self.pool.clone();
            let thread = std::thread::Builder::new().name("raster".into()).spawn(move || work(&pool));
            if thread.is_err() {
                // The threads there are will do it. Without any, the page
                // stays blank until there are resources again.
                break;
            }
            s.threads += 1;
            s.idle += 1;
        }
        drop(s);
        // Dropping display lists takes a while; not under the lock.
        drop(old);
        for _ in 0..count.min(self.limit) {
            self.pool.work.notify_one();
        }
    }

    /// Takes the tiles painted so far.
    pub fn take(&self) -> Vec<(TileKey, Tile)> {
        std::mem::take(&mut self.pool.lock().ready)
    }

    /// Whether all work is done and collected.
    pub fn idle(&self) -> bool {
        let s = self.pool.lock();
        s.wanted.is_empty() && s.busy.is_empty() && s.ready.is_empty()
    }

    /// Number of threads, and bytes of decoded images.
    pub fn usage(&self) -> (usize, usize) {
        let threads = self.pool.lock().threads;
        (threads, self.pool.images.bytes())
    }
}

fn work(pool: &Pool) {
    let rasterizer = Rasterizer::new(GLYPHS, pool.images.clone());
    let mut packer = Compressor::new();
    let mut s = pool.lock();
    loop {
        if s.quit {
            break;
        }
        let Some(job) = s.wanted.pop_front() else {
            let (state, wait) = pool.work.wait_timeout(s, PATIENCE).unwrap_or_else(|e| e.into_inner());
            s = state;
            if wait.timed_out() && s.wanted.is_empty() {
                break;
            }
            continue;
        };
        s.idle -= 1;
        s.busy.push(job.key);
        drop(s);
        let band = &job.band;
        let painted = rasterizer.render_region(&band.list, &band.assets, band.scale, job.background, job.region);
        let tile = painted.ok().map(|p| Tile::new(&p, job.pack.then_some(&mut packer)));
        let key = job.key;
        drop(job);
        s = pool.lock();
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
