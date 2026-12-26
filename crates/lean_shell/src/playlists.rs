//! The lists of HTTP Live Streaming (RFC 8216): one of the qualities that there
//! are, and one of the pieces of each. Every line comes from the server: numbers
//! and counts have limits, and only addresses of the web are taken. What the
//! lists name is requested through the same gate as all else.

use std::cell::Cell;
use std::sync::Arc;

use lean_ipc::act::MAX_URL;
use lean_style::Url;

use crate::held::Held;
use crate::stream::HELD;

/// What every list begins with.
pub(crate) const MARK: &[u8] = b"#EXTM3U";
/// The longest list, and the most entries of one: enough for a stream that lets one go back a
/// whole day, in pieces of a second.
pub(crate) const MAX_LIST: usize = 16 << 20;
const MAX_PIECES: usize = 100_000;
/// The most that all addresses of a list take. A list has only the ends of them, but each is
/// kept as a whole.
const MAX_NAMES: usize = 32 << 20;
const MAX_VARIANTS: usize = 200;
/// Seconds of a piece, and of all.
const MAX_LONG: f64 = 3600.0;
const SECOND: f64 = 1e6;

#[derive(Debug)]
pub(crate) enum Playlist {
    Master(Master),
    Pieces(Pieces),
}

/// The same film in several qualities.
#[derive(Debug)]
pub(crate) struct Master {
    pub variants: Vec<Variant>,
    pub sounds: Vec<Rendition>,
    /// The room of all this.
    pub room: Held,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Variant {
    pub url: String,
    /// Bits in a second, at most.
    pub rate: u64,
    pub size: Option<(u32, u32)>,
    /// In small letters.
    pub codecs: Option<String>,
    /// The group of [`Rendition`]s that its sound is in.
    pub sound: Option<String>,
}

/// Sound that comes on its own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Rendition {
    pub group: String,
    /// `None` if it is with the pictures.
    pub url: Option<String>,
    /// To be taken if nobody chooses, or at least good for that.
    pub usual: bool,
    pub automatic: bool,
}

/// The pieces of one quality, in order.
#[derive(Debug)]
pub(crate) struct Pieces {
    /// About how long each is, in microseconds.
    pub target: i64,
    pub pieces: Vec<Piece>,
    /// Nothing will be added.
    pub ends: bool,
    /// The room of all this, in what all players share.
    pub room: Held,
}

/// A part of a file, or all of it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Place {
    pub url: String,
    /// The first and the last byte.
    pub range: Option<(u64, u64)>,
}

#[derive(Clone, Debug)]
pub(crate) struct Piece {
    pub place: Place,
    /// In microseconds; the start is counted from the first piece of the list.
    pub start: i64,
    pub long: i64,
    /// By which it is known in every list of the stream.
    pub number: u64,
    /// Changes where the times inside begin anew.
    pub stretch: u64,
    pub lock: Lock,
    /// What comes before it, for pieces of MP4.
    pub head: Option<Arc<Head>>,
    /// The server says that it has none.
    pub missing: bool,
    /// When it was, in microseconds since 1970, if the list says so of it or one before.
    pub date: Option<i64>,
}

impl Piece {
    pub fn end(&self) -> i64 {
        self.start.saturating_add(self.long)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Head {
    pub place: Place,
    pub lock: Lock,
}

/// How something is locked.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Lock {
    Open,
    /// AES-128 as a whole: where the key is, and what it begins with.
    Whole(Arc<String>, [u8; 16]),
    /// In a way that is not opened here.
    Other,
}

/// The attributes of a line: names, and values without their quotes.
fn attributes(mut text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    while let Some((name, rest)) = text.split_once('=') {
        let (value, after) = match rest.strip_prefix('"') {
            Some(quoted) => match quoted.split_once('"') {
                Some((value, after)) => (value, after.strip_prefix(',').unwrap_or(after)),
                None => (quoted, ""),
            },
            None => rest.split_once(',').unwrap_or((rest, "")),
        };
        out.push((name.trim(), value.trim()));
        if out.len() >= 64 {
            break;
        }
        text = after;
    }
    out
}

fn get<'a>(all: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    all.iter().find(|a| a.0 == name).map(|a| a.1)
}

/// `length@first`; without the second part it goes on after `next`.
fn range(text: &str, next: u64) -> Option<(u64, u64)> {
    let (length, first) = match text.trim().split_once('@') {
        Some((length, first)) => (length, first.trim().parse().ok()?),
        None => (text.trim(), next),
    };
    let length: u64 = length.trim().parse().ok().filter(|&n| n > 0)?;
    Some((first, first.checked_add(length - 1)?))
}

/// A date as ISO 8601 has it, in microseconds since 1970.
fn date(text: &str) -> Option<i64> {
    let (day, time) = text.trim().split_once('T')?;
    let mut parts = day.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let (clock, zone) = time.split_at(time.find(['Z', 'z', '+', '-']).unwrap_or(time.len()));
    let mut parts = clock.splitn(3, ':');
    let (hour, minute): (i64, i64) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    let second: f64 = parts.next().map_or(Some(0.0), |s| s.parse().ok())?;
    let ahead = match zone.chars().next() {
        None | Some('Z' | 'z') => 0,
        Some(sign) => {
            let digits: String = zone.chars().skip(1).filter(|c| *c != ':').collect();
            let n: i64 = digits.parse().ok().filter(|_| digits.len() <= 4)?;
            let minutes = if digits.len() <= 2 { n * 60 } else { n / 100 * 60 + n % 100 };
            if sign == '-' { -minutes } else { minutes }
        }
    };
    let fits = (1970..10_000).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day);
    if !fits || !(0..=24).contains(&hour) || !(0..60).contains(&minute) || !(0.0..=60.0).contains(&second) {
        return None;
    }
    // The year begins in March, so that the odd day is its last.
    let year = year - i64::from(month <= 2);
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (153 * ((month + 9) % 12) + 2) / 5 + day - 719_469;
    Some(((days * 24 + hour) * 60 + minute - ahead) * 60_000_000 + (second * SECOND) as i64)
}

/// A number of 16 bytes, as `0x` and its digits.
fn start(text: &str) -> Option<[u8; 16]> {
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))?;
    let short = (1..=32).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_hexdigit());
    let n = u128::from_str_radix(digits, 16).ok().filter(|_| short)?;
    Some(n.to_be_bytes())
}

/// A lock as a line says it: the key, and with what all begins, if it says so.
#[derive(Clone)]
enum Told {
    Open,
    Whole(Arc<String>, Option<[u8; 16]>),
    Other,
}

impl Told {
    fn for_piece(&self, number: u64) -> Lock {
        match self {
            Told::Open => Lock::Open,
            Told::Whole(url, start) => Lock::Whole(url.clone(), start.unwrap_or(u128::from(number).to_be_bytes())),
            Told::Other => Lock::Other,
        }
    }
}

/// Reads a list that came from `base`. `None` for what is none, or is damaged, or if there is no
/// room for it.
pub(crate) fn read(text: &str, base: &str) -> Option<Playlist> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let base = Url::parse(base).ok()?;
    let names = Cell::new(0usize);
    let link = |to: &str| {
        let url = base.join(to.trim()).ok()?;
        names.set(names.get().saturating_add(url.as_str().len()));
        let fits = url.as_str().len() <= MAX_URL && names.get() <= MAX_NAMES;
        (fits && matches!(url.scheme(), "http" | "https")).then(|| String::from(url))
    };
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if !lines.next()?.starts_with("#EXTM3U") {
        return None;
    }
    let is_master = text.contains("#EXT-X-STREAM-INF:");
    if is_master {
        let mut all = master(lines, &link)?;
        // The rest of it is words of the text.
        return all.room.grow_to(names.get().saturating_add(text.len())).then_some(Playlist::Master(all));
    }

    let mut out = Pieces { target: 0, pieces: Vec::new(), ends: false, room: HELD.share() };
    let (mut number, mut stretch) = (0u64, 0u64);
    let (mut lock, mut head) = (Told::Open, None);
    let (mut long, mut part, mut missing) = (None, None, false);
    // Of the last piece, for those that go on after it.
    let mut last: (String, u64) = Default::default();
    let mut total = 0i64;
    let mut now = None;
    for line in lines {
        let Some(tag) = line.strip_prefix("#EXT") else {
            if line.starts_with('#') {
                continue;
            }
            // Without a length it is none that can be played.
            let Some(long) = long.take() else { continue };
            let url = link(line)?;
            let next = if last.0 == url { last.1 } else { 0 };
            let range = match part.take() {
                Some(told) => Some(range(told, next)?),
                None => None,
            };
            last = (url.clone(), range.map_or(0, |r| r.1.saturating_add(1)));
            let all = (out.pieces.len() + 1).saturating_mul(size_of::<Piece>()).saturating_add(names.get());
            if out.pieces.len() >= MAX_PIECES || !out.room.grow_to(all) {
                return None;
            }
            out.pieces.push(Piece {
                place: Place { url, range },
                start: total,
                long,
                number,
                stretch,
                lock: lock.for_piece(number),
                head: head.clone(),
                missing: std::mem::take(&mut missing),
                date: now,
            });
            now = now.map(|at: i64| at.saturating_add(long));
            total = total.saturating_add(long);
            number = number.checked_add(1)?;
            continue;
        };
        let (name, value) = tag.split_once(':').unwrap_or((tag, ""));
        match name {
            "INF" => {
                let seconds: f64 = value.split(',').next()?.trim().parse().ok()?;
                long = Some((seconds.clamp(0.0, MAX_LONG) * SECOND) as i64).filter(|_| seconds.is_finite());
            }
            "-X-TARGETDURATION" => {
                let seconds: f64 = value.trim().parse().ok()?;
                out.target = (seconds.clamp(0.0, MAX_LONG) * SECOND) as i64;
            }
            "-X-MEDIA-SEQUENCE" => number = value.trim().parse().ok()?,
            "-X-DISCONTINUITY-SEQUENCE" => stretch = value.trim().parse().ok()?,
            "-X-DISCONTINUITY" => stretch = stretch.checked_add(1)?,
            "-X-BYTERANGE" => part = Some(value),
            "-X-GAP" => missing = true,
            "-X-PROGRAM-DATE-TIME" => now = date(value),
            "-X-ENDLIST" => out.ends = true,
            "-X-KEY" => {
                let all = attributes(value);
                let usual = get(&all, "KEYFORMAT").is_none_or(|f| f == "identity");
                lock = match get(&all, "METHOD") {
                    Some("NONE") => Told::Open,
                    Some("AES-128") if usual => {
                        let first = match get(&all, "IV") {
                            Some(told) => Some(start(told)?),
                            None => None,
                        };
                        Told::Whole(Arc::new(link(get(&all, "URI")?)?), first)
                    }
                    _ => Told::Other,
                };
            }
            "-X-MAP" => {
                let all = attributes(value);
                let range = match get(&all, "BYTERANGE") {
                    Some(told) => Some(range(told, 0)?),
                    None => None,
                };
                let place = Place { url: link(get(&all, "URI")?)?, range };
                head = Some(Arc::new(Head { place, lock: lock.for_piece(number) }));
            }
            _ => {}
        }
    }
    if out.target <= 0 {
        out.target = out.pieces.iter().map(|p| p.long).max().unwrap_or(0);
    }
    out.target = out.target.max(500_000);
    Some(Playlist::Pieces(out))
}

fn master<'a>(lines: impl Iterator<Item = &'a str>, link: &dyn Fn(&str) -> Option<String>) -> Option<Master> {
    let mut out = Master { variants: Vec::new(), sounds: Vec::new(), room: HELD.share() };
    let mut next: Option<Variant> = None;
    for line in lines {
        if let Some(value) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let all = attributes(value);
            let size = get(&all, "RESOLUTION").and_then(|r| {
                let (w, h) = r.split_once(['x', 'X'])?;
                Some((w.parse().ok()?, h.parse().ok()?))
            });
            next = Some(Variant {
                url: String::new(),
                rate: get(&all, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0),
                size,
                codecs: get(&all, "CODECS").map(str::to_ascii_lowercase),
                sound: get(&all, "AUDIO").map(str::to_owned),
            });
        } else if let Some(value) = line.strip_prefix("#EXT-X-MEDIA:") {
            let all = attributes(value);
            let is = |name: &str| get(&all, name) == Some("YES");
            if get(&all, "TYPE") == Some("AUDIO") && out.sounds.len() < MAX_VARIANTS {
                out.sounds.push(Rendition {
                    group: get(&all, "GROUP-ID")?.to_owned(),
                    url: match get(&all, "URI") {
                        Some(to) => Some(link(to)?),
                        None => None,
                    },
                    usual: is("DEFAULT"),
                    automatic: is("AUTOSELECT"),
                });
            }
        } else if !line.starts_with('#') {
            // An address that nobody described is left out.
            let Some(variant) = next.take() else { continue };
            if out.variants.len() < MAX_VARIANTS {
                out.variants.push(Variant { url: link(line)?, ..variant });
            }
        }
    }
    (!out.variants.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(text: &str) -> Pieces {
        match read(text, "https://a.test/x/list.m3u8") {
            Some(Playlist::Pieces(list)) => list,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pieces_with_all_that_they_can_have() {
        let list = pieces(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-DISCONTINUITY-SEQUENCE:2\n\
             #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"100@0\"\n#EXTINF:6.0,title, with a comma\n#EXT-X-BYTERANGE:50@100\nall.mp4\n\
             #EXTINF:5.5,\n#EXT-X-BYTERANGE:60\nall.mp4\r\n\
             #EXT-X-DISCONTINUITY\n#EXT-X-KEY:METHOD=AES-128,URI=\"/key?a=1,2\"\n#EXTINF:4,\n//b.test/three.ts\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"/key\",IV=0x0000000000000000000000000000000a\n#EXTINF:4,\n4.ts\n\
             #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n#EXT-X-GAP\n#EXTINF:4,\n5.ts\n\
             #EXT-X-KEY:METHOD=NONE\n#EXTINF:4,\n6.ts\n#EXT-X-ENDLIST\n",
        );
        assert!(list.ends && list.target == 6_000_000 && list.pieces.len() == 6);
        let [one, two, three, four, five, six] = &list.pieces[..] else { panic!() };
        assert_eq!((one.number, one.stretch, one.start, one.long), (7, 2, 0, 6_000_000));
        assert_eq!(one.place, Place { url: "https://a.test/x/all.mp4".into(), range: Some((100, 149)) });
        assert_eq!(two.place.range, Some((150, 209)));
        assert_eq!(one.head.as_ref().unwrap().place, Place { url: "https://a.test/x/init.mp4".into(), range: Some((0, 99)) });
        assert_eq!((three.stretch, three.start, &three.place.url[..]), (3, 11_500_000, "https://b.test/three.ts"));
        let Lock::Whole(key, start) = &three.lock else { panic!() };
        assert_eq!((&key[..], start[15], start[14]), ("https://a.test/key?a=1,2", 9, 0));
        assert!(matches!(&four.lock, Lock::Whole(_, start) if start[15] == 10));
        assert!(five.lock == Lock::Other && five.missing && six.lock == Lock::Open && !six.missing);
    }

    #[test]
    fn qualities() {
        let text = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Deutsch\",DEFAULT=YES,AUTOSELECT=YES,URI=\"de.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"x\",URI=\"s.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1280000,RESOLUTION=640x360,CODECS=\"avc1.4D401E,mp4a.40.2\",AUDIO=\"a\"\nlow.m3u8\n\
            #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"i.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=5000000\nhttps://b.test/high.m3u8\n";
        let Some(Playlist::Master(all)) = read(text, "http://a.test/m.m3u8") else { panic!() };
        assert_eq!(all.variants.len(), 2);
        assert_eq!(all.variants[0].size, Some((640, 360)));
        assert_eq!(all.variants[0].codecs.as_deref(), Some("avc1.4d401e,mp4a.40.2"));
        assert_eq!(all.variants[1].url, "https://b.test/high.m3u8");
        assert_eq!(all.sounds.len(), 1);
        assert!(all.sounds[0].usual && all.sounds[0].url.as_deref() == Some("http://a.test/de.m3u8"));
    }

    #[test]
    fn dates() {
        assert_eq!(date("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(date("2000-02-29T12:30:01.5Z"), Some(951_827_401_500_000));
        for same in ["2026-12-26T01:00:00+01:00", "2026-12-26T01:00:00.000+0100", "2026-12-25T19:00-05", " 2026-12-26T00:00:00"] {
            assert_eq!(date(same), Some(1_798_243_200_000_000), "{same}");
        }
        for bad in ["", "T", "2026-12-26", "2026-13-01T00:00:00Z", "2026-12-26T00:00:nanZ", "2026-12-26T00:00:00+99999999999999999", "9999999999999999-1-1T0:0Z"] {
            assert_eq!(date(bad), None, "{bad}");
        }
        let list = pieces("#EXTM3U\n#EXTINF:2,\n1.ts\n#EXT-X-PROGRAM-DATE-TIME:1970-01-01T00:00:10Z\n#EXTINF:2,\n2.ts\n#EXTINF:2,\n3.ts\n");
        assert_eq!(list.pieces.iter().map(|p| p.date).collect::<Vec<_>>(), [None, Some(10_000_000), Some(12_000_000)]);
    }

    #[test]
    fn addresses_take_room() {
        // Short names in a list whose own address is long.
        let many = format!("#EXTM3U\n{}", "#EXTINF:1,\na\n".repeat(1000));
        let base = |long: usize| format!("https://a.test/{}/l.m3u8", "x".repeat(long));
        assert!(read(&many, &base(100)).is_some());
        assert!(read(&many, &base(60_000)).is_none(), "60 MB of a few KB");
        let one = "#EXTM3U\n#EXTINF:1,\na\n";
        assert!(read(one, &base(60_000)).is_some() && read(one, &base(70_000)).is_none());
        assert!(read("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\na\n", &base(70_000)).is_none());
        // A day in pieces of two seconds, with signed names and dates.
        let piece = format!("#EXT-X-PROGRAM-DATE-TIME:2026-12-26T00:00:00.000Z\n#EXTINF:2.000,\n{}.ts\n", "s".repeat(250));
        let day = format!("#EXTM3U\n{}", piece.repeat(43_200));
        assert!(day.len() <= MAX_LIST);
        let list = pieces(&day);
        assert_eq!((list.pieces.len(), list.pieces[43_199].end()), (43_200, 86_400_000_000));
        assert!(list.room.bytes() > 43_200 * 250);
    }

    #[test]
    fn only_the_web_and_only_lists() {
        for bad in ["", "hello", "#EXTM3U\n#EXTINF:1,\nfile:///etc/passwd\n", "#EXTM3U\n#EXTINF:1,\njavascript:1\n", "#EXTM3U\n#EXTINF:x,\n1.ts\n", "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n"] {
            assert!(read(bad, "https://a.test/").is_none(), "{bad}");
        }
        // Numbers that are far too large have limits.
        let list = pieces("#EXTM3U\n#EXTINF:1e300,\n1.ts\n#EXTINF:-5,\n2.ts\n");
        assert_eq!((list.pieces[0].long, list.pieces[1].long), (3_600_000_000, 0));
        assert!(read("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:18446744073709551615\n#EXTINF:1,\n1.ts\n", "https://a.test/").is_none());
        assert!(read("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:0@5\n1.ts\n", "https://a.test/").is_none());
    }
}
