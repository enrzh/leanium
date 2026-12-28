//! The list of tabs that outlives a crash, and the program that keeps it.
//!
//! `leanium-window` starts `leanium-watch` after its first frame and sends it
//! the list whenever it changes. The watcher keeps the last one, in memory only.
//! When the pipe closes behind the record of a crash ([`lean_sys::Crash`]), it
//! starts the window again and hands it the list; when it closes without, the
//! window has ended on purpose, and so does the watcher.
//!
//! The watcher links none of the browser, so this file uses only `std` and
//! `lean_sys`.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lean_sys::{Crash, KEY};

/// First argument of a window that finds a list on its standard input. No
/// variable of the environment, as other programs would inherit that.
pub const ARGUMENT: &str = "--recovered";
/// Crashes count together within this time.
const MINUTE: u64 = 60;
/// After so many of them the window does not come back.
const ENOUGH: usize = 3;
const MAX_TABS: usize = 4096;
const MAX_URL: usize = 32 << 10;
/// Bytes of all addresses together.
const MAX_URLS: usize = 1 << 20;
const MAX_TITLE: usize = 200;
/// Windows that come back.
pub const MAX_WINDOWS: usize = 64;
/// The old list, plus length-prefixed histories and room for their lengths.
const MAX_LIST: usize = 4 << 20;
pub(crate) const HISTORIES: usize = 1 << 20;
pub(crate) const HISTORY: usize = 64 << 10;
/// First bytes of a list, with the version.
const MAGIC: &[u8; 4] = b"LTL3";
/// The same of one that knows of no windows, and of one without pinned tabs. They are still
/// read, as they may be in the profile.
const BEFORE: [&[u8; 4]; 2] = [b"LTL1", b"LTL2"];
/// Added to when a tab loads again, if it is pinned.
const PINNED: u8 = 0x80;

/// When a tab loads its page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wake {
    /// As soon as it is shown.
    #[default]
    Shown,
    /// When the user says so.
    Asked,
    /// The same, and the user learns that it has ended the browser.
    Guilty,
}

/// Members of one contiguous group share this allocation, even for identical names.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabGroup {
    /// User-entered label.
    pub name: String,
    /// Palette index.
    pub color: u8,
    /// Only the heading is visible.
    pub folded: bool,
}

pub(crate) const GROUP_NAME: usize = 96;
const GROUPED: u8 = 0x40;
const CONTINUED: u8 = 0x20;

/// A tab, as far as it comes back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedTab {
    /// Its address. Empty if the tab cannot come back: it keeps its place, and
    /// the user learns that.
    pub url: String,
    /// Its title, for display.
    pub title: String,
    /// Scroll offset in CSS px.
    pub scroll: (f32, f32),
    /// The pages in it, by the names of their jobs; 0 for none.
    pub pages: [u64; 2],
    /// When it loads again.
    pub wake: Wake,
    /// How private the network was that the page came from that has led here;
    /// `None` if the user did.
    pub led: Option<u8>,
    /// It stands in front of the others, and is small.
    pub pinned: bool,
    /// Group identity within the row.
    pub group: Option<Arc<TabGroup>>,
    /// Optional session history. Only the window interprets it.
    pub history: Vec<u8>,
}

/// One of several windows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedWindow {
    /// Its tabs from left to right.
    pub tabs: Vec<SavedTab>,
    /// The one in front.
    pub active: usize,
    /// Where it was: left, top, width and height in points.
    pub place: Option<[f64; 4]>,
}

/// What a list says of a window whose tabs are among those of all.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Share {
    /// How many tabs it has. They come after those of the windows before it.
    pub tabs: usize,
    /// Which of them is in front.
    pub active: usize,
    /// See [`SavedWindow::place`].
    pub place: Option<[f64; 4]>,
}

/// All of a window, or of all windows.
#[derive(Clone, Debug, Default)]
pub struct Saved {
    /// Its tabs from left to right, or those of one window after the other.
    pub tabs: Vec<SavedTab>,
    /// How they belong to windows, the one in front last. Empty if there is one only.
    pub windows: Vec<Share>,
    /// The one in front, in the window in front.
    pub active: usize,
    /// When it has crashed, in seconds since 1970: within the last minute.
    pub crashes: Vec<u64>,
}

// The watcher compares successive lists. Two adjacent groups with identical
// names and colours still differ from a single group spanning the same tabs.
impl PartialEq for Saved {
    fn eq(&self, other: &Self) -> bool {
        self.active == other.active
            && self.windows == other.windows
            && self.crashes == other.crashes
            && self.tabs == other.tabs
            && self.group_flags().eq(other.group_flags())
    }
}

fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Saved {
    /// The tabs of a window. One whose address is too long loses that, and so do
    /// the longest ones if there is too much of them; none loses its place.
    pub fn of(tabs: impl Iterator<Item = SavedTab>, active: usize) -> Saved {
        let mut tabs: Vec<SavedTab> = tabs.take(MAX_TABS).collect();
        tabs.iter_mut().filter(|t| t.url.len() > MAX_URL).for_each(|t| t.url.clear());
        let mut all: usize = tabs.iter().map(|t| t.url.len()).sum();
        while all > MAX_URLS {
            let Some(longest) = tabs.iter_mut().max_by_key(|t| t.url.len()) else { break };
            all -= longest.url.len();
            longest.url.clear();
        }
        // There is nothing that could load by itself.
        tabs.iter_mut().filter(|t| t.url.is_empty()).for_each(|t| t.wake = t.wake.max(Wake::Asked));
        Saved { active: active.min(tabs.len().saturating_sub(1)), tabs, ..Saved::default() }
    }

    /// The tabs of all these windows, the one in front last. Windows without tabs do not count,
    /// and if there are too many it is the last ones that do.
    pub fn join(windows: Vec<SavedWindow>) -> Saved {
        let mut windows: Vec<SavedWindow> = windows.into_iter().filter(|w| !w.tabs.is_empty()).collect();
        windows.drain(..windows.len().saturating_sub(MAX_WINDOWS));
        let (mut shares, mut tabs) = (Vec::new(), Vec::new());
        let mut room = MAX_TABS;
        // The one in front has the first right to the room there is.
        for w in windows.iter_mut().rev() {
            w.tabs.truncate(room);
            room -= w.tabs.len();
        }
        for w in windows.into_iter().filter(|w| !w.tabs.is_empty()) {
            shares.push(Share { tabs: w.tabs.len(), active: w.active.min(w.tabs.len() - 1), place: w.place });
            tabs.extend(w.tabs);
        }
        let active = shares.last().map_or(0, |last| tabs.len() - last.tabs + last.active);
        Saved { windows: shares, ..Saved::of(tabs.into_iter(), active) }
    }

    /// The windows, the one in front last. None if there are no tabs.
    pub fn split(self) -> Vec<SavedWindow> {
        let Saved { mut tabs, windows, active, .. } = self;
        if tabs.is_empty() {
            return Vec::new();
        }
        if windows.is_empty() {
            return vec![SavedWindow { active: active.min(tabs.len() - 1), tabs, place: None }];
        }
        let mut all = Vec::new();
        for share in windows {
            let rest = tabs.split_off(share.tabs.min(tabs.len()));
            let own = std::mem::replace(&mut tabs, rest);
            if !own.is_empty() {
                all.push(SavedWindow { active: share.active.min(own.len() - 1), tabs: own, place: share.place });
            }
        }
        all
    }

    /// Without the tabs that have no address, as those have nothing to come back with.
    pub fn with_addresses(self) -> Saved {
        let mut windows = self.split();
        for w in &mut windows {
            let before = w.tabs.iter().take(w.active).filter(|t| t.url.is_empty()).count();
            w.tabs.retain(|t| !t.url.is_empty());
            w.active = w.active.saturating_sub(before).min(w.tabs.len().saturating_sub(1));
        }
        Saved::join(windows)
    }

    fn group_flags(&self) -> impl Iterator<Item = u8> + '_ {
        self.tabs.iter().enumerate().map(move |(i, tab)| match &tab.group {
            Some(g) if i > 0 && self.tabs[i - 1].group.as_ref().is_some_and(|p| Arc::ptr_eq(p, g)) => CONTINUED,
            Some(_) => GROUPED,
            None if tab.pinned => PINNED,
            None => 0,
        })
    }

    /// The bytes for the pipe, with their length in front.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![0; 4];
        let histories = self.tabs.iter().any(|t| !t.history.is_empty());
        let mut left = HISTORIES;
        out.extend(if histories {
            b"LTL5"
        } else if self.tabs.iter().any(|t| t.group.is_some()) {
            b"LTL4"
        } else {
            MAGIC
        });
        let number = |out: &mut Vec<u8>, n: usize| out.extend((n as u32).to_le_bytes());
        number(&mut out, self.crashes.len());
        self.crashes.iter().for_each(|c| out.extend(c.to_le_bytes()));
        number(&mut out, self.active);
        number(&mut out, self.tabs.len());
        for (t, flag) in self.tabs.iter().zip(self.group_flags()) {
            t.pages.iter().for_each(|p| out.extend(p.to_le_bytes()));
            out.extend([t.wake as u8 | flag, t.led.map_or(0, |l| l + 1)]);
            [t.scroll.0, t.scroll.1].iter().for_each(|v| out.extend(v.to_le_bytes()));
            // Charge the heading against this tab's title budget, keeping MAX_LIST unchanged.
            let mut room = MAX_TITLE;
            if let Some(g) = t.group.as_ref().filter(|_| flag == GROUPED) {
                let name = cut(&g.name, GROUP_NAME);
                out.extend([g.color, u8::from(g.folded)]);
                number(&mut out, name.len());
                out.extend(name.as_bytes());
                room -= name.len() + 6;
            }
            for text in [t.url.as_str(), cut(&t.title, room)] {
                number(&mut out, text.len());
                out.extend(text.as_bytes());
            }
            if histories {
                let bytes = if !t.url.is_empty() && t.history.len() <= left.min(HISTORY) { &t.history[..] } else { &[] };
                number(&mut out, bytes.len());
                out.extend(bytes);
                left -= bytes.len();
            }
        }
        number(&mut out, self.windows.len());
        for w in &self.windows {
            number(&mut out, w.tabs);
            number(&mut out, w.active);
            out.push(u8::from(w.place.is_some()));
            w.place.unwrap_or_default().iter().for_each(|v| out.extend(v.to_le_bytes()));
        }
        let length = (out.len() - 4) as u32;
        out[..4].copy_from_slice(&length.to_le_bytes());
        out
    }

    /// Reads what follows the length. `None` if anything is wrong with it.
    fn parse(bytes: &[u8]) -> Option<Saved> {
        let mut r = Reader(bytes);
        let magic = r.take(4)?;
        let histories = magic == b"LTL5";
        let mut budget = HISTORIES;
        if !histories && magic != b"LTL4" && magic != MAGIC && !BEFORE.iter().any(|b| magic == *b) {
            return None;
        }
        let crashes = r.length(ENOUGH)?;
        let crashes = (0..crashes).map(|_| r.u64()).collect::<Option<Vec<_>>>()?;
        let active = r.u32()? as usize;
        let mut tabs: Vec<SavedTab> = Vec::new();
        for _ in 0..r.length(MAX_TABS)? {
            let pages = [r.u64()?, r.u64()?];
            let &[wake, led] = r.take(2)? else { return None };
            let flag = if histories || magic == b"LTL4" { wake & (GROUPED | CONTINUED) } else { 0 };
            let wake = wake & !flag;
            let (pinned, wake) = (wake & PINNED != 0, wake & !PINNED);
            let wake = *[Wake::Shown, Wake::Asked, Wake::Guilty].get(usize::from(wake))?;
            let mut offset = || r.f32().filter(|v| v.is_finite() && *v >= 0.0);
            let scroll = (offset()?, offset()?);
            let group = match flag {
                0 => None,
                CONTINUED if !pinned => Some(tabs.last()?.group.clone()?),
                GROUPED if !pinned => {
                    let &[color, folded] = r.take(2)? else {
                        return None;
                    };
                    if folded > 1 {
                        return None;
                    }
                    Some(Arc::new(TabGroup {
                        name: r.text(GROUP_NAME)?,
                        color,
                        folded: folded == 1,
                    }))
                }
                _ => return None,
            };
            let url = r.text(MAX_URL)?;
            let title = r.text(MAX_TITLE)?;
            let history = if histories {
                let n = r.length(HISTORY.min(budget))?;
                budget -= n;
                r.take(n)?.to_vec()
            } else {
                Vec::new()
            };
            tabs.push(SavedTab {
                history,
                url,
                title,
                scroll,
                pages,
                wake,
                led: led.checked_sub(1),
                pinned,
                group,
            });
        }
        let mut windows = Vec::new();
        if magic != BEFORE[0] {
            let mut left = tabs.len();
            for _ in 0..r.length(MAX_WINDOWS)? {
                let (count, active) = (r.u32()? as usize, r.u32()? as usize);
                left = left.checked_sub(count).filter(|_| active < count)?;
                let has_place = match r.take(1)? {
                    [0] => false,
                    [1] => true,
                    _ => return None,
                };
                let mut number = || r.f64().filter(|v| v.is_finite());
                let place = [number()?, number()?, number()?, number()?];
                windows.push(Share { tabs: count, active, place: has_place.then_some(place) });
            }
            if left > 0 && !windows.is_empty() {
                return None;
            }
        }
        (r.0.is_empty() && (tabs.is_empty() || active < tabs.len())).then_some(Saved { tabs, windows, active, crashes })
    }

    /// What a new window finds on its standard input; nothing if that is not
    /// what it should be.
    pub fn receive(from: impl Read) -> Saved {
        let mut bytes = Vec::new();
        let read = from.take(MAX_LIST as u64 + 4).read_to_end(&mut bytes);
        let whole = read.is_ok() && bytes.len() >= 4 && bytes[..4] == ((bytes.len() - 4) as u32).to_le_bytes();
        whole.then(|| Saved::parse(&bytes[4..])).flatten().unwrap_or_default()
    }

    /// What is left after a crash at `now`. The second time within a minute, or
    /// if no page is known to have done it, no tab loads before the user asks
    /// for it, and after the third there is nothing any more.
    fn after(mut self, crash: &Crash, now: u64) -> Option<Saved> {
        self.crashes.retain(|&c| c <= now && now - c < MINUTE);
        self.crashes.push(now);
        if self.crashes.len() >= ENOUGH {
            return None;
        }
        let guilty = |t: &SavedTab| crash.culprit.is_some_and(|c| t.pages.contains(&c));
        // If nobody is known, it may be any of them: nobody is blamed, and
        // nobody gets to do it again by itself.
        let all = !self.tabs.iter().any(guilty) || self.crashes.len() + 1 >= ENOUGH;
        for t in &mut self.tabs {
            if guilty(t) {
                t.wake = Wake::Guilty;
            } else if all {
                t.wake = t.wake.max(Wake::Asked);
            }
        }
        Some(self)
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.u32()?))
    }

    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_bits(self.u64()?))
    }

    fn length(&mut self, most: usize) -> Option<usize> {
        Some(self.u32()? as usize).filter(|n| *n <= most)
    }

    fn text(&mut self, most: usize) -> Option<String> {
        let n = self.length(most)?;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
}

// ----- the watcher -----

/// Overwrites what may tell where somebody was.
fn wipe(bytes: &mut Vec<u8>) {
    let all = bytes.capacity();
    bytes.clear();
    bytes.resize(all, 0);
    std::hint::black_box(&bytes[..]);
    bytes.clear();
}

fn has(bytes: &[u8], key: &[u8; KEY]) -> bool {
    bytes.windows(KEY).any(|w| w == key)
}

/// What is left in the pipe when it closes: the last whole list, and what came
/// after it.
fn listen(mut from: impl Read, key: &[u8; KEY]) -> (Vec<u8>, Vec<u8>) {
    let (mut list, mut buffer) = (Vec::new(), Vec::with_capacity(64 << 10));
    let mut piece = [0; 16 << 10];
    let mut broken = false;
    loop {
        let n = match from.read(&mut piece) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if buffer.len() + n > buffer.capacity() {
            // A longer buffer would leave a copy behind.
            let mut longer = Vec::with_capacity((buffer.len() + n) * 2);
            longer.extend_from_slice(&buffer);
            wipe(&mut buffer);
            buffer = longer;
        }
        buffer.extend_from_slice(&piece[..n]);
        while !broken {
            let Some(head) = buffer.first_chunk::<4>() else { break };
            let length = u32::from_le_bytes(*head) as usize;
            if length > MAX_LIST {
                // This may be the record of a crash, whose key looks like
                // anything. After it nothing is a list.
                broken = true;
                break;
            }
            if buffer.len() < 4 + length {
                break;
            }
            // It may have crashed in the middle of a list.
            broken = has(&buffer[..4 + length], key);
            if broken {
                break;
            }
            wipe(&mut list);
            list.extend_from_slice(&buffer[4..4 + length]);
            let rest = buffer.len() - 4 - length;
            buffer.copy_within(4 + length.., 0);
            buffer[rest..].fill(0);
            buffer.truncate(rest);
        }
        if broken && buffer.len() > MAX_LIST * 2 {
            break;
        }
    }
    piece.fill(0);
    std::hint::black_box(&piece[..]);
    (list, buffer)
}

/// The whole of `leanium-watch`: arguments are the key, the program of the
/// window and its arguments. Returns when the window has ended, or was started
/// again.
pub fn watch(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<(), &'static str> {
    lean_sys::close_inherited();
    let key = args.next().and_then(|k| k.into_string().ok()).unwrap_or_default();
    let digits: Option<Vec<u8>> = (0..key.len()).step_by(2).map(|i| u8::from_str_radix(key.get(i..i + 2)?, 16).ok()).collect();
    let key: [u8; KEY] = digits.and_then(|d| d.try_into().ok()).ok_or("started by the browser, not by hand")?;
    let window = args.next().ok_or("no window")?;
    let (mut list, mut rest) = listen(std::io::stdin().lock(), &key);
    let crash = Crash::read(&rest, &key);
    let saved = Saved::parse(&list);
    wipe(&mut list);
    wipe(&mut rest);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
    let Some(crash) = crash else { return Ok(()) };
    let Some(saved) = saved.unwrap_or_default().after(&crash, now) else { return Err("it crashes again and again") };
    let mut bytes = saved.to_bytes();
    let child = Command::new(window).arg(ARGUMENT).args(args).stdin(Stdio::piped()).spawn();
    let sent = child.map_err(|_| "the window does not start").and_then(|mut c| {
        // The end of the pipe is the end of the list.
        c.stdin.take().ok_or("no pipe")?.write_all(&bytes).map_err(|_| "the window does not listen")
    });
    wipe(&mut bytes);
    for mut t in saved.tabs {
        wipe_text(&mut t.url);
        wipe_text(&mut t.title);
        wipe(&mut t.history);
    }
    sent
}

fn wipe_text(text: &mut String) {
    wipe(&mut std::mem::take(text).into_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(url: &str, page: u64) -> SavedTab {
        SavedTab {
            url: url.into(),
            title: format!("Ä {url}"),
            scroll: (0.0, 12.5),
            pages: [page, 0],
            wake: Wake::Shown,
            led: Some(1),
            pinned: page % 2 == 0,
            group: None,
            history: Vec::new(),
        }
    }

    fn saved() -> Saved {
        Saved { tabs: vec![tab("http://a.test/", 5), tab("http://b.test/", 6), tab("about:newtab", 7)], active: 1, crashes: vec![100], ..Saved::default() }
    }

    fn crash(culprit: Option<u64>) -> Crash {
        Crash { signal: 6, culprit }
    }

    #[test]
    fn lists_come_back_as_they_were_or_not_at_all() {
        let bytes = saved().to_bytes();
        assert_eq!(Saved::receive(&bytes[..]), saved());
        for end in 0..bytes.len() {
            assert_eq!(Saved::receive(&bytes[..end]), Saved::default());
            assert_eq!(Saved::parse(&bytes[4..end.max(4)]), None);
        }
        // Whatever is in it, nothing happens but that it is refused.
        let mut n = 7u32;
        for i in 0..bytes.len() * 8 {
            let mut bad = bytes.clone();
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            bad[i / 8] ^= (n >> 24) as u8 | 1;
            let _ = Saved::receive(&bad[..]);
        }
        let mut long = bytes.clone();
        long.push(0);
        assert_eq!(Saved::receive(&long[..]), Saved::default());
    }

    #[test]
    fn limits() {
        // Only the address goes, not the place nor who did it.
        let long = |n: usize| tab(&"x".repeat(n), 6);
        let s = Saved::of([tab("a", 5), long(MAX_URL), long(MAX_URL + 1)].into_iter(), 2);
        assert_eq!((s.tabs.len(), s.active, s.tabs[1].url.len()), (3, 2, MAX_URL));
        assert_eq!(s.tabs[2], SavedTab { url: String::new(), wake: Wake::Asked, ..long(MAX_URL + 1) });
        let s = s.after(&crash(Some(6)), 130).unwrap();
        assert_eq!(s.tabs[2].wake, Wake::Guilty);
        assert_eq!(Saved::receive(&s.to_bytes()[..]).tabs.len(), 3);

        // As much as there can be. The long ones lose most.
        let many = |i: usize| SavedTab { title: "ä".repeat(500), ..tab(&"y".repeat(if i % 9 == 3 { MAX_URL } else { 150 }), 1) };
        let s = Saved::of((0..MAX_TABS + 5).map(many), MAX_TABS + 1);
        assert_eq!((s.tabs.len(), s.active), (MAX_TABS, MAX_TABS - 1));
        assert!(s.tabs.iter().enumerate().all(|(i, t)| i % 9 == 3 || t.url.len() == 150));
        let urls: usize = s.tabs.iter().map(|t| t.url.len()).sum();
        assert!((MAX_URLS - MAX_URL..=MAX_URLS).contains(&urls), "{urls}");
        let bytes = s.to_bytes();
        assert!(bytes.len() < MAX_LIST, "{}", bytes.len());
        assert_eq!(Saved::receive(&bytes[..]).tabs.len(), MAX_TABS);
        assert_eq!(Saved::of(std::iter::empty(), 3), Saved::default());
    }

    #[test]
    fn windows_keep_their_tabs_and_places() {
        let window = |urls: &[&str], active, place| SavedWindow { tabs: urls.iter().map(|u| tab(u, 1)).collect(), active, place };
        let (one, two) = (window(&["http://a.test/", ""], 1, Some([-5.5, 20.0, 900.0, 700.0])), window(&["http://b.test/", "http://c.test/"], 0, None));
        let all = Saved::join(vec![one.clone(), SavedWindow::default(), two.clone()]);
        assert_eq!((all.tabs.len(), all.windows.len(), all.active), (4, 2, 2));
        let back = Saved::receive(&all.to_bytes()[..]);
        assert_eq!(back, all);
        let split = back.split();
        assert_eq!((split.len(), split[0].active, split[0].place), (2, 1, one.place));
        assert_eq!(split[1], two);
        // What has no address goes, also with its window.
        let left = all.with_addresses().split();
        assert_eq!((left[0].tabs.len(), left[0].active, left[1].tabs.len()), (1, 0, 2));
        assert_eq!(Saved::join(vec![window(&[""], 0, None), two.clone()]).with_addresses().split(), [two.clone()]);
        // One window as it always was.
        assert_eq!(saved().split(), [SavedWindow { tabs: saved().tabs, active: 1, place: None }]);
        // Shares that do not fit the tabs are no list.
        for (tabs, active) in [(3, 0), (5, 0), (4, 4)] {
            let bad = Saved { windows: vec![Share { tabs, active, place: None }], ..Saved::join(vec![one.clone(), two.clone()]) };
            assert_eq!(Saved::receive(&bad.to_bytes()[..]), Saved::default(), "{tabs} {active}");
        }
        // Too much of everything: the window in front keeps most.
        let many = |n: usize| SavedWindow { tabs: vec![tab("x", 1); n], active: n - 1, place: None };
        let all = Saved::join((0..MAX_WINDOWS + 3).map(|_| many(1)).chain([many(MAX_TABS)]).collect());
        assert_eq!((all.tabs.len(), all.windows.len(), all.active), (MAX_TABS, 1, MAX_TABS - 1));
        assert_eq!(Saved::join((0..MAX_WINDOWS + 3).map(|_| many(1)).collect()).windows.len(), MAX_WINDOWS);
    }

    #[test]
    fn a_list_from_before_there_were_windows() {
        let mut old = saved().to_bytes();
        // The number of windows, which is 0, was not there.
        old.truncate(old.len() - 4);
        let length = (old.len() - 4) as u32;
        old[..4].copy_from_slice(&length.to_le_bytes());
        old[4..8].copy_from_slice(BEFORE[0]);
        assert_eq!(Saved::receive(&old[..]), saved());
    }

    #[test]
    fn who_stays_asleep() {
        let wake = |s: Option<Saved>| s.unwrap().tabs.iter().map(|t| t.wake).collect::<Vec<_>>();
        let first = Saved { crashes: vec![], ..saved() };
        use Wake::*;
        assert_eq!(wake(first.clone().after(&crash(Some(5)), 130)), [Guilty, Shown, Shown]);
        // Nobody is known: a thread without a page, or a page that is gone.
        assert_eq!(wake(first.clone().after(&crash(None), 130)), [Asked, Asked, Asked]);
        assert_eq!(wake(first.clone().after(&crash(Some(99)), 130)), [Asked, Asked, Asked]);
        // One that was guilty before stays so.
        let mut again = first;
        again.tabs[2].wake = Guilty;
        assert_eq!(wake(again.after(&crash(None), 130)), [Asked, Asked, Guilty]);
        // The second within a minute, and the third.
        let second = saved().after(&crash(Some(5)), 130).unwrap();
        assert_eq!(wake(Some(second.clone())), [Guilty, Asked, Asked]);
        assert_eq!(second.clone().after(&crash(None), 140), None);
        let later = second.after(&crash(None), 189).unwrap();
        assert_eq!(later.crashes, [130, 189]);
        assert_eq!(wake(saved().after(&crash(Some(5)), 500)), [Guilty, Shown, Shown]);
    }

    #[test]
    fn the_last_whole_list_counts() {
        let (first, second) = (saved().to_bytes(), Saved { active: 2, ..saved() }.to_bytes());
        let key = *b"0123456789abcdef";
        let end = [&key[..], &[1; 80]].concat();
        for cut in [0, 3, 50] {
            let all = [&first[..], &second[..], &first[..cut], &end[..]].concat();
            let (list, rest) = listen(&all[..], &key);
            assert_eq!(list, second[4..]);
            assert!(rest.ends_with(&end));
        }
        // The rest of a list may even come after it.
        let all = [&first[..], &second[..20], &end[..], &second[20..]].concat();
        let (list, rest) = listen(&all[..], &key);
        assert!(list == first[4..] && has(&rest, &key));
        assert_eq!(listen(&b""[..], &key), (vec![], vec![]));
    }
}
