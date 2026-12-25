//! Pages the browser makes itself, as `data:` URLs that go through the same
//! pipeline as any other page.

/// Percent-encodes HTML for a `data:` URL.
pub(crate) fn data_url(html: &str) -> String {
    let mut out = String::from("data:text/html;charset=utf-8,");
    for b in html.bytes() {
        match b {
            b'%' | b'#' | b'?' | b'"' | 0..=0x20 | 0x7f.. => out.push_str(&format!("%{b:02X}")),
            _ => out.push(b as char),
        }
    }
    out
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) const STYLE: &str =
    "<style>body{font:16px/1.5 system-ui,sans-serif;color:#333;background:#f7f7f8;margin:0}\
    main{max-width:560px;margin:96px auto;padding:0 24px}h1{font-size:24px;margin:0 0 12px}\
    p{margin:0 0 12px;overflow-wrap:anywhere}small{color:#777}</style>";

/// The contents of `about:` pages.
pub fn builtin(url: &str) -> Option<String> {
    if !url.get(..6)?.eq_ignore_ascii_case("about:") {
        return None;
    }
    Some(data_url(&match &url[6..] {
        "newtab" => format!(
            "<!doctype html><title>New tab</title>{STYLE}<main><h1>Leanium</h1>\
             <p>Type an address or a search term above.</p></main>"
        ),
        _ => "<!doctype html>".to_owned(),
    }))
}

/// The page shown when `url` could not be loaded.
pub fn error(url: &str, message: &str) -> String {
    data_url(&format!(
        "<!doctype html><title>Cannot open page</title>{STYLE}<main><h1>This page cannot be opened</h1>\
         <p>{}</p><p><small>{}</small></p></main>",
        escape(message),
        escape(url)
    ))
}

/// Decodes `%XX`; damaged sequences stay as they are.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_cannot_inject_markup() {
        let page = percent_decode(&error("https://x.test/<script>", "a & b <img>"));
        assert!(!page.contains("<script>") && !page.contains("<img>"));
        assert!(page.contains("a &amp; b"));
    }

    #[test]
    fn builtin_pages() {
        assert!(builtin("about:newtab").is_some() && builtin("ABOUT:blank").is_some());
        assert!(builtin("https://about.test").is_none() && builtin("é").is_none());
    }

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("a%20b%zz%C3%BC%"), "a b%zzü%");
    }
}
