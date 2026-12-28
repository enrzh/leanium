//! What tabs hold when nobody looks at them.
//!
//! | state | gone | on return |
//! |---|---|---|
//! | active | | |
//! | hidden | tiles, display lists, decoded images; timers run once a second, animations not at all | the picture of the tab at once, painted again meanwhile |
//! | frozen | also parsed style sheets and unused script memory, and the document is packed; no script runs | the same |
//! | discarded | the page; its address, history, scroll position and form values are kept | the picture, until the page is loaded again |
//!
//! A tab is hidden as soon as another one is shown, frozen when it was hidden
//! for [`Options::freeze_after`](crate::Options::freeze_after), and discarded
//! after [`Options::discard_after`](crate::Options::discard_after). When memory
//! is short, or the process holds more than
//! [`Options::memory_budget`](crate::Options::memory_budget), the next step is
//! taken earlier: caches go first, then tabs are frozen one by one, then
//! discarded, until it is enough. First come those that hold much and were not
//! used for long, by the product of both.
//!
//! A page in a process of its own goes the same way, see `page/remote/rest.rs`;
//! discarding it ends the process. What the processes hold counts for the budget, and
//! with more than a few, the idle time before discard falls from ten minutes to one.
//!
//! A page that is loading or waits for the network, plays something, is about
//! to be left, or has text in a field that the user has typed is neither
//! frozen nor discarded; see [`lean_shell::session::Hold`]. A page that is the
//! answer to a form that was posted is never discarded, as it cannot be loaded
//! again. One that holds or waits for a lock of `navigator.locks` is not frozen,
//! as other tabs may wait for that.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lean_mem::{decompress, Charge, Codec, Compressor, MemoryAccount, MemoryKind, PageVec};
use lean_shell::session::FormValue;

use crate::tiles::{new_id, Frame, Image, PxRect};

/// Time between two looks at the memory while there is enough.
pub(crate) const TEND: Duration = Duration::from_secs(10);
/// The same if the system tells of pressure: only for tabs that are due to be
/// discarded.
pub(crate) const TEND_TOLD: Duration = Duration::from_secs(60);
/// Time from closing a tab to looking for what it has left.
pub(crate) const SWEEP: Duration = Duration::from_secs(3);
/// How often that is put off at most while the page on screen is busy.
pub(crate) const SWEEPS: u32 = 5;
/// Time for a step to have an effect before the next one is taken.
pub(crate) const STEP: Duration = Duration::from_millis(250);
/// A page that must stay as it is is asked again after this time.
pub(crate) const HELD: Duration = Duration::from_secs(60);
/// With more pages in processes of their own than this, one that is frozen is discarded
/// after a shorter time: however little it holds, its process costs some megabytes.
const FEW: usize = 3;

/// Keep the ten-minute grace period for four helpers. As the number grows,
/// share that time between them, down to one normal maintenance interval.
pub(crate) fn discard_after(configured: Duration, count: usize) -> Duration {
    if count <= FEW {
        return configured;
    }
    let seconds = 600 * (FEW + 1) / count;
    configured.min(Duration::from_secs(seconds as u64).max(TEND_TOLD))
}

#[test]
fn more_helpers_shorten_the_grace_period_without_extending_a_user_limit() {
    let after = |n| discard_after(Duration::from_secs(3600), n).as_secs();
    assert_eq!([after(3), after(4), after(5), after(20), after(50)], [3600, 600, 480, 120, 60]);
    assert_eq!(discard_after(Duration::from_secs(10), 50), Duration::from_secs(10));
}

/// A picture that needs more bytes than this is not kept.
const MAX_PICTURE: usize = 2 << 20;
/// Rows of a picture that are compressed together.
const STRIP: usize = 64;

/// The memory of a tab in the books of the process, by kind. It goes from them
/// with the tab.
pub(crate) struct Holding {
    account: MemoryAccount,
    charges: Vec<(MemoryKind, Charge)>,
}

impl Default for Holding {
    fn default() -> Self {
        Holding { account: MemoryAccount::new(), charges: Vec::new() }
    }
}

impl Holding {
    pub fn account(&self) -> &MemoryAccount {
        &self.account
    }

    /// Takes over what the page says it holds.
    pub fn set(&mut self, m: &crate::page::PageMemory, frozen: bool) {
        // The document is packed then.
        let (dom, packed) = if frozen { (0, m.dom) } else { (m.dom, 0) };
        for (kind, bytes) in [
            (MemoryKind::Dom, dom),
            (MemoryKind::Frozen, packed),
            (MemoryKind::Style, m.styles),
            (MemoryKind::Layout, m.layout),
            (MemoryKind::Images, m.images_encoded + m.images_decoded + m.canvases),
            (MemoryKind::Fonts, m.fonts),
            (MemoryKind::Script, m.script),
            (MemoryKind::Other, m.frames + m.decoders + m.processes),
        ] {
            self.charge(kind, bytes);
        }
    }

    /// Bytes of the picture that is kept of it.
    pub fn set_picture(&mut self, bytes: usize) {
        self.charge(MemoryKind::Tiles, bytes);
    }

    fn charge(&mut self, kind: MemoryKind, bytes: usize) {
        match self.charges.iter_mut().find(|c| c.0 == kind) {
            Some((_, charge)) => charge.set(bytes),
            None if bytes == 0 => {}
            None => {
                let mut charge = Charge::to(&self.account, kind);
                charge.set(bytes);
                self.charges.push((kind, charge));
            }
        }
    }
}

/// What a tab holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TabState {
    /// On screen.
    Active,
    /// In the background, ready to be shown.
    Hidden,
    /// Its scripts are paused and its document is packed.
    Frozen,
    /// It is loaded again when it is shown.
    Discarded,
}

impl TabState {
    /// Its name in statistics and scripts.
    pub fn name(self) -> &'static str {
        match self {
            TabState::Active => "active",
            TabState::Hidden => "hidden",
            TabState::Frozen => "frozen",
            TabState::Discarded => "discarded",
        }
    }
}

/// How long it took to show a tab again.
#[derive(Clone, Copy, Debug)]
pub struct Return {
    /// What state it was in.
    pub from: TabState,
    /// Until the first frame that shows its contents, perhaps as a picture.
    pub first: Duration,
    /// Until the page itself was painted completely.
    pub live: Duration,
}

/// What is kept of a discarded page. Its history has the scroll position.
pub(crate) struct Rest {
    pub url: String,
    pub title: String,
    pub forms: Vec<FormValue>,
}

/// What a tab looked like when it was left.
pub(crate) struct Picture {
    size: (i32, i32),
    /// The scroll position in device pixels.
    pub scroll: (i32, i32),
    kept: Arc<Mutex<Kept>>,
    /// Names what it looks like.
    id: u64,
}

/// The pixels of a picture.
enum Kept {
    /// As they were, until they are compressed: the user may be back at once.
    Raw(Arc<PageVec<u32>>),
    /// Compressed strips.
    Packed(Arc<Vec<Strip>>),
    /// Compressing does not help.
    Nothing,
}

type Strip = (Codec, PageVec<u8>);

impl Picture {
    /// Keeps `pixels`, rows of `size.0`. Another thread compresses them.
    pub fn new(pixels: PageVec<u32>, size: (i32, i32), scroll: (i32, i32)) -> Picture {
        let pixels = Arc::new(pixels);
        let kept = Arc::new(Mutex::new(Kept::Raw(pixels.clone())));
        let done = kept.clone();
        let width = size.0.max(1) as usize;
        let thread = std::thread::Builder::new().name("picture".into()).spawn(move || {
            let packed = pack(&pixels, width).map_or(Kept::Nothing, |s| Kept::Packed(Arc::new(s)));
            *lock(&done) = packed;
        });
        if thread.is_err() {
            // It would take too much for as long as the tab is hidden.
            *lock(&kept) = Kept::Nothing;
        }
        Picture { size, scroll, kept, id: new_id() }
    }

    /// Heap bytes.
    pub fn bytes(&self) -> usize {
        match &*lock(&self.kept) {
            Kept::Raw(p) => p.len() * 4,
            Kept::Packed(s) => s.iter().map(|(_, p)| p.len()).sum(),
            Kept::Nothing => 0,
        }
    }

    /// Whether there is something to draw in a part of a frame of this size.
    pub fn can_draw(&self, area: PxRect) -> bool {
        self.size == (area.w, area.h) && !matches!(*lock(&self.kept), Kept::Nothing)
    }

    /// Draws it into a part of a frame that has the same size.
    pub fn draw(&self, f: &mut Frame, area: PxRect) -> bool {
        if self.size != (area.w, area.h) {
            return false;
        }
        let Some(part) = f.place(area, (5u8, self.id)) else { return true };
        // Not drawn under the lock, for which the other thread would wait.
        let (raw, strips) = match &*lock(&self.kept) {
            Kept::Raw(p) => (Some(p.clone()), None),
            Kept::Packed(s) => (None, Some(s.clone())),
            Kept::Nothing => (None, None),
        };
        if let Some(pixels) = raw {
            f.copy(area.x, area.y, Image { pixels: &pixels, width: area.w as u32, id: 0 }, area);
            return true;
        }
        let Some(strips) = strips else { return false };
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        let mut bytes = Vec::new();
        let mut row = vec![0u32; width];
        for (i, (codec, data)) in strips.iter().enumerate() {
            let rows = STRIP.min(height.saturating_sub(i * STRIP));
            let place = PxRect::new(area.x, area.y + (i * STRIP) as i32, area.w, rows as i32);
            if place.intersect(&part).is_empty() {
                continue;
            }
            bytes.resize(rows * width * 4, 0);
            // The data never left the process, so this cannot fail.
            if decompress(*codec, data, &mut bytes).is_err() {
                return false;
            }
            for (y, line) in bytes.chunks_exact(width * 4).enumerate() {
                for (out, b) in row.iter_mut().zip(line.as_chunks::<4>().0) {
                    *out = u32::from_le_bytes(*b);
                }
                f.copy(area.x, area.y + (i * STRIP + y) as i32, Image { pixels: &row, width: width as u32, id: 0 }, area);
            }
        }
        true
    }
}

fn lock(kept: &Mutex<Kept>) -> MutexGuard<'_, Kept> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

fn pack(pixels: &[u32], width: usize) -> Option<Vec<Strip>> {
    let mut packer = Compressor::new();
    let (mut bytes, mut out, mut total) = (Vec::new(), Vec::new(), 0);
    let mut strips = Vec::new();
    for strip in pixels.chunks(width * STRIP) {
        bytes.clear();
        bytes.extend(strip.iter().flat_map(|p| p.to_le_bytes()));
        out.clear();
        let codec = packer.compress(Codec::Fast, &bytes, &mut out);
        total += out.len();
        if total > MAX_PICTURE {
            return None;
        }
        strips.push((codec, PageVec::from(out.as_slice())));
    }
    Some(strips)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(p: &Picture, w: i32, h: i32) -> Option<Vec<u32>> {
        while matches!(*lock(&p.kept), Kept::Raw(_)) {
            std::thread::yield_now();
        }
        drawn_now(p, w, h)
    }

    fn drawn_now(p: &Picture, w: i32, h: i32) -> Option<Vec<u32>> {
        let mut pixels = vec![7; (w * (h + 10)) as usize];
        let mut f = Frame::new(&mut pixels, w, h + 10);
        p.draw(&mut f, PxRect::new(0, 10, w, h)).then_some(pixels)
    }

    #[test]
    fn pictures_come_back() {
        let (w, h) = (300, 150);
        let pixels: Vec<u32> = (0..w * h).map(|i| (i / 40 * 0x01_0203) as u32).collect();
        let p = Picture::new(pixels.iter().copied().collect(), (w, h), (0, 5));
        let out = drawn(&p, w, h).unwrap();
        assert!(out[..(w * 10) as usize].iter().all(|v| *v == 7));
        assert_eq!(out[(w * 10) as usize..], pixels);
        assert!(p.bytes() > 0 && p.bytes() < pixels.len());
        // Until it is compressed, it is there as it was.
        *lock(&p.kept) = Kept::Raw(Arc::new(pixels.iter().copied().collect()));
        assert!(drawn_now(&p, w, h).unwrap() == out);
        *lock(&p.kept) = Kept::Packed(Arc::new(pack(&pixels, w as usize).unwrap()));
        // A window of another size has no use for it.
        assert!(drawn(&p, w, h - 1).is_none());
    }

    #[test]
    fn pictures_that_cannot_be_compressed_are_not_kept() {
        let mut x = 1u32;
        let noise = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        });
        let p = Picture::new(noise.take(1000 * 1000).collect(), (1000, 1000), (0, 0));
        assert!(drawn(&p, 1000, 1000).is_none());
        assert_eq!(p.bytes(), 0);
    }
}
