//! The history form sends the address itself. Its position can change in another window.
use super::*;
use crate::settings::FORM;

const PAGE: usize = 50;
const QUERY: usize = 256;

pub(crate) fn is_history(url: &str) -> bool {
    url.split('?')
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("about:history"))
}

fn field(url: &Url, key: &str) -> String {
    url.query_pairs()
        .take(6)
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

fn filter(url: &Url) -> (String, usize) {
    (
        field(url, "q").chars().take(QUERY).collect(),
        field(url, "page")
            .parse::<usize>()
            .unwrap_or(0)
            .min(MOST / PAGE),
    )
}

impl Visits {
    /// Only called for a user submission from our own history page. Never put a
    /// destructive action in an address that can be reloaded.
    pub(crate) fn submit(&mut self, form: &Url) -> (String, bool) {
        let (q, page) = filter(form);
        let before = self.len();
        let remove = field(form, "remove");
        let host = field(form, "host");
        if !remove.is_empty() {
            self.list.retain(|v| v.url != remove);
        } else if !host.is_empty() {
            self.list
                .retain(|v| !Url::parse(&v.url).is_ok_and(|u| u.host_str() == Some(host.as_str())));
        }
        let q = crate::urlbar::encode_query(&q);
        (
            format!("about:history?q={q}&page={page}"),
            self.len() != before,
        )
    }

    pub(crate) fn page(&self, now: u64, address: &str, german: bool) -> String {
        let (q, page) = Url::parse(address)
            .ok()
            .as_ref()
            .map(filter)
            .unwrap_or_default();
        let typed = q.trim().to_lowercase();
        let words: Vec<_> = typed.split_whitespace().collect();
        let hits: Vec<_> = self
            .list
            .iter()
            .rev()
            .filter(|v| words.is_empty() || rank(&v.url, &v.title, &typed, &words).is_some())
            .collect();
        let page = page.min(hits.len().saturating_sub(1) / PAGE);
        let q = escape(&q);
        let (heading, search, remove, site, prev, next) = if german {
            (
                "Verlauf",
                "Suchen",
                "Löschen",
                "Alle Einträge löschen für",
                "Zurück",
                "Weiter",
            )
        } else {
            (
                "History",
                "Search",
                "Delete",
                "Delete all entries for",
                "Previous",
                "Next",
            )
        };
        let mut html = format!("<!doctype html><meta charset=utf-8><title>{heading}</title>{STYLE}<main><h1>{heading}</h1>
            <form method=get action=\"{FORM}\"><input name=q maxlength={QUERY} value=\"{q}\"><button>{search}</button></form>");
        let action = |key: &str, value: &str, label: &str, at: usize| {
            format!(
            "<form style=\"display:inline\" method=get action=\"{FORM}\"><input type=hidden name=q value=\"{q}\">
            <input type=hidden name=page value={at}><input type=hidden name={key} value=\"{value}\"><button>{label}</button></form>")
        };
        if hits.is_empty() {
            html.push_str(if german {
                "<p>Keine Einträge.</p>"
            } else {
                "<p>No entries.</p>"
            });
        }
        let mut last = "";
        for v in hits.iter().skip(page * PAGE).take(PAGE) {
            let (en, de) = match now.saturating_sub(v.last) {
                0..HOUR => ("Last hour", "Letzte Stunde"),
                HOUR..DAY => ("Last 24 hours", "Letzte 24 Stunden"),
                age if age < 7 * DAY => ("Last 7 days", "Letzte 7 Tage"),
                age if age < 30 * DAY => ("Last 30 days", "Letzte 30 Tage"),
                _ => ("Older", "Älter"),
            };
            let when = if german { de } else { en };
            if when != last {
                last = when;
                html.push_str(&format!("<h2>{when}</h2>"));
            }
            let title = if v.title.is_empty() { &v.url } else { &v.title };
            let url = escape(&v.url);
            html.push_str(&format!(
                "<p><a href=\"{url}\">{}</a><br><small>{url}</small></p>",
                escape(title)
            ));
            html.push_str(&action("remove", &url, remove, page));
            if let Ok(u) = Url::parse(&v.url) {
                let host = escape(u.host_str().unwrap_or_default());
                html.push_str(&action("host", &host, &format!("{site} {host}"), page));
            }
        }
        html.push_str("<hr>");
        if page > 0 {
            html.push_str(&action("move", "prev", prev, page - 1));
        }
        if (page + 1) * PAGE < hits.len() {
            html.push_str(&action("move", "next", next, page + 1));
        }
        data_url(&html)
    }
}

#[test]
fn oldest_hit_and_deletions_survive_reload() {
    let mut visits = Visits::default();
    visits.add("https://a.test/first", "Oldest hit", 1);
    visits.add("http://a.test:80/second", "", 2);
    visits.add("https://a.test/third", "", 3);
    for i in 0..1500 {
        visits.add(&format!("https://b.a.test/{i}"), "", 4);
    }
    let submit =
        |v: &mut Visits, query: &str| v.submit(&Url::parse(&format!("{FORM}?{query}")).unwrap());
    let (last, _) = submit(&mut visits, "page=30");
    assert!(crate::pages::percent_decode(&visits.page(5, &last, false)).contains("Oldest hit"));
    let (page, _) = submit(&mut visits, "q=oldest+a.test");
    let html = crate::pages::percent_decode(&visits.page(5, &page, true));
    assert!(html.contains("Oldest hit") && html.contains("Löschen") && !html.contains("second"));
    assert!(submit(&mut visits, "remove=https://a.test/first").1);
    let mut visits = Visits::parse(&visits.to_bytes());
    assert!(!visits.contains("https://a.test/first") && visits.contains("https://a.test/third"));
    assert!(submit(&mut visits, "host=a.test").1);
    assert_eq!(Visits::parse(&visits.to_bytes()).len(), 1500);
}
