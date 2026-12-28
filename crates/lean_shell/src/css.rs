//! Style sheets: parallel prefetch of links and `@import`s, then `collect_sheets`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use lean_dom::{atoms as a, Document, NodeId};
use lean_net::{Client, Response};
use lean_style::{
    Adopted, LoadedCss, MediaQueryList, ScopedSheets, SheetCache, SheetOptions, SheetSet, StyleContext, Stylesheet,
    StylesheetLoader, Url,
};

use crate::link_sheets::LinkSheets;
use crate::options::{Budget, LoadOptions};
use crate::page::{ResourceError, ResourceKind};
use crate::pool::{fetch_all, fetch_one, Job};
use crate::shadow::{below, AdoptedTexts, Scoped};
use crate::security::{Destination, PageSecurity, SubresourceRequest, SubresourceResponse, Tainting};

pub(crate) const ACCEPT_CSS: &str = "text/css,*/*;q=0.1";
/// Longest chain of `@import`s that is prefetched wave by wave.
const MAX_WAVES: usize = 8;

/// The `<base href>` of a document joined to its URL (first `<base>` with an `href`).
pub(crate) fn document_base(doc: &Document, url: &Url) -> Url {
    if !doc.may_have_tag(a::BASE) {
        return url.clone();
    }
    let href = doc
        .descendants(doc.root())
        .filter(|&n| doc.tag(n) == Some(a::BASE) && doc.is_html_element(n))
        .find_map(|n| doc.attr(n, a::HREF));
    href.and_then(|h| url.join(h).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https" | "file"))
        .unwrap_or_else(|| url.clone())
}

/// What `collect_sheets` will ask for first: `<link rel=stylesheet>` hrefs and
/// the `@import`s of inline `<style>`, with the same filters it applies.
pub(crate) fn first_wave(page: &PageSecurity, doc: &Document, base: &Url, cx: &StyleContext, quirks: bool) -> Vec<SubresourceRequest> {
    below(doc, doc.root()).flat_map(|id| sheets_of(Some(page), doc, id, base, cx, quirks)).collect()
}

/// The part of [`first_wave`] that one element gives. Without `page` it is an
/// element of another document, which is only looked through.
pub(crate) fn sheets_of(
    page: Option<&PageSecurity>,
    doc: &Document,
    id: NodeId,
    base: &Url,
    cx: &StyleContext,
    quirks: bool,
) -> Vec<SubresourceRequest> {
    let media_ok = |n| {
        doc.attr(n, a::MEDIA)
            .is_none_or(|m| MediaQueryList::parse(m).matches(cx))
    };
    let mut urls = Vec::new();
    {
        match doc.tag(id) {
            Some(a::STYLE) => {
                let kind = doc.attr(id, a::TYPE).unwrap_or("").trim();
                if !(kind.is_empty() || kind.eq_ignore_ascii_case("text/css")) || !media_ok(id) {
                    return urls;
                }
                let css = doc.child_text(id);
                urls.extend(imports_of(&css, Some(base), quirks, cx).iter().filter_map(|u| import_request(u)));
            }
            Some(a::LINK) if doc.is_html_element(id) => {
                let rel = doc.attr(id, a::REL).unwrap_or("");
                let has = |k: &str| {
                    rel.split_ascii_whitespace()
                        .any(|r| r.eq_ignore_ascii_case(k))
                };
                let kind = doc.attr(id, a::TYPE).unwrap_or("").trim();
                if !has("stylesheet")
                    || has("alternate")
                    || doc.attr(id, a::DISABLED).is_some()
                    || !(kind.is_empty() || kind.to_ascii_lowercase().starts_with("text/css"))
                    || !media_ok(id)
                {
                    return urls;
                }
                if let Some(href) = doc
                    .attr(id, a::HREF)
                    .map(crate::urls::bare)
                    .filter(|h| !h.is_empty())
                {
                    if let Ok(u) = base.join(href) {
                        let request = SubresourceRequest::of_element(u, Destination::Style, doc, id);
                        urls.push(match page {
                            Some(page) => request.with_nonce(page, doc, id),
                            None => request,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    urls
}

/// The request for an `@import`: it has no attributes of its own.
pub(crate) fn import_request(url: &str) -> Option<SubresourceRequest> {
    Url::parse(url).ok().map(|u| SubresourceRequest::new(u, Destination::Style))
}

/// Absolute URLs of the `@import`s that apply, parsing only if the text has one.
pub(crate) fn imports_of(css: &str, base: Option<&Url>, quirks: bool, cx: &StyleContext) -> Vec<String> {
    let import = |s: &str| {
        let prefix = &s.as_bytes()[..s.len().min(6)];
        prefix.eq_ignore_ascii_case(b"import") || prefix.contains(&b'\\')
    };
    if !css.split('@').skip(1).any(import) {
        return Vec::new();
    }
    let sheet = Stylesheet::parse(
        css,
        &SheetOptions {
            base_url: base.cloned(),
            quirks,
        },
    );
    sheet
        .imports()
        .iter()
        .filter(|i| i.media.matches(cx))
        .map(|i| i.url.to_string())
        .collect()
}

/// Takes only responses that say they are style sheets, or say nothing. Pages
/// in quirks mode may use their own files whatever their type.
pub(crate) fn sheet_response(res: Result<SubresourceResponse, String>, quirks: bool) -> Result<Response, String> {
    let res = res?;
    let lenient = quirks && res.tainting == Tainting::Basic;
    let resp = res.into_internal();
    let declared = resp.header("content-type").and_then(|t| lean_net::parse_content_type(t).0);
    match declared {
        Some(t) if (200..300).contains(&resp.status) && t != "text/css" && !lenient => {
            Err(format!("not a style sheet ({t})"))
        }
        _ => Ok(resp),
    }
}

/// Decodes a fetched sheet, or says why it is unusable.
pub(crate) fn decode_css(url: &str, res: Result<Response, String>) -> Result<LoadedCss, String> {
    let resp = res?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("HTTP {}", resp.status));
    }
    if resp.mime == "text/html" {
        return Err("not a style sheet (text/html)".into());
    }
    let mut text = crate::source_text::decode(resp.body, resp.charset.as_deref());
    let final_url = (resp.final_url != url).then_some(resp.final_url);
    text.shrink_to_fit();
    Ok(LoadedCss {
        text,
        final_url,
    })
}

pub(crate) struct CssOutcome {
    pub sheets: SheetSet,
    pub scoped: ScopedSheets,
    pub late_fetches: usize,
}

/// Texts of fetched sheets by URL; `None` for those that failed.
pub(crate) type CssCache = HashMap<String, Option<LoadedCss>>;

/// Fetches the sheets of `doc` in parallel waves (links first, then the
/// `@import`s found in what came back) and builds the cascade's sheet set.
/// Sheets already in `cache` are not fetched again, but taken out of it.
/// `adopted` are the sheets that script gave to shadow roots.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_sheets(
    client: &Client,
    page: &PageSecurity,
    doc: &Document,
    base: &Url,
    cx: &StyleContext,
    opts: &LoadOptions,
    budget: &Budget,
    errors: &mut Vec<ResourceError>,
    cache: &mut CssCache,
    adopted: &AdoptedTexts,
) -> CssOutcome {
    let quirks = doc.quirks_mode() == lean_dom::QuirksMode::Quirks;
    let job = |mut request: SubresourceRequest| {
        request.accept = ACCEPT_CSS;
        Job {
            request,
            max_bytes: opts.max_stylesheet_bytes,
            timeout: opts.request_timeout,
        }
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut frontier: Vec<SubresourceRequest> = Vec::new();
    for request in first_wave(page, doc, base, cx, quirks) {
        // The result is shared by all links to the URL, so it has to satisfy each.
        match frontier.iter_mut().find(|f| f.url == request.url) {
            Some(first) => first.integrity.extend(request.integrity),
            None => frontier.push(request),
        }
    }
    for _ in 0..MAX_WAVES {
        frontier.retain(|r| seen.insert(r.url.to_string()));
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        let import_base =
            |url: &str, css: &LoadedCss| Url::parse(css.final_url.as_deref().unwrap_or(url)).ok();
        frontier.retain(|r| match cache.get(r.url.as_str()) {
            Some(known) => {
                let url = r.url.as_str();
                if let Some(css) = known {
                    next.extend(imports_of(
                        &css.text,
                        import_base(url, css).as_ref(),
                        quirks,
                        cx,
                    ));
                }
                false
            }
            None => true,
        });
        let jobs: Vec<Job> = frontier.drain(..).map(job).collect();
        let results = fetch_all(client, page, &jobs, opts.workers, budget);
        for (job, res) in jobs.iter().zip(results) {
            let url = job.request.url.to_string();
            match decode_css(&url, sheet_response(res, quirks)) {
                Ok(css) => {
                    next.extend(imports_of(
                        &css.text,
                        import_base(&url, &css).as_ref(),
                        quirks,
                        cx,
                    ));
                    cache.insert(url, Some(css));
                }
                Err(message) => {
                    errors.push(ResourceError {
                        url: url.clone(),
                        kind: ResourceKind::Stylesheet,
                        message,
                    });
                    cache.insert(url, None);
                }
            }
        }
        frontier = next.iter().filter_map(|u| import_request(u)).collect();
    }

    // `collect_sheets` asks for sheets one at a time; serve them from the
    // prefetch. A miss is fetched on the spot and counted.
    let cache = RefCell::new(cache);
    let late = Cell::new(0usize);
    let late_errors = RefCell::new(Vec::new());
    let loader = |url: &str| -> Option<LoadedCss> {
        let mut cache = cache.borrow_mut();
        if let Some(found) = cache.remove(url) {
            return found;
        }
        late.set(late.get() + 1);
        let fetched = import_request(url)
            .ok_or_else(|| "invalid URL".to_owned())
            .and_then(|request| fetch_one(client, page, &job(request), budget));
        match decode_css(url, sheet_response(fetched, quirks)) {
            Ok(css) => Some(css),
            Err(message) => {
                late_errors.borrow_mut().push(ResourceError {
                    url: url.to_owned(),
                    kind: ResourceKind::Stylesheet,
                    message,
                });
                None
            }
        }
    };
    // A sheet in several trees is asked for once per run.
    let mut scoped = Scoped::default();
    let sheets = {
        let served = RefCell::new(HashMap::new());
        let loader = |url: &str| -> Option<LoadedCss> {
            let known = served.borrow().get(url).cloned();
            known.unwrap_or_else(|| {
                let css = loader(url);
                if doc.has_shadow_roots() {
                    served.borrow_mut().insert(url.to_owned(), css.clone());
                }
                css
            })
        };
        let sheets = |root: NodeId, f: &mut dyn FnMut(u32, &str)| {
            adopted.get(&root).into_iter().flatten().for_each(|(number, text)| f(*number, text));
        };
        scoped.follow(doc, cx, &loader, None, Some(&Adopted { version: 1, sheets: &sheets }));
        collect(doc, &cx.clone().with_loader(&loader), &mut SheetCache::default(), false, "")
    };
    errors.extend(late_errors.into_inner());
    CssOutcome {
        sheets,
        scoped: scoped.sheets,
        late_fetches: late.get(),
    }
}

/// Finds the texts of sheets that are already here: nobody waits for the
/// network.
pub(crate) struct FromCache<'a> {
    cache: &'a CssCache,
    links: &'a LinkSheets,
    /// Whether nothing was missing so far; what could not be loaded is not.
    pub complete: Cell<bool>,
}

impl<'a> FromCache<'a> {
    pub fn new(cache: &'a CssCache, links: &'a LinkSheets) -> Self {
        FromCache { cache, links, complete: Cell::new(true) }
    }
}

impl StylesheetLoader for FromCache<'_> {
    fn load(&self, url: &str) -> Option<LoadedCss> {
        self.load_cow(url).map(std::borrow::Cow::into_owned)
    }

    fn load_cow(&self, url: &str) -> Option<std::borrow::Cow<'_, LoadedCss>> {
        let known = self.cache.get(url);
        self.complete.set(self.complete.get() && known.is_some());
        known?.as_ref().map(std::borrow::Cow::Borrowed)
    }

    fn changed(&self, link: NodeId, url: &str) -> Option<LoadedCss> {
        self.links.changed(link, url)
    }
}

/// Collects the sheets of the tree of `doc` from texts that are already here,
/// for layout questions of a running script; `own` are rules of the shell. With `hide`, `<noscript>` is not
/// displayed. Also returns whether nothing was missing.
pub(crate) fn sheets_from_cache(
    doc: &Document,
    cx: &StyleContext,
    (cache, links, own): (&CssCache, &LinkSheets, &str),
    known: &mut SheetCache,
    hide: bool,
) -> (SheetSet, bool) {
    let loader = FromCache::new(cache, links);
    let sheets = collect(doc, &cx.clone().with_loader(&loader), known, hide, own);
    (sheets, loader.complete.get())
}

/// Whether a sheet of the document may have an `@font-face` rule.
pub(crate) fn names_fonts(doc: &Document, cache: &CssCache) -> bool {
    let has = |text: &str| {
        const RULE: &[u8] = b"font-face";
        text.split('@').skip(1).any(|t| t.as_bytes().get(..RULE.len()).is_some_and(|t| t.eq_ignore_ascii_case(RULE)))
    };
    // An escaped name is as good as none here.
    cache.values().flatten().any(|c| has(&c.text))
        || doc
            .descendants(doc.root())
            .filter(|&n| doc.tag(n) == Some(a::STYLE))
            .any(|n| doc.children(n).filter_map(|c| doc.text(c)).any(has))
}

/// Whether there is an element whose content is only for pages without
/// scripts.
pub(crate) fn has_noscript(doc: &Document) -> bool {
    doc.may_have_tag(a::NOSCRIPT)
        && doc
            .descendants(doc.root())
            .any(|n| doc.tag(n) == Some(a::NOSCRIPT))
}

/// `collect_sheets`, and then the rules in `own`. With `hide`, `<noscript>` is not displayed.
fn collect(doc: &Document, cx: &StyleContext, known: &mut SheetCache, hide: bool, own: &str) -> SheetSet {
    const HIDE: &str = "noscript{display:none!important}";
    let hide = if hide && has_noscript(doc) { HIDE } else { "" };
    let last = format!("{own}{hide}");
    known.collect(doc, cx, (!last.is_empty()).then_some(&last))
}

/// A hash over everything `collect_sheets` reads: if it stays the same, the
/// sheet set does too. Those of shadow trees are in [`Scoped`] instead.
pub(crate) fn sheet_signature(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if ![a::STYLE, a::LINK, a::BASE]
        .into_iter()
        .any(|tag| doc.may_have_tag(tag))
    {
        return h.finish();
    }
    for id in doc.descendants(doc.root()) {
        let tag = doc.tag(id);
        if tag != Some(a::STYLE) && tag != Some(a::LINK) && tag != Some(a::BASE) {
            continue;
        }
        for name in [a::TYPE, a::MEDIA, a::REL, a::HREF, a::DISABLED] {
            doc.attr(id, name).hash(&mut h);
        }
        for c in doc.children(id) {
            doc.text(c).hash(&mut h);
        }
        u8::MAX.hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cx() -> StyleContext<'static> {
        StyleContext::new(1000.0, 800.0)
    }

    #[test]
    fn cached_sheet_is_borrowed_and_only_unknown_urls_are_incomplete() {
        let mut cache = CssCache::new();
        cache.insert("ready".into(), Some(LoadedCss::default()));
        cache.insert("failed".into(), None);
        let links = LinkSheets::default();
        let loader = FromCache::new(&cache, &links);
        assert!(matches!(
            loader.load_cow("ready"),
            Some(std::borrow::Cow::Borrowed(_))
        ));
        assert!(loader.load_cow("failed").is_none());
        assert!(loader.complete.get());
        assert!(loader.load_cow("pending").is_none());
        assert!(!loader.complete.get());
    }

    #[test]
    fn late_style_and_noscript_update_the_scan_results() {
        let mut doc = lean_dom::parse_html(b"<p>", None);
        let root = doc.document_element().unwrap();
        let empty = sheet_signature(&doc);
        assert!(!has_noscript(&doc));
        let no = doc.create_element("noscript");
        doc.append_child(root, no).unwrap();
        assert!(has_noscript(&doc));
        let style = doc.create_element("style");
        doc.append_child(root, style).unwrap();
        assert_ne!(sheet_signature(&doc), empty);
        doc.remove(style).unwrap();
        assert_eq!(sheet_signature(&doc), empty);
    }

    #[test]
    fn base_href_is_joined() {
        let url = Url::parse("https://a.test/dir/p.html").unwrap();
        let doc = lean_dom::parse_html(b"<head><base href='/other/'></head>", None);
        assert_eq!(document_base(&doc, &url).as_str(), "https://a.test/other/");
        let doc = lean_dom::parse_html(b"<head></head>", None);
        assert_eq!(document_base(&doc, &url), url);
        let doc = lean_dom::parse_html(b"<head><base href='javascript:x'></head>", None);
        assert_eq!(document_base(&doc, &url), url);
    }

    #[test]
    fn first_wave_filters_like_collect() {
        let html = br#"<head>
          <link rel=stylesheet href=a.css>
          <link rel="alternate stylesheet" href=b.css>
          <link rel=stylesheet href=c.css media="print">
          <link rel=icon href=d.png>
          <link rel=stylesheet href=e.css disabled>
          <style>@import "f.css"; p{}</style><style>p{}</style></head>"#;
        let doc = lean_dom::parse_html(html, None);
        let base = Url::parse("https://a.test/x/").unwrap();
        let wave = first_wave(&PageSecurity::new(&base, &[], None), &doc, &base, &cx(), false);
        let urls: Vec<_> = wave.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://a.test/x/a.css", "https://a.test/x/f.css"]
        );
    }

    #[test]
    fn escaped_import_keywords_reach_the_parser() {
        let base = Url::parse("https://a.test/").unwrap();
        for css in [r"@\69mport 'theme.css';", r"@impor\74 'theme.css';"] {
            assert_eq!(
                imports_of(css, Some(&base), false, &cx()),
                ["https://a.test/theme.css"]
            );
        }
    }

    #[test]
    fn imports_need_a_parse_only_when_present() {
        let base = Url::parse("https://a.test/s/main.css").unwrap();
        assert!(imports_of("p { color: red }", Some(&base), false, &cx()).is_empty());
        let unrelated = "/* @ */ @media print {} /* @impor */";
        assert!(imports_of(unrelated, Some(&base), false, &cx()).is_empty());
        let got = imports_of(
            "/* @ */ @IMPORT url(x.css); @import 'y.css' print;",
            Some(&base),
            false,
            &cx(),
        );
        assert_eq!(got, vec!["https://a.test/s/x.css"]);
    }

    #[test]
    fn decoding() {
        let mut r = Response {
            status: 200,
            headers: vec![],
            body: b"\xEF\xBB\xBFp{}".to_vec(),
            final_url: "http://a/x.css".into(),
            mime: "text/css".into(),
            charset: None,
        };
        let css = decode_css("http://a/x.css", Ok(r.clone())).unwrap();
        assert_eq!(css.text, "p{}");
        assert!(css.final_url.is_none());
        r.charset = Some("iso-8859-1".into());
        r.body = vec![b'a', 0xE9];
        r.final_url = "http://a/y.css".into();
        let css = decode_css("http://a/x.css", Ok(r.clone())).unwrap();
        assert_eq!(css.text, "a\u{e9}");
        assert_eq!(css.final_url.as_deref(), Some("http://a/y.css"));
        r.status = 404;
        assert!(decode_css("u", Ok(r.clone())).is_err());
        r.status = 200;
        r.mime = "text/html".into();
        assert!(decode_css("u", Ok(r)).is_err());
        assert!(decode_css("u", Err("boom".into())).is_err());
    }
}
