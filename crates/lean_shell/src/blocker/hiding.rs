//! The style sheet of the browser that hides what lists name in a document.
//!
//! The selectors for its site are in it from the start. A general one costs every element a
//! little, and lists have tens of thousands, so one is only added once its class, id or attribute
//! is in the document. The document keeps each such name once (`lean_dom::Atom`), and new ones
//! come behind the old ones, so looking for them again after a change costs nothing if there are
//! none.
//!
//! In the process of a page the browser is asked: at first with a filter for an answer that says
//! for which names it is worth asking.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lean_dom::Document;
use lean_net::Profile;

use super::table::{name_of, spot, OUTLINE};
use super::Blocker;
use crate::security::PageSecurity;

/// Longest name that is looked at.
const MAX_NAME: usize = 200;
/// Names in one question.
pub(crate) const MAX_NAMES: usize = 16 << 10;
/// Most text of the sheet.
const MAX_SHEET: usize = 512 << 10;

/// Who has the table.
enum From {
    Here(Arc<Blocker>),
    /// The browser, and the filter that it gave.
    Browser(Vec<u8>),
}

impl From {
    /// `expects`: the browser has said that it is worth asking, see [`expect`].
    fn of(profile: &Profile, is_apart: bool, expects: bool) -> Option<From> {
        if is_apart {
            expects.then(|| From::Browser(Vec::new()))
        } else {
            Blocker::working(profile).map(From::Here)
        }
    }
}

/// In a page process: something may be hidden in its documents.
static EXPECTS: AtomicBool = AtomicBool::new(false);

/// In a page process: the browser has said, with a document, whether something may be hidden in
/// that and the next ones. All documents of a process are of the same page. If not, none of them
/// asks.
pub(crate) fn expect(hides: bool) {
    EXPECTS.store(hides, Ordering::Release);
}

/// The sheet of one document.
#[derive(Default)]
pub(crate) struct Hiding {
    /// Nobody if nothing is hidden there.
    from: Option<From>,
    begun: bool,
    sheet: String,
    /// Counts the changes of the sheet.
    version: u64,
    /// Names below this number were looked at.
    next: u32,
    asked: HashSet<u32>,
}

/// Which names a question of a page process is about, and whether it is the first one.
pub(crate) fn read_question(bytes: &[u8]) -> (bool, Vec<u32>) {
    let names = bytes.get(1..).unwrap_or(&[]).chunks_exact(4).take(MAX_NAMES);
    (bytes.first() == Some(&1), names.map(|n| n.try_into().map_or(0, u32::from_le_bytes)).collect())
}

fn question(first: bool, names: &[u32]) -> Vec<u8> {
    std::iter::once(u8::from(first)).chain(names.iter().flat_map(|n| n.to_le_bytes())).collect()
}

/// In the browser: the answer to a question of a page process for a document. Nothing at all if
/// nothing is hidden there.
pub(crate) fn answer(profile: &Profile, page: &PageSecurity, bytes: &[u8]) -> Vec<u8> {
    let (first, names) = read_question(bytes);
    let Some(blocker) = Blocker::working(profile) else { return Vec::new() };
    let Some(sheet) = page.hiding(&blocker, first, &names) else { return Vec::new() };
    let mut out = if first { blocker.with(|t| t.outline().to_vec()).unwrap_or_default() } else { Vec::new() };
    out.extend(sheet.as_bytes());
    out
}

impl Hiding {
    /// For a document of a client with this profile.
    pub fn new(profile: &Profile) -> Hiding {
        Hiding { from: From::of(profile, crate::security::is_in_page_process(), EXPECTS.load(Ordering::Acquire)), ..Hiding::default() }
    }

    pub fn sheet(&self) -> &str {
        &self.sheet
    }

    /// Another one whenever the sheet is another one.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Looks for new names in the document.
    pub fn follow(&mut self, doc: &Document, page: &PageSecurity) {
        if self.from.is_none() {
            return;
        }
        if !std::mem::replace(&mut self.begun, true) {
            self.ask(page, true, &[]);
        }
        if self.next > 0 && doc.atom_from_index(self.next - 1).is_none() {
            // It is another document.
            self.next = 0;
        }
        let mut new = Vec::new();
        while let Some(atom) = doc.atom_from_index(self.next) {
            self.next += 1;
            let text = doc.atom_str(atom);
            if text.is_empty() || text.len() > MAX_NAME {
                continue;
            }
            let name = name_of(text);
            if self.is_worth(name) && self.asked.insert(name) {
                new.push(name);
            }
        }
        for names in new.chunks(MAX_NAMES) {
            self.ask(page, false, names);
        }
    }

    fn is_worth(&self, name: u32) -> bool {
        match &self.from {
            None => false,
            Some(From::Here(blocker)) => blocker.with(|t| t.knows(name)).unwrap_or(false),
            Some(From::Browser(filter)) => {
                let (byte, bit) = spot(name);
                filter.get(byte).is_some_and(|b| b & bit != 0)
            }
        }
    }

    fn ask(&mut self, page: &PageSecurity, first: bool, names: &[u32]) {
        let sheet = match &mut self.from {
            None => return,
            Some(From::Here(blocker)) => page.hiding(blocker, first, names),
            Some(From::Browser(filter)) => page.ask_for_hiding(question(first, names)).and_then(|mut bytes| {
                if first {
                    let sheet = (bytes.len() >= OUTLINE).then(|| bytes.split_off(OUTLINE))?;
                    *filter = std::mem::replace(&mut bytes, sheet);
                }
                String::from_utf8(bytes).ok()
            }),
        };
        match sheet {
            Some(sheet) => {
                if !sheet.is_empty() && self.sheet.len() + sheet.len() <= MAX_SHEET {
                    self.sheet.push_str(&sheet);
                    self.version += 1;
                }
            }
            // Nothing is hidden here, or nobody answers.
            None => self.from = if first { None } else { self.from.take() },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocker::Builder;
    use lean_net::Client;
    use lean_style::Url;

    fn client(list: &str) -> Client {
        let client = Client::new(lean_net::ClientConfig::default());
        let mut b = Builder::default();
        b.add(list);
        let blocker = Blocker::of(client.profile());
        blocker.begin();
        blocker.set(b.build().map(Arc::new), 1);
        client
    }

    fn page(url: &str) -> PageSecurity {
        PageSecurity::new(&Url::parse(url).unwrap(), &[], None)
    }

    #[test]
    fn general_selectors_come_with_their_names() {
        let client = client("##.ad-a\n##.ad-b\na.test##.own\n@@||g.test^$generichide\n@@||n.test^$elemhide\ng.test##.own");
        let mut h = Hiding::new(client.profile());
        let doc = lean_dom::parse_html(b"<div class='x ad-a'></div>", None);
        h.follow(&doc, &page("https://a.test/"));
        assert_eq!((h.sheet(), h.version()), (".own{display:none!important}\n.ad-a{display:none!important}\n", 2));
        h.follow(&doc, &page("https://a.test/"));
        assert_eq!(h.version(), 2);
        let sheet_on = |url: &str| {
            let mut h = Hiding::new(client.profile());
            h.follow(&doc, &page(url));
            h.sheet().to_owned()
        };
        assert_eq!(sheet_on("https://g.test/"), ".own{display:none!important}\n");
        assert_eq!(sheet_on("https://n.test/"), "");
        Blocker::of(client.profile()).leave_alone(["a.test".to_owned()]);
        assert_eq!(sheet_on("https://www.a.test/"), "");
        assert_eq!(sheet_on("https://q.test/"), ".ad-a{display:none!important}\n");
    }

    #[test]
    fn nobody_asks_unless_told_to() {
        let client = client("##.ad-a");
        assert!(From::of(client.profile(), true, false).is_none());
        assert!(matches!(From::of(client.profile(), true, true), Some(From::Browser(_))));
        assert!(matches!(From::of(client.profile(), false, false), Some(From::Here(_))));
        Blocker::of(client.profile()).end();
        assert!(From::of(client.profile(), false, true).is_none());
    }

    #[test]
    fn a_page_process_gets_a_filter_first() {
        let client = client("##.ad-a\na.test##.own");
        let page = page("https://a.test/");
        let first = answer(client.profile(), &page, &question(true, &[]));
        assert_eq!(&first[OUTLINE..], b".own{display:none!important}\n");
        let (byte, bit) = spot(name_of("ad-a"));
        assert!(first[byte] & bit != 0);
        assert_eq!(answer(client.profile(), &page, &question(false, &[name_of("ad-a")])), b".ad-a{display:none!important}\n");
        assert_eq!(read_question(&question(true, &[7, 9])), (true, vec![7, 9]));
        Blocker::of(client.profile()).end();
        assert!(answer(client.profile(), &page, &question(true, &[])).is_empty());
    }
}
