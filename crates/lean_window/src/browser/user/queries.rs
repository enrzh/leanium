//! Only a user edit can arm a request. One outstanding fetch per window.
use super::{Browser, Choice, Duration, Instant, Row, State, ROWS};
use crate::ext::json::Json;
use crate::urlbar::encode_query;
use lean_net::{
    AddressPolicy, AddressSpace, CacheMode, Client, RedirectMode, Request, RequestCookies,
};
use lean_style::Url;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

#[derive(Default)]
pub(super) struct Queries {
    pending: Option<(Instant, String)>,
    running: Option<Receiver<Vec<String>>>,
    current: bool,
    engine: Option<String>,
}

impl Queries {
    pub(super) fn awaiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn clear(&mut self) {
        self.pending = None;
        self.current = false;
        self.engine = None;
    }

    fn result(&mut self) -> Option<Vec<String>> {
        let reply = self.running.as_ref()?.try_recv();
        if matches!(reply, Err(TryRecvError::Empty)) {
            return None;
        }
        self.running = None;
        reply.ok().filter(|_| self.current)
    }
}

impl State {
    pub(in crate::browser) fn query_at(&self) -> Option<Instant> {
        self.queries
            .pending
            .as_ref()
            .filter(|_| self.queries.running.is_none())
            .map(|p| p.0)
    }
}

fn endpoint(engine: &str) -> Option<&'static str> {
    let url = Url::parse(engine).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    match url.host_str()? {
        "html.duckduckgo.com" | "duckduckgo.com" | "www.duckduckgo.com" => {
            Some("https://duckduckgo.com/ac/?type=list&q=")
        }
        "google.com" | "www.google.com" | "google.de" | "www.google.de" => {
            Some("https://suggestqueries.google.com/complete/search?client=firefox&q=")
        }
        "bing.com" | "www.bing.com" => Some("https://www.bing.com/osjson.aspx?query="),
        _ => None,
    }
}

// Conservative even for partial input. Exclude punctuation, mixed case inside
// words, numbers, long tokens and explicit mentions of secrets.
fn eligible(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text.trim() == text
        && text.chars().all(|c| c == ' ' || c.is_alphabetic())
        && text.split_whitespace().all(|word| {
            word.len() <= 32
                && !word.chars().skip(1).any(char::is_uppercase)
                && !matches!(
                    word.to_ascii_lowercase().as_str(),
                    "localhost"
                        | "www"
                        | "http"
                        | "https"
                        | "ftp"
                        | "file"
                        | "password"
                        | "passwort"
                        | "secret"
                        | "token"
                        | "passwd"
                )
        })
}

fn parse(body: &[u8], query: &str) -> Option<Vec<String>> {
    let json = Json::parse(std::str::from_utf8(body).ok()?)?;
    let items = json.items();
    let list = match items.first()? {
        Json::Text(echo) if echo == query => items.get(1)?.items(),
        Json::Object(_) => items,
        _ => return None,
    };
    Some(
        list.iter()
            .filter_map(|v| v.text().or_else(|| v.get("phrase")?.text()))
            .filter(|s| {
                !s.trim().is_empty()
                    && *s != query
                    && s.len() <= 256
                    && !s.contains(char::is_control)
            })
            .take(4)
            .map(str::to_owned)
            .collect(),
    )
}

fn fetch(client: &Client, endpoint: &str, query: &str) -> Option<Vec<String>> {
    let mut r = Request::get(format!("{endpoint}{}", encode_query(query)));
    r.timeout = Some(Duration::from_secs(3));
    r.max_response_bytes = Some(32 << 10);
    r.redirects = RedirectMode::Manual;
    r.cookies = RequestCookies::Omit;
    r.cache_mode = CacheMode::NoStore;
    r.disk_cache = false;
    r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
    let response = client.fetch(&r).ok()?;
    if response.status != 200 {
        return None;
    }
    parse(&response.body, query)
}

impl Browser {
    pub(super) fn prepare_query(&mut self, text: &str, rows: &mut Vec<Row>) {
        if self.is_private()
            || self.options.local_only
            || self.composing.is_some()
            || !eligible(text)
        {
            return;
        }
        let engine = self.search_url();
        if endpoint(&engine).is_none() {
            return;
        }
        let store = self.home_store();
        let (choice, german) = (store.settings.suggestions, store.german);
        drop(store);
        if choice == Some(false) {
            return;
        }
        self.user.queries.engine = Some(engine);
        if choice.is_none() {
            let label = if german {
                "Eingaben für Vorschläge an die Suchmaschine senden – Aktivieren"
            } else {
                "Send typing to the search engine for suggestions – Turn on"
            };
            rows.push(Row {
                label: label.into(),
                choice: Choice::Enable,
            });
        } else if text.chars().nth(1).is_some() {
            self.user.queries.pending =
                Some((Instant::now() + Duration::from_millis(300), text.into()));
        }
    }

    pub(in crate::browser) fn tend_queries(&mut self, now: Instant) {
        let reply = self.user.queries.result();
        let Some(engine) = self.user.queries.engine.as_ref() else {
            return;
        };
        let consent = self.home_store().settings.suggestions;
        let offer = self
            .user
            .found
            .iter()
            .any(|r| matches!(r.choice, Choice::Enable));
        if !self.focused
            || self.edit.text() != self.user.typed
            || self.user.whole.is_some()
            || self.is_private()
            || self.finds()
            || *engine != self.search_url()
            || consent != if offer { None } else { Some(true) }
        {
            self.user.queries.clear();
            self.user
                .found
                .retain(|r| !matches!(r.choice, Choice::Enable | Choice::Search(_)));
            self.user.at = None;
            self.dirty = true;
            return;
        }
        let Some(endpoint) = endpoint(engine) else {
            return;
        };
        if let Some(words) = reply {
            let rows = &mut self.user.found;
            for term in words.into_iter().take(ROWS.saturating_sub(rows.len())) {
                rows.push(Row {
                    label: format!("⌕  {term}"),
                    choice: Choice::Search(term),
                });
            }
            self.dirty = true;
        }
        if self.user.query_at().is_none_or(|at| at > now) {
            return;
        }
        let Some((_, query)) = self.user.queries.pending.take() else {
            return;
        };
        let (client, wake) = (self.shared.client.clone(), self.waker.clone());
        let (send, receive) = channel();
        if std::thread::Builder::new()
            .name("suggestions".into())
            .spawn(move || {
                let _ = send.send(fetch(&client, endpoint, &query).unwrap_or_default());
                wake();
            })
            .is_ok()
        {
            self.user.queries.current = true;
            self.user.queries.running = Some(receive);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_queries_and_known_providers() {
        for s in [
            "https://example.test",
            "abc.de",
            "localhost",
            "a@b",
            "/tmp/file",
            "C:\\User",
            "P4ssword",
            "aSecret",
            "password hello",
            "123456",
            "@tabs foo",
        ] {
            assert!(!eligible(s), "{s}");
        }
        assert!(eligible("wett") && eligible("Wetter München"));
        assert!(endpoint("https://google.com.test/?q=%s").is_none());
        assert!(endpoint("https://html.duckduckgo.com/html/?q=%s").is_some());
        assert_eq!(
            parse(br#"["wett",["wetter"]]"#, "wett").unwrap(),
            ["wetter"]
        );
        assert!(parse(br#"["wett",["wetter"]]"#, "weiter").is_none());
    }

    #[test]
    fn replies_can_only_offer_searches() {
        let options = crate::browser::Options {
            search_url: "https://www.bing.com/search?q=%s".into(),
            ..Default::default()
        };
        let mut b = Browser::new(options, (620, 400), 1.0, std::sync::Arc::new(|| {}));
        b.home_store().settings.suggestions = Some(true);
        b.focus_address();
        b.edit.set("wett");
        b.suggest();
        let (send, receive) = channel();
        let query = &mut b.user.queries;
        query.pending = None;
        query.running = Some(receive);
        query.current = true;
        send.send(vec!["about:settings".to_owned()]).unwrap();
        b.tend_queries(Instant::now());
        assert!(
            matches!(&b.user.found[..], [super::Row { choice: Choice::Search(term), .. }] if term == "about:settings")
        );
    }

    #[test]
    fn retyping_the_same_query_drops_the_old_answer() {
        let (send, receive) = channel();
        let mut q = Queries {
            current: true,
            running: Some(receive),
            ..Default::default()
        };
        q.clear();
        q.pending = Some((Instant::now(), "wett".into()));
        send.send(vec!["old".into()]).unwrap();
        assert!(q.result().is_none() && q.running.is_none());
    }
}
