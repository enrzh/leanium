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

/// Colours for a light system and a dark one. Controls keep the border that they have, by which
/// they are drawn as such.
pub(crate) const STYLE: &str =
    "<style>body{font:16px/1.5 system-ui,sans-serif;color:#333;background:#f7f7f8;margin:0}\
    main{max-width:560px;margin:96px auto;padding:0 24px}h1{font-size:24px;margin:0 0 12px}\
    p{margin:0 0 12px;overflow-wrap:anywhere}small{color:#666}\
    @media (prefers-color-scheme:dark){body{color:#e8eaed;background:#202124}small{color:#9aa0a6}\
    a:any-link{color:#8ab4f8}input:not([type=checkbox]),textarea,select,button{color:#e8eaed;background-color:#3c4043}\
    ::placeholder{color:#bdc1c6}}</style>";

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

    /// The value of a property in the first rule for `of` in a style.
    fn color(css: &str, of: &str, name: &str) -> lean_paint::Color {
        let rule = css.split('}').find_map(|r| r.rsplit_once('{').filter(|r| r.0.trim().ends_with(of))).unwrap_or_else(|| panic!("{of}")).1;
        let value = rule.split(';').find_map(|d| d.trim().strip_prefix(name)?.strip_prefix(":#")).unwrap_or_else(|| panic!("{of} {name}"));
        let digits: String = if value.len() == 3 { value.chars().flat_map(|c| [c, c]).collect() } else { value.to_owned() };
        let [_, r, g, b] = u32::from_str_radix(&digits, 16).unwrap().to_be_bytes();
        lean_paint::Color::rgb(r, g, b)
    }

    #[test]
    fn own_pages_can_be_read_in_both_looks() {
        let (light, dark) = STYLE.split_once("@media (prefers-color-scheme:dark){").unwrap();
        let controls = "select,button";
        let (page, night) = (color(light, "body", "background"), color(dark, "body", "background"));
        let control = color(dark, controls, "background-color");
        for (what, ink, ground) in [
            ("text", color(light, "body", "color"), page),
            ("small", color(light, "small", "color"), page),
            ("link", lean_paint::Color::rgb(0, 0, 0xee), page),
            ("dark text", color(dark, "body", "color"), night),
            ("dark small", color(dark, "small", "color"), night),
            ("dark link", color(dark, "a:any-link", "color"), night),
            ("dark control", color(dark, controls, "color"), control),
            ("dark hint", color(dark, "::placeholder", "color"), control),
        ] {
            let is = crate::colors::contrast(ink, ground);
            assert!(is >= 4.5, "{what}: {is:.2}");
        }
        for page in [builtin("about:newtab").unwrap(), error("https://x.test/", "no")] {
            assert!(percent_decode(&page).contains("prefers-color-scheme:dark"));
        }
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
