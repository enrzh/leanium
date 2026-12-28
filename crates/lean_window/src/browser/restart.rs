//! History beside the current address. Document and script state numbers
//! belong to the old process and must never match a live page.
use super::{again, CacheMode, Entry, History, Kind, Tab, SPACES};
use crate::recover::HISTORY;
use lean_ipc::{Reader, Writer};
use lean_style::Url;

const EACH_WAY: usize = 20;
const URL: usize = 8192;
const DRAFT: usize = 32 << 10;

fn ordinary(url: &str) -> bool {
    url.len() <= URL
        && Url::parse(url).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.username().is_empty()
                && u.password().is_none()
        })
}

pub(super) fn save(tab: &Tab, cleared: Option<std::time::Instant>) -> Vec<u8> {
    let h = &tab.history;
    let (at, forward) = match tab.loading.as_ref().map(|l| l.kind) {
        Some(Kind::Traverse(i)) => (i, true),
        Some(Kind::New) if h.current().is_some_and(|e| e.url != tab.url()) => {
            (h.position() + 1, false)
        }
        _ => (h.position(), true),
    };
    let here = h
        .recoverable(at, cleared)
        .filter(|e| e.url == tab.url() && !e.posted && ordinary(&e.url));
    let draft = here.map_or(&[][..], |e| e.drafts.as_ref());
    let mut room = HISTORY.saturating_sub(16 + draft.len());
    let mut side = |step: isize| {
        let mut entries = Vec::new();
        for distance in 1..=EACH_WAY {
            let Some(i) = h.offset(at, step * distance as isize) else {
                break;
            };
            let Some(e) = h.recoverable(i, cleared) else {
                break;
            };
            if e.posted || !ordinary(&e.url) {
                break;
            }
            let led = if let Some(by) = &e.initiator {
                let Some(space) = SPACES.iter().position(|s| *s == by.space) else {
                    break;
                };
                if by.sandbox.is_some() {
                    break;
                }
                1 + space as u8
            } else {
                0
            };
            // Scripts can echo a password into the title. A historical
            // destination gets its title again when it loads.
            let cost = 32 + e.url.len();
            if room < cost {
                break;
            }
            room -= cost;
            let fields = if e.drafts.len() <= room {
                e.drafts.as_ref()
            } else {
                &[]
            };
            room -= fields.len();
            entries.push((e, led, fields));
        }
        entries
    };
    let back = side(-1);
    let next = if forward { side(1) } else { Vec::new() };
    if back.is_empty() && next.is_empty() && draft.is_empty() {
        return Vec::new();
    }
    let mut out = Writer::default();
    out.bytes(draft);
    for list in [back, next] {
        out.list(&list, |w, (e, led, fields)| {
            w.text(&e.url);
            w.u8(*led);
            w.f32(e.scroll.0);
            w.f32(e.scroll.1);
            w.bytes(fields);
        });
    }
    out.finish()
}

fn entry(r: &mut Reader<'_>) -> Result<Entry, lean_ipc::Fault> {
    use lean_ipc::Fault;
    let url = r.text(URL, "address")?.to_owned();
    let space = match r.u8()? {
        0 => None,
        n => Some(
            *SPACES
                .get(usize::from(n - 1))
                .ok_or(Fault::Value("initiator"))?,
        ),
    };
    let scroll = (r.f32()?, r.f32()?);
    if !ordinary(&url)
        || ![scroll.0, scroll.1]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0)
    {
        return Err(Fault::Value("visit"));
    }
    let initiator = again(url.clone(), space, None, CacheMode::Default).initiator;
    if space.is_some() && initiator.is_none() {
        return Err(Fault::Value("address"));
    }
    Ok(Entry {
        url,
        title: String::new(),
        scroll,
        initiator,
        posted: false,
        document: 0,
        state: 0,
        drafts: r.bytes(DRAFT, "draft")?.into(),
    })
}

pub(super) fn restore(mut here: Entry, bytes: &[u8]) -> History {
    let read = || {
        let mut r = Reader::new(bytes);
        let draft = r.bytes(DRAFT, "draft").ok()?;
        let back = r.list(EACH_WAY, "back", entry).ok()?;
        let next = r.list(EACH_WAY, "forward", entry).ok()?;
        r.finish().ok()?;
        Some((draft, back, next))
    };
    let mut history = History::default();
    if let Some((draft, back, next)) = read() {
        if ordinary(&here.url) {
            here.drafts = draft.into();
        }
        let at = back.len();
        for e in back.into_iter().rev().chain([here]).chain(next) {
            history.push(e);
        }
        history.go_to(at);
    } else {
        history.push(here);
    }
    history
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recover::{Saved, SavedTab};

    #[test]
    fn restart_preserves_both_directions_and_their_initiators() {
        let mut tab = Tab::asleep(SavedTab {
            url: "https://a.test/b".into(),
            ..Default::default()
        });
        let mut e = tab.history.current().unwrap().clone();
        e.url = "https://a.test/a".into();
        e.title = "echoed secret".into();
        e.scroll = (0., 42.);
        e.initiator = again(e.url.clone(), Some(SPACES[2]), None, CacheMode::Default).initiator;
        tab.history = History::default();
        for page in ["a", "b", "c"] {
            e.url = format!("https://a.test/{page}");
            e.drafts = page.as_bytes().into();
            tab.history.push(e.clone());
        }
        tab.history.go_to(1);
        let mut saved = tab.save();
        saved.history = save(&tab, None);
        assert!(save(&tab, Some(std::time::Instant::now())).is_empty());
        let bytes = Saved::of([saved].into_iter(), 0).to_bytes();
        assert!(!bytes.windows(6).any(|w| w == b"secret"));
        let mut h = Tab::asleep(Saved::receive(&bytes[..]).tabs.pop().unwrap()).history;
        assert_eq!(h.position(), 1);
        assert_eq!(&*h.current().unwrap().drafts, b"b");
        let a = h.go_to(0).unwrap();
        assert_eq!(a.url, "https://a.test/a");
        assert_eq!(a.scroll.1, 42.);
        assert_eq!(a.initiator.as_ref().unwrap().space, SPACES[2]);
        assert_eq!(&*h.go_to(2).unwrap().drafts, b"c");
        assert_eq!(restore(e, b"broken").len(), 1);
    }
}
