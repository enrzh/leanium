//! `<link rel=preload>`, `<link rel=modulepreload>` and the events of `<link rel=stylesheet>`, after "fetch and process the linked
//! resource" of the HTML standard: what each asks for, and which of them hears how it ended.
//!
//! A child of `scripts`. [`Loading::look`](super::loading::Loading) comes to the links that the
//! parser has made, in order with the rest; the changes of the document name the others. What a
//! link asks for is the request that the thing itself would make, with the same checks; see
//! [`crate::security`] for those and for how the real request gets the answer.

use super::loading::{Ahead, AheadState};
use super::*;
use crate::fonts::ACCEPT_FONT;
use crate::security::is_javascript;
use crate::urls::{bare, parse_srcset, select_candidate, slot_width};
use lean_js::MutationRecord;
use lean_style::MediaQueryList;

/// The page is not finished for this long after a preload was sent.
const PRELOAD_PATIENCE: Patience = Patience::Until(Duration::from_millis(1500));

/// Attributes that decide what a link asks for.
const COUNTS: [&str; 9] = ["rel", "href", "as", "type", "media", "disabled", "crossorigin", "imagesrcset", "imagesizes"];

/// What makes it another request than before. `true` for a style sheet that is used.
type What = (Url, Destination, RequestMode, Credentials, bool);

/// The links of a document.
#[derive(Default)]
pub(crate) struct Links {
    /// To be looked at. `true` if the same request is made again.
    due: HashMap<NodeId, bool>,
    order: Vec<NodeId>,
    /// What links have asked for last, by number.
    asked: HashMap<NodeId, (u64, What)>,
    last: u64,
    /// Modules that others have sent for: whether they came, `None` while on their way.
    modules: HashMap<String, Option<bool>>,
    /// Links that wait for one of those.
    waiting: Vec<(NodeId, u64, String)>,
    /// Those that know how it ended, before there is an engine to tell.
    pub told: Vec<(NodeId, bool)>,
    /// Links that script has put into the document as style sheets: the engine has asked for
    /// those itself.
    pub made: HashSet<NodeId>,
    /// Links whose style sheets nobody has sent for: their `media` does not fit, or script has
    /// made style sheets of them later.
    late: Vec<(NodeId, String)>,
}

/// Where a link is.
pub(super) struct Place<'a> {
    pub security: &'a PageSecurity,
    pub page_url: &'a Url,
    pub base: &'a Url,
    pub cx: &'a StyleContext<'static>,
    pub opts: &'a LoadOptions,
    /// Whether scripts run here.
    pub scripting: bool,
}

/// What is to be done for a link.
pub(super) enum Next {
    Nothing,
    /// It is known already how it ends.
    Tell(bool),
    Send(Tag, Job),
    /// It wants a style sheet, by this number.
    Sheet(u64, SubresourceRequest),
}

enum Wish {
    Nothing,
    /// It asks for something that cannot be.
    Refused,
    Fetch(SubresourceRequest),
    /// The style sheet that it is.
    Sheet(SubresourceRequest),
}

/// What a `<link rel=preload>` for a picture fetches.
fn picture(doc: &Document, link: NodeId, cx: &StyleContext) -> Option<String> {
    let set = parse_srcset(doc.attr_by_name(link, "imagesrcset").unwrap_or(""));
    if set.is_empty() {
        return doc.attr(link, a::HREF).map(str::to_owned);
    }
    let matches = |m: &str| MediaQueryList::parse(m).matches(cx);
    let slot = slot_width(doc.attr_by_name(link, "imagesizes").unwrap_or(""), cx.viewport, &matches);
    select_candidate(&set, cx.device_pixel_ratio, slot).map(|c| c.url.clone())
}

/// Whether something of this type can be used for that.
fn is_usable(destination: Destination, kind: &str) -> bool {
    let essence = kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if essence.is_empty() {
        return true;
    }
    match destination {
        Destination::Script => is_javascript(&essence),
        Destination::Style => essence == "text/css",
        Destination::Image => images::type_supported(&essence) || matches!(&*essence, "image/x-icon" | "image/vnd.microsoft.icon" | "image/bmp"),
        Destination::Font => {
            let name = essence.strip_prefix("font/").or_else(|| essence.strip_prefix("application/"));
            let name = name.map(|n| n.trim_start_matches("x-").trim_start_matches("font-"));
            matches!(name, Some("woff" | "woff2" | "ttf" | "otf" | "sfnt" | "collection" | "truetype" | "opentype"))
        }
        // Only `<track>`.
        Destination::Media => essence == "text/vtt",
        _ => true,
    }
}

/// The same for a style sheet. It is fetched whatever its `media`: many pages load theirs with
/// `media=print onload="this.media='all'"`, so that nothing waits for them.
fn sheet(doc: &Document, link: NodeId, alternate: bool, at: &Place) -> Wish {
    if alternate || doc.attr(link, a::DISABLED).is_some() || !is_usable(Destination::Style, doc.attr(link, a::TYPE).unwrap_or("")) {
        return Wish::Nothing;
    }
    let href = doc.attr(link, a::HREF).map(bare).filter(|h| !h.is_empty());
    let Some(url) = href.and_then(|h| at.base.join(h).ok()) else { return Wish::Nothing };
    let request = SubresourceRequest::of_element(url, Destination::Style, doc, link).with_nonce(at.security, doc, link);
    Wish::Sheet(SubresourceRequest { accept: ACCEPT_CSS, ..request })
}

/// What a link asks for now.
fn wish(doc: &Document, link: NodeId, at: &Place) -> Wish {
    let rel = doc.attr(link, a::REL).unwrap_or("");
    let has = |name: &str| rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case(name));
    let module = has("modulepreload");
    if has("stylesheet") && at.scripting {
        return sheet(doc, link, has("alternate"), at);
    }
    if !(module || has("preload")) || has("stylesheet") {
        return Wish::Nothing;
    }
    if doc.attr(link, a::MEDIA).is_some_and(|m| !MediaQueryList::parse(m).matches(at.cx)) {
        return Wish::Nothing;
    }
    let kind = doc.attr(link, a::AS).unwrap_or("").to_ascii_lowercase();
    let destination = match (module, &*kind) {
        (true, _) if !at.scripting => return Wish::Nothing,
        (true, "worker" | "sharedworker") => Destination::Worker,
        (true, "style") => Destination::Style,
        (true, "json") => Destination::Connect,
        (
            true,
            "audio" | "audioworklet" | "document" | "embed" | "fetch" | "font" | "frame" | "iframe" | "image" | "manifest" | "object"
            | "paintworklet" | "report" | "serviceworker" | "track" | "video" | "xslt",
        ) => return Wish::Refused,
        (true, _) => Destination::Module,
        (false, "script") if at.scripting => Destination::Script,
        (false, "fetch") if at.scripting => Destination::Connect,
        (false, "track") if at.scripting => Destination::Media,
        (false, "style") => Destination::Style,
        (false, "image") if at.opts.load_images => Destination::Image,
        (false, "font") if at.opts.load_fonts => Destination::Font,
        _ => return Wish::Nothing,
    };
    if !module && !is_usable(destination, doc.attr(link, a::TYPE).unwrap_or("")) {
        return Wish::Nothing;
    }
    let href = if destination == Destination::Image { picture(doc, link, at.cx) } else { doc.attr(link, a::HREF).map(str::to_owned) };
    let href = href.as_deref().map(bare).filter(|h| !h.is_empty());
    let Some(mut url) = href.and_then(|h| at.base.join(h).ok()) else { return Wish::Nothing };
    if !allowed(at.page_url, &url) {
        return Wish::Refused;
    }
    // The requests for these have none.
    if matches!(destination, Destination::Image | Destination::Font) {
        url.set_fragment(None);
    }
    let mut request = SubresourceRequest::of_element(url, destination, doc, link);
    request.detail = match kind.as_str() {
        "sharedworker" => Some("sharedworker"),
        "track" => Some("track"),
        "json" => Some("json"),
        _ => None,
    };
    // Whether the consent of the other side is needed is said by `crossorigin` alone, but
    // for modules.
    let said = doc.attr(link, a::CROSSORIGIN).is_some();
    match destination {
        Destination::Worker => (request.mode, request.credentials) = (RequestMode::SameOrigin, Credentials::SameOrigin),
        _ if said => {}
        _ if module => (request.mode, request.credentials) = (RequestMode::Cors, Credentials::SameOrigin),
        _ => (request.mode, request.credentials) = (RequestMode::NoCors, Credentials::Include),
    }
    let nonced = matches!(destination, Destination::Script | Destination::Module | Destination::Style | Destination::Worker);
    request = if nonced { request.with_nonce(at.security, doc, link) } else { SubresourceRequest { nonce: String::new(), ..request } };
    request.accept = match destination {
        Destination::Image => images::accept_image(),
        Destination::Font => ACCEPT_FONT,
        Destination::Style => ACCEPT_CSS,
        _ => request.accept,
    };
    // `parser_inserted` stays, also if script has made the link: with 'strict-dynamic' it
    // needs a nonce, as nobody can tell whether it came by way of markup.
    Wish::Fetch(request)
}

fn job_of(request: SubresourceRequest, opts: &LoadOptions) -> Job {
    let max_bytes = match request.destination {
        Destination::Style => opts.max_stylesheet_bytes,
        Destination::Image => opts.max_image_bytes,
        Destination::Font => opts.max_font_bytes,
        _ => opts.scripts.max_script_bytes,
    };
    Job { request, max_bytes, timeout: opts.request_timeout }
}

/// Whether a link asks for a module and nothing else, whoever needs it: that is sent for like
/// the module scripts of the document.
pub(super) fn is_plain_module(doc: &Document, link: NodeId) -> bool {
    let is_script = doc.attr(link, a::AS).is_none_or(|kind| kind.is_empty() || kind.eq_ignore_ascii_case("script"));
    doc.attr(link, a::REL) == Some("modulepreload") && doc.attr(link, a::MEDIA).is_none() && is_script
}

impl Links {
    fn note(&mut self, link: NodeId, again: bool) {
        let mut new = false;
        *self.due.entry(link).or_insert_with(|| {
            new = true;
            false
        }) |= again;
        if new {
            self.order.push(link);
        }
    }

    /// Notes the links in what has changed in the document.
    pub fn follow(&mut self, doc: &Document, news: &Mutations) {
        if !news.freed.is_empty() && !(self.asked.is_empty() && self.due.is_empty() && self.made.is_empty()) {
            // Others get their ids.
            for node in &news.freed {
                self.asked.remove(node);
                self.due.remove(node);
                self.made.remove(node);
            }
            let due = &self.due;
            self.order.retain(|n| due.contains_key(n));
        }
        if news.overflowed {
            let all: Vec<_> = doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::LINK)).collect();
            all.into_iter().for_each(|n| self.note(n, false));
        }
        let mut seen = HashSet::new();
        for record in &news.records {
            match *record {
                MutationRecord::ChildInserted { child, .. } if doc.is_alive(child) => {
                    // As with pictures: a tree that is put together piece by piece is looked
                    // through once.
                    let mut open = vec![child];
                    while let Some(node) = open.pop() {
                        if doc.tag(node) == Some(a::LINK) {
                            self.note(node, true);
                        }
                        let shadow = doc.shadow_root(node);
                        if (shadow.is_some() || doc.first_child(node).is_some()) && seen.insert(node) {
                            let from = open.len();
                            open.extend(doc.children(node));
                            open[from..].reverse();
                            open.extend(shadow);
                        }
                    }
                }
                MutationRecord::Attribute { element, name } if doc.is_alive(element) && doc.tag(element) == Some(a::LINK) => {
                    if COUNTS.contains(&doc.atom_str(name)) {
                        self.note(element, false);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn has_due(&self) -> bool {
        !self.order.is_empty()
    }

    /// Those to be looked at with [`next`](Self::next), in order.
    pub fn take_due(&mut self) -> Vec<(NodeId, bool)> {
        let mut due = std::mem::take(&mut self.due);
        std::mem::take(&mut self.order).into_iter().filter_map(|n| Some((n, due.remove(&n)?))).collect()
    }

    /// What is to be done for a link that is new (`again`) or was changed. The caller has
    /// looked whether it is in the document.
    pub(super) fn next(&mut self, doc: &Document, link: NodeId, again: bool, at: &Place) -> Next {
        // The parser and the changes of the document name the same link.
        self.due.remove(&link);
        let made = self.made.remove(&link);
        let (request, is_sheet) = match wish(doc, link, at) {
            Wish::Fetch(request) => (request, false),
            Wish::Sheet(request) => (request, true),
            other => {
                // It does not wait for what it wanted before.
                self.asked.remove(&link);
                return if matches!(other, Wish::Refused) { Next::Tell(false) } else { Next::Nothing };
            }
        };
        let what = (request.url.clone(), request.destination, request.mode, request.credentials, is_sheet);
        if (!again || is_sheet) && self.asked.get(&link).is_some_and(|(_, before)| *before == what) {
            return Next::Nothing;
        }
        self.last += 1;
        self.asked.insert(link, (self.last, what));
        if is_sheet {
            return if made { Next::Nothing } else { Next::Sheet(self.last, request) };
        }
        if request.destination == Destination::Module {
            match self.modules.get(request.url.as_str()) {
                Some(Some(true)) => return Next::Tell(true),
                Some(None) => {
                    self.waiting.push((link, self.last, request.url.to_string()));
                    return Next::Nothing;
                }
                // It may come this time.
                Some(Some(false)) | None => {}
            }
        }
        Next::Send(Tag::Preload(link, self.last), job_of(request, at.opts))
    }

    /// Whether the request with this number is what the link wants, and if so, whether it was
    /// successful.
    pub(super) fn landed(&self, link: NodeId, number: u64, result: &Result<SubresourceResponse, String>) -> Option<bool> {
        let (_, what) = self.asked.get(&link).filter(|(last, _)| *last == number)?;
        // Any answer will do, but a module has to be there.
        let module = matches!(what.1, Destination::Module | Destination::Worker);
        Some(result.as_ref().is_ok_and(|r| !module || (200..300).contains(&r.status())))
    }

    /// The style sheet of a link is to be sent for, with what scripts ask for.
    pub(super) fn want_late(&mut self, link: NodeId, url: String) {
        self.late.push((link, url));
    }

    /// Whether the link still wants what it has asked for with this number.
    pub fn wants(&self, link: NodeId, number: u64) -> bool {
        self.asked.get(&link).is_some_and(|(last, _)| *last == number)
    }

    /// A module was sent for in another way.
    pub fn module_sent(&mut self, url: &str) {
        let known = self.modules.entry(url.to_owned()).or_default();
        if *known == Some(false) {
            *known = None;
        }
    }

    /// Such a module is here, or not. Returns the links that wait for it.
    pub fn module_landed(&mut self, url: &str, came: bool) -> Vec<NodeId> {
        if let Some(known) = self.modules.get_mut(url) {
            *known = Some(came);
        }
        let mut ready = Vec::new();
        let asked = &self.asked;
        self.waiting.retain(|(link, number, wanted)| {
            if wanted != url {
                return true;
            }
            ready.extend(asked.get(link).filter(|(last, _)| last == number).map(|_| *link));
            false
        });
        ready
    }
}

impl Orders {
    /// Sends for what a link asks for, unless a script that was sent for on a guess is the same.
    pub fn send_preload(&mut self, tag: Tag, mut job: Job, page: &Arc<PageSecurity>) {
        let request = &job.request;
        if request.destination == Destination::Script {
            let same = |a: &&mut Ahead| a.request.is_like(request) && page.asks_no_more_than(&a.page);
            if let Some(ahead) = self.ahead.get_mut(&(request.url.to_string(), false)).filter(same) {
                match &ahead.state {
                    AheadState::Here(result) => {
                        let result = hollow(result);
                        self.in_flight += 1;
                        self.ready.push_back((tag, result));
                    }
                    _ => ahead.links.push(tag),
                }
                return;
            }
        }
        page.note_preload(&mut job.request);
        self.send_with(tag, job, page, PRELOAD_PATIENCE);
    }
}

/// How a request ended, for a link.
pub(super) fn hollow(result: &Result<SubresourceResponse, String>) -> Result<SubresourceResponse, String> {
    result.as_ref().map(|r| SubresourceResponse::hollow(r.status())).map_err(String::clone)
}

impl Driver {
    /// Tells links whose style sheets were sent for in another way that these are here.
    pub(super) fn hear_sheets(&mut self) {
        let landed = self.loading.as_mut().map(|l| std::mem::take(&mut l.landed)).unwrap_or_default();
        if landed.is_empty() {
            return;
        }
        for (link, number, loaded) in landed {
            if self.links.wants(link, number) {
                self.answers.push_back(Answer::Resource(link, loaded));
            }
        }
        self.deliver();
    }

    /// Sends for what new and changed links ask for.
    pub(super) fn mind_links(&mut self) {
        for (node, url) in std::mem::take(&mut self.links.late) {
            self.send_for_sheet(lean_js::ResourceRequest { node, kind: lean_js::ResourceKind::Stylesheet, url, ordered: false });
        }
        // The parser may send for some of it first, see `look`.
        if self.parses || !self.links.has_due() {
            return;
        }
        self.follow_policies();
        let due = self.links.take_due();
        let (links, security, page_url, cx, opts) = (&mut self.links, &self.security, &*self.page_url, &self.cx, &self.opts);
        let next = self.js.with_view(|view| {
            let doc = view.document;
            let real = |n: NodeId| crate::shadow::is_connected(doc, n) && doc.is_html_element(n) && !view.is_windowless(n);
            let due: Vec<_> = due.into_iter().filter(|&(n, _)| real(n)).collect();
            if due.is_empty() {
                return Vec::new();
            }
            let base = security.base(doc);
            let at = Place { security, page_url, base: &base, cx, opts, scripting: true };
            due.into_iter().map(|(n, again)| (n, links.next(doc, n, again, &at))).collect()
        });
        for (link, next) in next.unwrap_or_default() {
            match next {
                Next::Nothing => {}
                Next::Tell(loaded) => self.answers.push_back(Answer::Resource(link, loaded)),
                Next::Send(tag, job) => self.orders.send_preload(tag, job, &self.security),
                Next::Sheet(_, request) => {
                    let url = request.url.to_string();
                    self.send_for_sheet(lean_js::ResourceRequest { node: link, kind: lean_js::ResourceKind::Stylesheet, url, ordered: false });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(html: &str) -> String {
        let doc = lean_dom::parse_html(html.as_bytes(), Some("utf-8"));
        let page = Url::parse("https://a.test/dir/").unwrap();
        let (security, cx, opts) = (PageSecurity::new(&page, &[], None), StyleContext::new(600.0, 400.0), LoadOptions::default());
        let at = Place { security: &security, page_url: &page, base: &page, cx: &cx, opts: &opts, scripting: true };
        let link = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::LINK)).unwrap();
        match wish(&doc, link, &at) {
            Wish::Nothing => "nothing".into(),
            Wish::Refused => "refused".into(),
            Wish::Sheet(r) => format!("sheet {} {:?} {:?} {}", r.url.path(), r.mode, r.credentials, r.nonce),
            Wish::Fetch(r) => format!("{} {:?} {:?} {:?} {}", r.url.path(), r.destination, r.mode, r.credentials, r.nonce),
        }
    }

    #[test]
    fn what_links_ask_for() {
        for (attributes, want) in [
            ("preload as=script href=a.js nonce=n", "/dir/a.js Script NoCors Include n"),
            ("PRELOAD as=Script crossorigin href=a.js", "/dir/a.js Script Cors SameOrigin "),
            ("preload as=style href=a.css crossorigin=use-credentials", "/dir/a.css Style Cors Include "),
            ("preload as=font href=a.woff crossorigin nonce=n", "/dir/a.woff Font Cors SameOrigin "),
            ("preload as=font href=a.woff", "/dir/a.woff Font NoCors Include "),
            ("preload as=image href=a.png imagesrcset='b.png 1x'", "/dir/b.png Image NoCors Include "),
            ("preload as=fetch href=a", "/dir/a Connect NoCors Include "),
            ("preload as=fetch crossorigin href=a", "/dir/a Connect Cors SameOrigin "),
            ("preload as=track href=a.vtt", "/dir/a.vtt Media NoCors Include "),
            ("modulepreload href=a.js", "/dir/a.js Module Cors SameOrigin "),
            ("modulepreload as=script href=a.js crossorigin=use-credentials", "/dir/a.js Module Cors Include "),
            ("modulepreload as=worker href=a.js", "/dir/a.js Worker SameOrigin SameOrigin "),
            ("modulepreload as=json href=a", "/dir/a Connect Cors SameOrigin "),
            ("modulepreload as=image href=a.js", "refused"),
            ("preload as=script href=blob:x", "refused"),
            ("preload as=script href=file:///x.js", "refused"),
            ("stylesheet href=a.css media=print nonce=n", "sheet /dir/a.css NoCors Include n"),
            ("'preload stylesheet' as=style href=a.css", "sheet /dir/a.css NoCors Include "),
            ("'alternate stylesheet' href=a.css", "nothing"),
            ("stylesheet href=a.css disabled", "nothing"),
            ("preload href=a.js", "nothing"),
            ("preload as=nonsense href=a.js", "nothing"),
            ("preload as=video href=a.mp4", "nothing"),
            ("preload as=script", "nothing"),
            ("preload as=script href=''", "nothing"),
            ("preload as=script href=a.js type=text/x-other", "nothing"),
            ("preload as=script href=a.js type=text/javascript", "/dir/a.js Script NoCors Include "),
            ("preload as=image href=a.jxl type=image/jxl", "nothing"),
            ("preload as=font href=a type=font/woff2 crossorigin", "/dir/a Font Cors SameOrigin "),
            ("preload as=font href=a type=font/other crossorigin", "nothing"),
            ("preload as=style href=a.css media=print", "nothing"),
            ("next href=a.js as=script", "nothing"),
        ] {
            assert_eq!(asks(&format!("<link rel={attributes}>")), want, "{attributes}");
        }
    }
}
