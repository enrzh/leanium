//! Many paths in a row, drawn by several threads.
//!
//! First every path becomes edges, which is most of the work for lines. Then
//! the canvas is cut into bands of rows, and each is painted by one thread,
//! all paths in their order. Clipping never changes the coverage of a pixel,
//! so the result is the same as with one thread.

use super::draw::{add_path, outline, stroke_path, Item, Plain, Raster, Shape};
use super::types::CanvasPath;
use crate::canvas::Pixel;
use crate::geometry::{Affine, IRect};
use crate::scan::{Edges, Rule, Scanner};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex, OnceLock};
use tiny_skia::Stroke;

const MAX_THREADS: usize = 4;
/// Bands per thread, as most drawings are not spread evenly.
const BANDS: usize = 3;

/// A path to fill, or to stroke with a line.
pub(super) struct Job<'a> {
    pub path: &'a CanvasPath,
    pub rule: Rule,
    pub line: Option<Stroke>,
    pub ts: Affine,
    pub color: Pixel,
}

/// How much work a path is, in points. A thousand take about a millisecond.
pub(super) fn cost(path: &CanvasPath, stroked: bool) -> usize {
    path.points.len() * (1 + usize::from(stroked))
}

struct Ready {
    edges: Edges,
    bounds: IRect,
}

fn prepare(job: &Job, scanner: &mut Scanner, clip: &IRect) -> Option<Ready> {
    let shape = match &job.line {
        None => Shape::Path(job.path),
        Some(line) => Shape::Outline(outline(&stroke_path(job.path)?, line, job.ts.mean_scale())?),
    };
    let item = Item::Shape(shape, job.rule);
    let bounds = item.bounds(&job.ts).intersect(clip);
    if bounds.is_empty() {
        return None;
    }
    scanner.begin(&job.ts, clip);
    match &item {
        Item::Shape(Shape::Outline(p), _) => scanner.add_path(p),
        _ => add_path(scanner, job.path),
    }
    Some(Ready {
        edges: scanner.take_edges(),
        bounds,
    })
}

/// Draws paths over what is in `to`. Returns the area they touch.
pub(super) fn draw(jobs: &[Job], to: Raster, clip: &IRect, scanner: &mut Scanner) -> IRect {
    let clip = &clip.intersect(&to.rect);
    let threads = lean_sys::available_parallelism().clamp(1, MAX_THREADS);
    let width = to.rect.width() as usize;
    let rows = (to.rect.height() as usize).div_ceil(threads * BANDS).max(1);
    let mut top = to.rect.t;
    let mut bands = Vec::with_capacity(threads * BANDS);
    for px in to.px.chunks_mut((rows * width).max(1)) {
        let bottom = (top + rows as i32).min(to.rect.b);
        let rect = IRect {
            t: top,
            b: bottom,
            ..to.rect
        };
        bands.push(Mutex::new(Raster { px, rect }));
        top = bottom;
    }
    let ready: Vec<OnceLock<Option<Ready>>> = jobs.iter().map(|_| OnceLock::new()).collect();
    let (next_job, next_band) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let barrier = Barrier::new(threads);
    let work = |scanner: &mut Scanner| {
        loop {
            // A few at a time, as the threads share the counter.
            let first = next_job.fetch_add(4, Ordering::Relaxed);
            let Some(jobs) = jobs.get(first..) else { break };
            for (job, ready) in jobs.iter().zip(&ready[first..]).take(4) {
                let _ = ready.set(prepare(job, scanner, clip));
            }
        }
        barrier.wait();
        while let Some(band) = bands.get(next_band.fetch_add(1, Ordering::Relaxed)) {
            // Nobody else takes this band.
            let Ok(mut to) = band.lock() else { continue };
            let area = to.rect.intersect(clip);
            for (job, ready) in jobs.iter().zip(&ready) {
                let Some(Some(ready)) = ready.get() else {
                    continue;
                };
                if ready.bounds.intersect(&area).is_empty() {
                    continue;
                }
                let mut sink = Plain {
                    to: &mut to,
                    color: job.color,
                };
                scanner.scan_edges(&ready.edges, &area, job.rule, &mut sink);
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads {
            s.spawn(lean_sys::same_job(|| work(&mut Scanner::default())));
        }
        work(scanner);
    });
    let ready = ready.iter().filter_map(|r| r.get()?.as_ref());
    ready.fold(IRect::EMPTY, |all, r| all.union(&r.bounds))
}
