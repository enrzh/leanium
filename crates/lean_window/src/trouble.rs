//! Why a page did not come, in words for the user, and what he can do about it.

use lean_style::Url;

use crate::pages::{data_url, escape, STYLE};
use crate::settings::FORM;

/// What has gone wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// This machine is in no network.
    Offline,
    /// Nobody knows the host.
    NoHost,
    Refused,
    Silent,
    /// The certificate is not one for this host, or nobody vouches for it.
    Untrusted,
    /// There is no encryption with it.
    NotSecure,
    Garbled,
    Circle,
    TooLarge,
    Forbidden,
    File,
    Address,
    Other,
}

/// What the window has to know of an error page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble {
    /// It may go once the network has changed.
    pub(crate) waits: bool,
    /// The machine was in no network.
    pub(crate) offline: bool,
    /// See [`Navigation::guessed`](lean_shell::session::Navigation::guessed).
    pub(crate) guessed: bool,
    /// The address without encryption, which the page offers.
    pub(crate) plain: Option<String>,
}

/// What did not come.
pub(crate) struct Failed<'a> {
    pub url: &'a str,
    /// What the network layer says.
    pub message: &'a str,
    pub guessed: bool,
    /// It was the answer to a form.
    pub posted: bool,
    pub online: bool,
    /// The host has said that it is never to be asked without encryption.
    pub strict: bool,
}

fn cause(message: &str, online: bool) -> Cause {
    let lower = message.to_ascii_lowercase();
    let has = |part: &str| lower.contains(part);
    let cause = if has("blocked: ") {
        Cause::Forbidden
    } else if has("dns error") {
        Cause::NoHost
    } else if has("tls error") {
        if has("certificate") { Cause::Untrusted } else { Cause::NotSecure }
    } else if has("connection error") {
        Cause::Refused
    } else if has("timed out") {
        Cause::Silent
    } else if has("http protocol error") {
        Cause::Garbled
    } else if has("too many redirects") {
        Cause::Circle
    } else if has("response larger than") {
        Cause::TooLarge
    } else if has("i/o error") {
        Cause::File
    } else if has("unsupported scheme") || has("invalid url") {
        Cause::Address
    } else {
        Cause::Other
    };
    match cause {
        Cause::NoHost | Cause::Refused | Cause::Silent if !online => Cause::Offline,
        other => other,
    }
}

/// The same address without encryption.
pub(crate) fn plain(url: &str) -> Option<Url> {
    let mut url = Url::parse(url).ok().filter(|u| u.scheme() == "https")?;
    url.set_scheme("http").ok()?;
    Some(url)
}

/// The page that explains it, and what the window has to know of that.
pub(crate) fn explain(f: &Failed) -> (String, Trouble) {
    let parsed = Url::parse(f.url).ok();
    let host = parsed.as_ref().and_then(Url::host_str).unwrap_or("The site").to_owned();
    // The own machine is there without any network.
    let own = host == "localhost" || host.ends_with(".localhost") || host.starts_with("127.") || host == "[::1]";
    let cause = cause(f.message, f.online || own);
    let (title, says) = match cause {
        Cause::Offline => ("You are not connected", "This computer is in no network at the moment. The page is loaded again by itself once it is.".to_owned()),
        Cause::NoHost => ("There is no such site", format!("Nobody knows an address for {host}. Is it written as it should be?")),
        Cause::Refused => ("The site cannot be reached", format!("{host} does not take the connection. It may be switched off, or something on the way does not let it through.")),
        Cause::Silent => ("The site does not answer", format!("{host} has not answered in time. It may be busy, or not there at the moment.")),
        Cause::Untrusted => (
            "This connection is not safe",
            format!("{host} cannot prove that it is the site it says it is. Somebody may be in between, or its certificate has run out. Nothing was sent to it."),
        ),
        Cause::NotSecure => ("There is no safe connection", format!("{host} and Leanium could not agree on how to encrypt the connection.")),
        Cause::Garbled => ("The site has sent something broken", format!("What came from {host} is no answer that a browser can read.")),
        Cause::Circle => ("The site leads in a circle", format!("{host} has sent Leanium from one address to the next too many times. Deleting its cookies may help.")),
        Cause::TooLarge => ("The page is too large", "It is larger than what Leanium opens as a page.".to_owned()),
        Cause::Forbidden => ("This page may not be opened from there", "The page or the setting that led here does not allow this address.".to_owned()),
        Cause::File => ("The file cannot be opened", "It is not there any more, or may not be read.".to_owned()),
        Cause::Address => ("This address cannot be opened", "Leanium does not know what to do with it.".to_owned()),
        Cause::Other => ("This page cannot be opened", String::new()),
    };
    // Where a certificate is wrong somebody may want just this. Where none is, there may be
    // nothing but the other way.
    let bare = f.guessed && !f.posted && !f.strict && matches!(cause, Cause::Refused | Cause::Silent | Cause::NotSecure | Cause::Garbled);
    let plain = plain(f.url).filter(|_| bare).map(String::from);
    let mut more = String::new();
    if f.posted {
        more.push_str("<p>It is not known whether what you have sent has arrived. Go back to send it once more.</p>");
    }
    let button = |key: &str, label: &str| format!("<form method=get action=\"{FORM}\"><p><input type=hidden name={key} value=yes><button>{label}</button></p></form>");
    more.push_str(&button("again", "Try again"));
    if plain.is_some() {
        more.push_str(&format!(
            "<h2>Open it without encryption?</h2><p>You have typed no <b>https://</b>, and Leanium has tried only that. {} may be a site without it. \
             Then anyone on the way can read and change what you see there and what you type.</p>{}",
            escape(&host),
            button("plain", "Open without encryption")
        ));
    }
    let page = data_url(&format!(
        "<!doctype html><title>Cannot open page</title>{STYLE}<main><h1>{title}</h1><p>{}</p>{more}\
         <p><small>{}</small></p><p><small>{}</small></p></main>",
        escape(&says),
        escape(f.url),
        escape(f.message)
    ));
    let waits = matches!(cause, Cause::Offline | Cause::NoHost | Cause::Refused | Cause::Silent) && !f.posted;
    (page, Trouble { waits, offline: cause == Cause::Offline, guessed: f.guessed, plain })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::percent_decode;

    fn failed(message: &str) -> Failed<'_> {
        Failed { url: "https://nas.test:5000/x", message, guessed: true, posted: false, online: true, strict: false }
    }

    #[test]
    fn each_cause_has_its_words() {
        for (message, says) in [
            ("DNS error: failed to lookup address", "no such site"),
            ("connection error: Connection refused", "cannot be reached"),
            ("timed out", "does not answer"),
            ("TLS error: invalid peer certificate: Expired", "is not safe"),
            ("TLS error: tls handshake eof", "no safe connection"),
            ("HTTP protocol error: x", "something broken"),
            ("too many redirects", "in a circle"),
            ("response larger than 5 bytes", "too large"),
            ("blocked: DNS error", "may not be opened from there"),
            ("I/O error: no such file", "file cannot be opened"),
            ("the page process has ended", "page cannot be opened"),
        ] {
            let page = percent_decode(&explain(&failed(message)).0);
            assert!(page.contains(says) && page.contains("Try again") && page.contains(message), "{message}: {page}");
        }
    }

    #[test]
    fn without_a_network_that_is_the_cause() {
        let of = |url, message| explain(&Failed { url, online: false, ..failed(message) });
        let (page, t) = of("https://a.test/", "DNS error: x");
        assert!(percent_decode(&page).contains("not connected") && t.waits && t.offline && t.plain.is_none());
        let (page, t) = of("http://127.0.0.1:1/", "connection error: x");
        assert!(percent_decode(&page).contains("cannot be reached") && !t.offline);
        assert!(!of("https://a.test/", "TLS error: certificate").1.waits);
    }

    #[test]
    fn no_encryption_is_offered_only_where_it_was_a_guess() {
        let plain = |f: Failed| {
            let (page, t) = explain(&f);
            assert_eq!(percent_decode(&page).contains("without encryption"), t.plain.is_some());
            t.plain
        };
        let refused = "connection error: refused";
        assert_eq!(plain(failed(refused)).as_deref(), Some("http://nas.test:5000/x"));
        assert_eq!(plain(failed("TLS error: handshake")).as_deref(), Some("http://nas.test:5000/x"));
        assert_eq!(plain(failed("TLS error: invalid peer certificate: UnknownIssuer")), None);
        assert_eq!(plain(failed("DNS error: x")), None);
        assert_eq!(plain(Failed { guessed: false, ..failed(refused) }), None);
        assert_eq!(plain(Failed { strict: true, ..failed(refused) }), None);
        assert_eq!(plain(Failed { posted: true, ..failed(refused) }), None);
        assert_eq!(plain(Failed { url: "http://nas.test/", ..failed(refused) }), None);
    }

    #[test]
    fn nothing_that_comes_from_outside_is_markup() {
        let page = percent_decode(&explain(&Failed { url: "https://x.test/<script>", ..failed("a & b <img>") }).0);
        assert!(!page.contains("<script>") && !page.contains("<img>") && page.contains("a &amp; b"));
        assert!(page.contains("prefers-color-scheme:dark"));
    }
}
