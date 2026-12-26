//! Getting ahead: connections and pictures that a page will need, as soon as
//! it is parsed and before its style sheets and scripts are here.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lean_dom::{atoms as a, Document, NodeId};
use lean_net::Client;
use lean_style::{MediaQueryList, StyleContext, Url};

use crate::fonts;
use crate::images::{asset_fetcher, image_job, pick_image_source, Asset, AssetFetcher};
use crate::options::{Budget, LoadOptions};
use crate::pool::{Job, Wake};
use crate::security::{preconnect, CspUse, Destination, PageSecurity, RequestMode, SubresourceRequest};
use crate::urls::{parse_srcset, resolve_url, select_candidate, slot_width};

/// Most hosts that are connected to on suspicion.
const MAX_HOSTS: usize = 6;
/// Connections opened for pictures that wait for a script.
const HELD_CONNECTIONS: usize = 4;
/// Most files fetched before it is known that they are shown.
const MAX_EARLY: usize = 24;
/// Threads for that. Few, as style sheets and scripts come first.
const WORKERS: usize = 4;

/// Requests that were sent before anyone asked for the files.
pub(crate) struct Early {
    pub fetcher: AssetFetcher,
    pub in_flight: usize,
    /// Keys of the pictures among them, see [`pictures`](crate::pictures).
    pub images: Vec<String>,
    /// Those sent for after scripts had run, and under which policies. If there
    /// are others now, they have to be asked for again.
    pub late: Option<(Vec<String>, Arc<PageSecurity>)>,
    pub fonts: EarlyFonts,
}

/// Fonts from `<link rel=preload>`, which name no `@font-face` rule.
#[derive(Default)]
pub(crate) struct EarlyFonts(HashMap<String, State>);

enum State {
    Flying,
    /// Asked for by a rule in the meantime, from its source with this number.
    Wanted(usize, usize),
    Here(Result<Vec<u8>, String>),
}

/// What is known about the file a rule asks for.
pub(crate) enum Known {
    /// Nothing.
    No,
    /// It is on its way; [`EarlyFonts::arrived`] will name the rule.
    Flying,
    /// Here it is.
    Here(Result<Vec<u8>, String>),
}

impl EarlyFonts {
    /// Has a file fetched again.
    fn forget(&mut self, url: &str) {
        self.0.remove(url);
    }

    /// A file was sent for.
    pub fn flies(&mut self, url: &str) {
        self.0.insert(url.to_owned(), State::Flying);
    }

    /// The font of a rule is needed.
    pub fn want(&mut self, url: &str, rule: usize, source: usize) -> Known {
        match self.0.remove(url) {
            None => Known::No,
            Some(State::Here(result)) => Known::Here(result),
            // Two rules with one file: the second fetches it again.
            Some(known @ State::Wanted(..)) => {
                self.0.insert(url.to_owned(), known);
                Known::No
            }
            Some(State::Flying) => {
                self.0.insert(url.to_owned(), State::Wanted(rule, source));
                Known::Flying
            }
        }
    }

    /// A file has arrived. Returns it with the rule that waits for it.
    pub fn arrived(&mut self, url: &str, result: Result<Vec<u8>, String>) -> Option<(usize, usize, Result<Vec<u8>, String>)> {
        match self.0.remove(url)? {
            State::Wanted(rule, source) => Some((rule, source, result)),
            _ => {
                self.0.insert(url.to_owned(), State::Here(result));
                None
            }
        }
    }
}

/// Whether to connect to a host only because the page mentions it: if it is
/// public by its name, or the page's own. Its address is checked as well, see
/// [`preconnect`].
fn may_connect(page: &Url, to: &Url) -> bool {
    if to.origin() == page.origin() {
        return true;
    }
    let public = to.domain().is_some_and(|d| {
        let d = d.trim_end_matches('.');
        let private = [".local", ".localhost", ".internal", ".intranet", ".lan", ".home", ".corp", ".test", ".home.arpa"];
        d.contains('.') && !private.iter().any(|p| d.ends_with(p))
    });
    to.scheme() == "https" && public
}

/// Whether a `<script>` runs before what comes after it is parsed.
fn holds_up_the_parser(doc: &Document, script: NodeId) -> bool {
    let kind = doc.attr(script, a::TYPE).unwrap_or("").trim().to_ascii_lowercase();
    let classic = kind.is_empty() || kind.ends_with("javascript") || kind.ends_with("ecmascript");
    let has = |name| doc.attr(script, name).is_some();
    classic && !(has(a::SRC) && (has(a::DEFER) || has(a::ASYNC)))
}

/// What a `<link rel=preload>` for a picture fetches.
fn preloaded_image(doc: &Document, link: NodeId, cx: &StyleContext) -> Option<String> {
    let set = parse_srcset(doc.attr_by_name(link, "imagesrcset").unwrap_or(""));
    if set.is_empty() {
        return doc.attr(link, a::HREF).map(str::to_owned);
    }
    let matches = |m: &str| MediaQueryList::parse(m).matches(cx);
    let slot = slot_width(doc.attr_by_name(link, "imagesizes").unwrap_or(""), cx.viewport, &matches);
    select_candidate(&set, cx.device_pixel_ratio, slot).map(|c| c.url.clone())
}

/// What was done ahead of time for a document so far.
#[derive(Default)]
pub(crate) struct Warm {
    hosts: Vec<Url>,
    seen: HashSet<String>,
    /// How many files were sent for.
    sent: usize,
    /// Once a script has run the page may have a stricter policy, so nothing
    /// behind the first one is sent for.
    scripted: bool,
}

impl Warm {
    /// Nothing more is sent for, as a script comes first.
    pub fn stop(&mut self) {
        self.scripted = true;
    }
}

/// Looks through the next piece of a document: connects to the hosts that it
/// announces, and lists its preloads and first pictures. To the hosts of
/// pictures behind a script it only connects.
#[allow(clippy::too_many_arguments)]
pub(crate) fn look(
    warm: &mut Warm,
    client: &Arc<Client>,
    security: &PageSecurity,
    doc: &Document,
    nodes: impl Iterator<Item = NodeId>,
    (page, base): (&Url, &Url),
    cx: &StyleContext,
    opts: &LoadOptions,
) -> Vec<(Asset, Job)> {
    let Warm { hosts, seen, sent, scripted } = warm;
    let connected = hosts.len();
    let mut announce = |url: &Url| {
        if hosts.len() < MAX_HOSTS && may_connect(page, url) && hosts.iter().all(|h| h.origin() != url.origin()) {
            hosts.push(url.clone());
        }
    };
    let mut jobs: Vec<(Asset, Job)> = Vec::new();
    let room = MAX_EARLY.saturating_sub(*sent);
    // Pictures that wait for a script, by their hosts.
    let mut held: Vec<Url> = Vec::new();
    for node in nodes.filter(|&n| doc.is_html_element(n)) {
        match doc.tag(node) {
            Some(a::SCRIPT) => *scripted |= opts.scripts.enabled && holds_up_the_parser(doc, node),
            Some(a::LINK) => {
                let rel = doc.attr(node, a::REL).unwrap_or("").to_ascii_lowercase();
                let has = |name| rel.split_ascii_whitespace().any(|r| r == name);
                if !(has("preconnect") || has("dns-prefetch") || has("preload") || has("modulepreload")) {
                    continue;
                }
                if doc.attr(node, a::MEDIA).is_some_and(|m| !MediaQueryList::parse(m).matches(cx)) {
                    continue;
                }
                let kind = doc.attr(node, a::AS).unwrap_or("").trim().to_ascii_lowercase();
                let href = match (has("preload"), &*kind) {
                    (true, "image") => preloaded_image(doc, node, cx),
                    _ => doc.attr(node, a::HREF).map(str::to_owned),
                };
                let Some(url) = href.and_then(|h| resolve_url(Some(base), &h)) else { continue };
                announce(&url);
                // Style sheets and scripts that are preloaded are nearly
                // always in the document too, and those are sent for already.
                if !has("preload") || *scripted || jobs.len() >= room || seen.contains(url.as_str()) {
                    continue;
                }
                match &*kind {
                    "image" if opts.load_images => {
                        seen.insert(url.to_string());
                        jobs.push(image_job(SubresourceRequest::of_element(url, Destination::Image, doc, node), opts));
                    }
                    "font" if opts.load_fonts => {
                        let mut request = SubresourceRequest::of_element(url, Destination::Font, doc, node);
                        // One without `crossorigin` is not the request that
                        // the style sheet will make.
                        if doc.attr(node, a::CROSSORIGIN).is_none() || request.mode != RequestMode::Cors {
                            continue;
                        }
                        request.accept = fonts::ACCEPT_FONT;
                        let url = request.url.to_string();
                        seen.insert(url.clone());
                        let job = Job { request, max_bytes: opts.max_font_bytes, timeout: opts.font_deadline };
                        jobs.push((Asset::EarlyFont(url), job));
                    }
                    _ => {}
                }
            }
            Some(a::IMG) if opts.load_images && jobs.len() < room => {
                let lazy = doc.attr(node, a::LOADING).is_some_and(|l| l.trim().eq_ignore_ascii_case("lazy"));
                let url = pick_image_source(doc, node, cx).filter(|_| !lazy);
                let Some(url) = url.and_then(|h| resolve_url(Some(base), &h)) else { continue };
                if *scripted {
                    // Its name alone can say something, so not to a host that
                    // the policies forbid.
                    if url.scheme() == "https" && security.would_allow(CspUse::Image, url.as_str()) {
                        announce(&url);
                    }
                    if held.len() < MAX_EARLY && url.scheme() == "http" && url.origin() == page.origin() {
                        held.push(url);
                    }
                } else if !matches!(url.scheme(), "data" | "blob") && seen.insert(url.to_string()) {
                    jobs.push(image_job(SubresourceRequest::of_element(url, Destination::Image, doc, node), opts));
                }
            }
            _ => {}
        }
    }
    let fetched: HashSet<_> = jobs.iter().map(|j| j.1.request.url.origin()).collect();
    for host in hosts[connected..].iter().filter(|h| !fetched.contains(&h.origin())) {
        preconnect(client, security, host, 1);
    }
    // Over HTTP/1.1 each of them takes a connection. The host of the page is
    // known to be there, and has more than one.
    if let Some(url) = held.first().filter(|_| held.len() > 1) {
        preconnect(client, security, url, held.len().min(HELD_CONNECTIONS));
    }
    *sent += jobs.len();
    jobs
}

impl Early {
    pub fn new(client: &Arc<Client>, security: &Arc<PageSecurity>, budget: &Arc<Budget>, wake: &Wake) -> Early {
        let fetcher = asset_fetcher(client, security, budget, WORKERS, wake);
        Early { fetcher, in_flight: 0, images: Vec::new(), late: None, fonts: EarlyFonts::default() }
    }

    /// Sends for something that [`look`] has found.
    pub fn send(&mut self, asset: Asset, job: Job) {
        match &asset {
            Asset::EarlyFont(url) => self.fonts.flies(url),
            Asset::Image(url) => self.images.push(url.clone()),
            Asset::Font { .. } | Asset::ScriptFont { .. } | Asset::Drawing(_) | Asset::Icon(_) => {}
        }
        self.in_flight += 1;
        self.fetcher.submit(asset, job);
    }
}

impl Early {
    /// Drops what was asked for after scripts had run if a policy was added
    /// since.
    pub fn follow(&mut self, page: &PageSecurity) {
        let Some((urls, then)) = self.late.take() else { return };
        if !page.asks_no_more_than(&then) {
            self.images.retain(|url| !urls.contains(url));
            urls.iter().for_each(|url| self.fonts.forget(url));
        }
    }
}

/// Sends for what a page shows at its `load` event. The results are kept in the
/// budget with those of the requests before.
pub(crate) fn send_late(
    jobs: Vec<(Asset, Job)>,
    client: &Arc<Client>,
    budget: &Arc<Budget>,
    page: &Arc<PageSecurity>,
    opts: &LoadOptions,
    wake: &Wake,
) {
    let mut early = budget.take_early().unwrap_or_else(|| Early::new(client, page, budget, wake));
    early.fetcher.set_page(page);
    early.fetcher.set_workers(opts.workers);
    let mut urls = Vec::new();
    for (asset, job) in jobs {
        let url = match &asset {
            Asset::Image(key) => key.clone(),
            _ => job.request.url.to_string(),
        };
        if !early.images.contains(&url) && !early.fonts.0.contains_key(&url) && !urls.contains(&url) {
            urls.push(url);
            early.send(asset, job);
        }
    }
    match &mut early.late {
        // The rules of the first ones are the ones to look at.
        Some((known, _)) => known.extend(urls),
        None => early.late = Some((urls, page.clone())),
    }
    budget.keep_early(Some(early));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_hosts_are_connected_to() {
        let page = Url::parse("https://www.example.com/a").unwrap();
        let may = |to: &str| may_connect(&page, &Url::parse(to).unwrap());
        for yes in ["https://www.example.com/x", "https://cdn.example.net/", "https://fonts.gstatic.com"] {
            assert!(may(yes), "{yes}");
        }
        for no in [
            "http://cdn.example.net/", "https://192.168.0.1/", "https://127.0.0.1/", "https://[::1]/", "https://localhost/",
            "https://router/", "https://nas.local/", "https://x.internal./", "http://www.example.com/x",
        ] {
            assert!(!may(no), "{no}");
        }
    }

    #[test]
    fn early_fonts_find_their_rules() {
        let mut f = EarlyFonts::default();
        f.0.insert("a".into(), State::Flying);
        f.0.insert("b".into(), State::Flying);
        assert!(matches!(f.want("x", 0, 0), Known::No));
        assert!(matches!(f.want("a", 3, 1), Known::Flying));
        assert!(matches!(f.want("a", 4, 0), Known::No));
        assert_eq!(f.arrived("a", Ok(vec![1])), Some((3, 1, Ok(vec![1]))));
        assert_eq!(f.arrived("b", Ok(vec![2])), None);
        assert!(matches!(f.want("b", 5, 0), Known::Here(Ok(_))));
        assert!(matches!(f.want("b", 5, 0), Known::No));
        assert_eq!(f.arrived("c", Err("gone".into())), None);
    }
}
