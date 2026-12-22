//! Style sheets: parallel prefetch of links and `@import`s, then `collect_sheets`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use lean_dom::{atoms as a, Document, NodeKind};
use lean_net::{Client, Response};
use lean_style::{
    collect_sheets, LoadedCss, MediaQueryList, SheetOptions, SheetSet, StyleContext, Stylesheet, Url,
};

use crate::options::{Budget, LoadOptions};
use crate::page::{ResourceError, ResourceKind};
use crate::pool::{fetch_all, fetch_one, Job};

const ACCEPT_CSS: &str = "text/css,*/*;q=0.1";
/// Longest chain of `@import`s that is prefetched wave by wave.
const MAX_WAVES: usize = 8;

/// The `<base href>` of a document joined to its URL (first `<base>` with an `href`).
pub(crate) fn document_base(doc: &Document, url: &Url) -> Url {
    let href = doc
        .descendants(doc.root())
        .filter(|&n| doc.tag(n) == Some(a::BASE) && doc.is_html_element(n))
        .find_map(|n| doc.attr(n, a::HREF));
    href.and_then(|h| url.join(h.trim()).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https" | "file"))
        .unwrap_or_else(|| url.clone())
}

/// What `collect_sheets` will ask for first: `<link rel=stylesheet>` hrefs and
/// the `@import`s of inline `<style>`, with the same filters it applies.
fn first_wave(doc: &Document, base: &Url, cx: &StyleContext, quirks: bool) -> Vec<String> {
    let media_ok = |n| {
        doc.attr(n, a::MEDIA)
            .is_none_or(|m| MediaQueryList::parse(m).matches(cx))
    };
    let mut urls = Vec::new();
    for id in doc.descendants(doc.root()) {
        match doc.tag(id) {
            Some(a::STYLE) => {
                let kind = doc.attr(id, a::TYPE).unwrap_or("").trim();
                if !(kind.is_empty() || kind.eq_ignore_ascii_case("text/css")) || !media_ok(id) {
                    continue;
                }
                let mut css = String::new();
                for c in doc.children(id).filter(|&c| doc.kind(c) == Some(NodeKind::Text)) {
                    css.push_str(doc.text(c).unwrap_or(""));
                }
                urls.extend(imports_of(&css, Some(base), quirks, cx));
            }
            Some(a::LINK) if doc.is_html_element(id) => {
                let rel = doc.attr(id, a::REL).unwrap_or("");
                let has = |k: &str| rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case(k));
                let kind = doc.attr(id, a::TYPE).unwrap_or("").trim();
                if !has("stylesheet")
                    || has("alternate")
                    || doc.attr(id, a::DISABLED).is_some()
                    || !(kind.is_empty() || kind.to_ascii_lowercase().starts_with("text/css"))
                    || !media_ok(id)
                {
                    continue;
                }
                if let Some(href) = doc.attr(id, a::HREF).map(str::trim).filter(|h| !h.is_empty()) {
                    if let Ok(u) = base.join(href) {
                        urls.push(String::from(u));
                    }
                }
            }
            _ => {}
        }
    }
    urls
}

/// Absolute URLs of the `@import`s that apply, parsing only if the text has one.
fn imports_of(css: &str, base: Option<&Url>, quirks: bool, cx: &StyleContext) -> Vec<String> {
    if !css.as_bytes().windows(7).any(|w| w.eq_ignore_ascii_case(b"@import")) {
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

/// Decodes a fetched sheet, or says why it is unusable.
fn decode_css(url: &str, res: Result<Response, String>) -> Result<LoadedCss, String> {
    let resp = res?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("HTTP {}", resp.status));
    }
    if resp.mime == "text/html" {
        return Err("not a style sheet (text/html)".into());
    }
    let encoding = resp
        .charset
        .as_deref()
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    // `decode` honours a byte order mark over the label, as CSS asks.
    let (text, _, _) = encoding.decode(&resp.body);
    let final_url = (resp.final_url != url).then_some(resp.final_url);
    Ok(LoadedCss {
        text: text.into_owned(),
        final_url,
    })
}

pub(crate) struct CssOutcome {
    pub sheets: SheetSet,
    pub late_fetches: usize,
}

/// Fetches the sheets of `doc` in parallel waves (links first, then the
/// `@import`s found in what came back) and builds the cascade's sheet set.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_sheets(
    client: &Client,
    doc: &Document,
    page_url: &Url,
    base: &Url,
    cx: &StyleContext,
    opts: &LoadOptions,
    budget: &Budget,
    errors: &mut Vec<ResourceError>,
) -> CssOutcome {
    let quirks = doc.quirks_mode() == lean_dom::QuirksMode::Quirks;
    let referrer = matches!(page_url.scheme(), "http" | "https").then(|| page_url.to_string());
    let job = |url: String| Job {
        url,
        accept: ACCEPT_CSS,
        max_bytes: opts.max_stylesheet_bytes,
        timeout: opts.request_timeout,
        referrer: referrer.clone(),
    };

    let mut cache: HashMap<String, Option<LoadedCss>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut frontier = first_wave(doc, base, cx, quirks);
    for _ in 0..MAX_WAVES {
        frontier.retain(|u| seen.insert(u.clone()));
        if frontier.is_empty() {
            break;
        }
        let jobs: Vec<Job> = frontier.iter().cloned().map(job).collect();
        let results = fetch_all(client, &jobs, opts.workers, budget);
        let mut next = Vec::new();
        for (url, res) in frontier.iter().zip(results) {
            match decode_css(url, res) {
                Ok(css) => {
                    let sheet_base = Url::parse(css.final_url.as_deref().unwrap_or(url)).ok();
                    next.extend(imports_of(&css.text, sheet_base.as_ref(), quirks, cx));
                    cache.insert(url.clone(), Some(css));
                }
                Err(message) => {
                    errors.push(ResourceError {
                        url: url.clone(),
                        kind: ResourceKind::Stylesheet,
                        message,
                    });
                    cache.insert(url.clone(), None);
                }
            }
        }
        frontier = next;
    }

    // `collect_sheets` asks for sheets one at a time; serve them from the
    // prefetch. A miss is fetched on the spot and counted.
    let cache = RefCell::new(cache);
    let late = Cell::new(0usize);
    let late_errors = RefCell::new(Vec::new());
    let loader = |url: &str| -> Option<LoadedCss> {
        if let Some(found) = cache.borrow_mut().remove(url) {
            return found;
        }
        late.set(late.get() + 1);
        match decode_css(url, fetch_one(client, &job(url.to_owned()), budget)) {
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
    let sheets = collect_sheets(doc, &cx.clone().with_loader(&loader));
    errors.extend(late_errors.into_inner());
    CssOutcome {
        sheets,
        late_fetches: late.get(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cx() -> StyleContext<'static> {
        StyleContext::new(1000.0, 800.0)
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
        let urls = first_wave(&doc, &base, &cx(), false);
        assert_eq!(urls, vec!["https://a.test/x/a.css", "https://a.test/x/f.css"]);
    }

    #[test]
    fn imports_need_a_parse_only_when_present() {
        let base = Url::parse("https://a.test/s/main.css").unwrap();
        assert!(imports_of("p { color: red }", Some(&base), false, &cx()).is_empty());
        let got = imports_of("@IMPORT url(x.css); @import 'y.css' print;", Some(&base), false, &cx());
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
