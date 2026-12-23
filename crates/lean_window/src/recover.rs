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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lean_sys::{Crash, KEY};

/// First argument of a window that finds a list on its standard input. No
/// variable of the environment, as other programs would inherit that.
pub const ARGUMENT: &str = "--recovered";
/// Crashes count together within this time.
const MINUTE: u64 = 60;
/// After so many of them the window does not come back.
const ENOUGH: usize = 3;
const MAX_TABS: usize = 200;
const MAX_URL: usize = 2048;
const MAX_TITLE: usize = 200;
/// Bytes of a list.
const MAX_LIST: usize = 1 << 20;
/// First bytes of a list, with the version.
const MAGIC: &[u8; 4] = b"LTL1";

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

/// A tab, as far as it comes back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedTab {
    /// Its address.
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
}

/// All of a window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    /// Its tabs from left to right.
    pub tabs: Vec<SavedTab>,
    /// The one in front.
    pub active: usize,
    /// When it has crashed, in seconds since 1970: within the last minute.
    pub crashes: Vec<u64>,
}

fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Saved {
    /// Adds a tab, unless there are too many or its address is too long.
    pub fn add(&mut self, tab: SavedTab, active: bool) {
        if self.tabs.len() < MAX_TABS && tab.url.len() <= MAX_URL {
            if active {
                self.active = self.tabs.len();
            }
            self.tabs.push(tab);
        }
    }

    /// The bytes for the pipe, with their length in front.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![0; 4];
        out.extend(MAGIC);
        let number = |out: &mut Vec<u8>, n: usize| out.extend((n as u32).to_le_bytes());
        number(&mut out, self.crashes.len());
        self.crashes.iter().for_each(|c| out.extend(c.to_le_bytes()));
        number(&mut out, self.active);
        number(&mut out, self.tabs.len());
        for t in &self.tabs {
            t.pages.iter().for_each(|p| out.extend(p.to_le_bytes()));
            out.extend([t.wake as u8, t.led.map_or(0, |l| l + 1)]);
            [t.scroll.0, t.scroll.1].iter().for_each(|v| out.extend(v.to_le_bytes()));
            for text in [t.url.as_str(), cut(&t.title, MAX_TITLE)] {
                number(&mut out, text.len());
                out.extend(text.as_bytes());
            }
        }
        let length = (out.len() - 4) as u32;
        out[..4].copy_from_slice(&length.to_le_bytes());
        out
    }

    /// Reads what follows the length. `None` if anything is wrong with it.
    fn parse(bytes: &[u8]) -> Option<Saved> {
        let mut r = Reader(bytes);
        if r.take(4)? != MAGIC {
            return None;
        }
        let crashes = r.length(ENOUGH)?;
        let crashes = (0..crashes).map(|_| r.u64()).collect::<Option<Vec<_>>>()?;
        let active = r.u32()? as usize;
        let mut tabs = Vec::new();
        for _ in 0..r.length(MAX_TABS)? {
            let pages = [r.u64()?, r.u64()?];
            let &[wake, led] = r.take(2)? else { return None };
            let wake = *[Wake::Shown, Wake::Asked, Wake::Guilty].get(usize::from(wake))?;
            let mut offset = || r.f32().filter(|v| v.is_finite() && *v >= 0.0);
            let scroll = (offset()?, offset()?);
            let url = r.text(MAX_URL)?;
            let title = r.text(MAX_TITLE)?;
            tabs.push(SavedTab { url, title, scroll, pages, wake, led: led.checked_sub(1) });
        }
        (r.0.is_empty() && (tabs.is_empty() || active < tabs.len())).then_some(Saved { tabs, active, crashes })
    }

    /// What a new window finds on its standard input; nothing if that is not
    /// what it should be.
    pub fn receive(from: impl Read) -> Saved {
        let mut bytes = Vec::new();
        let read = from.take(MAX_LIST as u64 + 4).read_to_end(&mut bytes);
        let whole = read.is_ok() && bytes.len() >= 4 && bytes[..4] == ((bytes.len() - 4) as u32).to_le_bytes();
        whole.then(|| Saved::parse(&bytes[4..])).flatten().unwrap_or_default()
    }

    /// What is left after a crash at `now`. The second time within a
    /// minute even the tab in front stays asleep, and after the third there is
    /// nothing any more.
    fn after(mut self, crash: &Crash, now: u64) -> Option<Saved> {
        self.crashes.retain(|&c| c <= now && now - c < MINUTE);
        self.crashes.push(now);
        if self.crashes.len() >= ENOUGH {
            return None;
        }
        let has = |t: &SavedTab, name: u64| name != 0 && t.pages.contains(&name);
        let guilty = |t: &SavedTab| match crash.culprit {
            Some(c) => has(t, c),
            None => crash.busy.iter().any(|&b| has(t, b)),
        };
        let found = self.tabs.iter().any(guilty);
        let active = self.active;
        for (i, t) in self.tabs.iter_mut().enumerate() {
            // If nobody is known, it was probably what the user looked at.
            if guilty(t) || !found && i == active {
                t.wake = Wake::Guilty;
            }
        }
        if self.crashes.len() + 1 >= ENOUGH {
            if let Some(t) = self.tabs.get_mut(active) {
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
        SavedTab { url: url.into(), title: format!("Ä {url}"), scroll: (0.0, 12.5), pages: [page, 0], wake: Wake::Shown, led: Some(1) }
    }

    fn saved() -> Saved {
        Saved { tabs: vec![tab("http://a.test/", 5), tab("http://b.test/", 6), tab("about:newtab", 7)], active: 1, crashes: vec![100] }
    }

    fn crash(culprit: Option<u64>, busy: &[u64]) -> Crash {
        let mut all = [0; 8];
        all[..busy.len()].copy_from_slice(busy);
        Crash { signal: 6, culprit, busy: all }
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
        let mut s = Saved::default();
        s.add(tab(&"x".repeat(MAX_URL + 1), 1), true);
        assert!(s.tabs.is_empty());
        for i in 0..MAX_TABS + 5 {
            s.add(SavedTab { title: "ä".repeat(500), ..tab(&"y".repeat(MAX_URL), 1) }, i == 3);
        }
        assert_eq!((s.tabs.len(), s.active), (MAX_TABS, 3));
        let bytes = s.to_bytes();
        assert!(bytes.len() < MAX_LIST);
        assert_eq!(Saved::receive(&bytes[..]).tabs.len(), MAX_TABS);
    }

    #[test]
    fn who_stays_asleep() {
        let wake = |s: Option<Saved>| s.unwrap().tabs.iter().map(|t| t.wake).collect::<Vec<_>>();
        let first = Saved { crashes: vec![], ..saved() };
        use Wake::*;
        assert_eq!(wake(first.clone().after(&crash(Some(5), &[5, 6]), 130)), [Guilty, Shown, Shown]);
        assert_eq!(wake(first.clone().after(&crash(None, &[5, 7]), 130)), [Guilty, Shown, Guilty]);
        assert_eq!(wake(first.clone().after(&crash(None, &[]), 130)), [Shown, Guilty, Shown]);
        assert_eq!(wake(first.after(&crash(Some(99), &[5]), 130)), [Shown, Guilty, Shown]);
        // The second within a minute, and the third.
        let second = saved().after(&crash(Some(5), &[]), 130).unwrap();
        assert_eq!(wake(Some(second.clone())), [Guilty, Asked, Shown]);
        assert_eq!(second.clone().after(&crash(None, &[]), 140), None);
        let later = second.after(&crash(None, &[]), 189).unwrap();
        assert_eq!(later.crashes, [130, 189]);
        assert_eq!(wake(saved().after(&crash(Some(5), &[]), 500)), [Guilty, Shown, Shown]);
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
