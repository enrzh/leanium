//! What the user keeps in the profile: settings, bookmarks, the pages that were
//! seen, and the tabs to open again.

use std::sync::Arc;

use lean_net::Profile;
use lean_shell::session::Navigation;
use lean_shell::settings::{self, HEAD};

use crate::bookmarks::{self, Bookmarks};
use crate::ext::store::Extensions;
use crate::filters::Filters;
use crate::pages::{data_url, escape, STYLE};
use crate::passwords::Passwords;
use crate::recover::Saved;
use crate::permissions::Permissions;
use crate::shelved::Shelved;
use crate::updates::Updates;
use crate::visits::Visits;
use crate::zoom::Zooms;

/// Whether pages get processes of their own if neither the command line nor the
/// settings say anything. This is the line to turn over: what does not work then yet,
/// and what has to be measured before, is in "Processes" in `ARCHITECTURE.md`.
pub const PAGE_PROCESSES: bool = false;

/// Bytes of the list of tabs, more than [`Saved::to_bytes`] ever makes.
const MAX_SESSION: usize = 4 << 20;

/// Where the form of `about:settings` is sent. The window takes it from there;
/// the name leads nowhere, should it ever get to the network.
pub(crate) const FORM: &str = "https://settings.leanium.invalid/";

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Settings {
    /// Search engine; `%s` stands for the search term.
    pub search: Option<String>,
    /// Whether typing may be sent to the search provider.
    pub suggestions: Option<bool>,
    /// Opened when the window starts without anything else to show.
    pub start_page: Option<String>,
    pub restore_tabs: bool,
    pub default_zoom: Option<u16>,
    /// Pages in processes of their own; `None` as [`PAGE_PROCESSES`] says. Counts from
    /// the next start.
    pub page_processes: Option<bool>,
    /// Pages can draw with WebGL. Counts from the next start.
    pub webgl: Option<bool>,
    /// There is a bookmark bar.
    pub bookmark_bar: bool,
    pub no_offers: bool,
    pub translation_rules: std::collections::BTreeMap<String, bool>,
}

impl Settings {
    fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\n");
        for (key, value) in [("search", &self.search), ("start-page", &self.start_page)] {
            if let Some(v) = value {
                out.push_str(&format!("{key} {v}\n"));
            }
        }
        if let Some(percent) = self.default_zoom {
            out.push_str(&format!("default-zoom {percent}\n"));
        }
        if let Some(on) = self.suggestions {
            out.push_str(if on {
                "suggestions on\n"
            } else {
                "suggestions off\n"
            });
        }
        if self.restore_tabs {
            out.push_str("restore-tabs on\n");
        }
        if let Some(on) = self.page_processes {
            out.push_str(if on { "page-processes on\n" } else { "page-processes off\n" });
        }
        if let Some(on) = self.webgl {
            out.push_str(if on { "webgl on\n" } else { "webgl off\n" });
        }
        if self.bookmark_bar {
            out.push_str("bookmark-bar on\n");
        }
        if self.no_offers {
            out.push_str("no-offers on\n");
        }
        for (key, always) in &self.translation_rules {
            out.push_str(&format!("translate-{} {key}\n", if *always { "always" } else { "never" }));
        }
        out.into_bytes()
    }

    fn parse(bytes: &[u8]) -> Settings {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        let mut s = Settings {
            webgl: settings::webgl(&text),
            ..Settings::default()
        };
        if lines.next() != Some(HEAD) {
            return s;
        }
        for (key, value) in lines.filter_map(|l| l.split_once(' ')) {
            match key {
                "suggestions" if matches!(value, "on" | "off") => {
                    s.suggestions = Some(value == "on")
                }
                "search" => s.search = Some(value.to_owned()).filter(|v| v.contains("%s")),
                "start-page" => s.start_page = Some(value.to_owned()),
                "default-zoom" => s.default_zoom = crate::zoom::percent(value),
                "restore-tabs" => s.restore_tabs = value == "on",
                "page-processes" => s.page_processes = as_switch(value),
                "no-offers" => s.no_offers = value == "on",
                "translate-always" | "translate-never" if value.len() <= 260 && s.translation_rules.len() < 96 => {
                    s.translation_rules.insert(value.into(), key == "translate-always");
                }
                "bookmark-bar" => s.bookmark_bar = value == "on",
                _ => {}
            }
        }
        s
    }
}

/// `on` or `off`.
fn as_switch(value: &str) -> Option<bool> {
    match value {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

#[derive(Default)]
pub(crate) struct Store {
    pub settings: Settings,
    pub german: bool,
    pub default_browser: Option<bool>,
    pub bookmarks: Bookmarks,
    pub visits: Visits,
    pub zooms: Zooms,
    pub quiet: crate::quiet::Sites,
    pub permissions: Permissions,
    pub shelved: Shelved,
    pub passwords: Passwords,
    pub addresses: crate::addresses::Addresses,
    pub filters: Arc<Filters>,
    pub extensions: Arc<Extensions>,
    /// None if this program cannot have any.
    pub updates: Option<Arc<Updates>>,
}

/// The page where a bookmark is changed: this, and its address as a query value.
pub(crate) const EDIT_BOOKMARK: &str = "about:bookmarks?edit=";

/// The bookmark that such a page is about.
fn edited(url: &str) -> Option<String> {
    url.strip_prefix(EDIT_BOOKMARK)?;
    let url = lean_style::Url::parse(url).ok()?;
    let mut pairs = url.query_pairs();
    pairs.next().map(|(_, value)| value.into_owned())
}

/// The browser draws saved addresses over this empty document.
pub(crate) const ADDRESSES: &str = "about:addresses";
/// The page with the saved logins.
pub(crate) const PASSWORDS: &str = "about:passwords";

/// Seconds since the epoch for browsing data. Zero means an undated legacy row.
pub(crate) fn timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

/// Older profiles have no timestamp before the first field.
pub(crate) fn dated(row: &str) -> (u64, &str) {
    row.split_once('\t')
        .and_then(|(time, rest)| Some((time.parse().ok()?, rest)))
        .unwrap_or((0, row))
}

impl Store {
    pub fn load(profile: &Profile) -> Store {
        let settings = settings::read(profile).map(|b| Settings::parse(&b));
        let marks = profile.read_own("bookmarks", bookmarks::MAX_FILE).map(|b| Bookmarks::parse(&b));
        Store {
            settings: settings.unwrap_or_default(),
            german: false,
            default_browser: None,
            bookmarks: marks.unwrap_or_default(),
            visits: Visits::load(profile),
            zooms: Zooms::load(profile),
            quiet: crate::quiet::Sites::load(profile),
            permissions: Permissions::load(profile),
            shelved: Shelved::load(profile),
            passwords: Passwords::load(profile),
            addresses: crate::addresses::Addresses::load(profile),
            filters: Filters::of(profile),
            // The house puts them there, as they need the languages of the user.
            extensions: Arc::default(),
            updates: Updates::of(profile),
        }
    }

    /// False if nothing is kept beyond this window.
    pub fn keep_settings(&self, profile: &Profile) -> bool {
        profile.write_own("settings", &self.settings.to_bytes()).is_ok()
    }

    /// The same for the bookmarks.
    pub fn keep_bookmarks(&self, profile: &Profile) -> bool {
        profile.write_own("bookmarks", &self.bookmarks.to_bytes()).is_ok()
    }

    /// The tabs of the last windows.
    pub fn session(&self, profile: &Profile) -> Option<Saved> {
        let bytes = profile.read_own("session", MAX_SESSION)?;
        let mut saved = Saved::receive(&bytes[..]);
        if !profile.is_encrypted() {
            for tab in &mut saved.tabs {
                tab.history.clear();
            }
        }
        // What was crashes then does not count now.
        saved.crashes.clear();
        Some(saved.with_addresses())
    }

    /// The pages that this makes. Only the user opens them: what a page leads
    /// to has an initiator, and stays empty.
    pub fn page(&self, to: &Navigation, allow_addresses: bool) -> Option<String> {
        if to.initiator.is_some() {
            None
        } else if to.url.eq_ignore_ascii_case("about:bookmarks") {
            Some(self.bookmarks.page(self.settings.bookmark_bar))
        } else if let Some(url) = edited(&to.url) {
            Some(self.bookmarks.edit_page(&url).unwrap_or_else(|| self.bookmarks.page(self.settings.bookmark_bar)))
        } else if crate::visits::is_history(&to.url) {
            Some(self.visits.page(timestamp(), &to.url, self.german))
        } else if to.url.eq_ignore_ascii_case("about:settings") {
            Some(if allow_addresses { self.settings_page() } else { self.settings_html("") })
        } else if to.url.eq_ignore_ascii_case(ADDRESSES) {
            let title = if self.german { "Adressen" } else { "Addresses" };
            Some(data_url(&format!("<!doctype html><meta charset=utf-8><title>{title}</title>")))
        } else if to.url.eq_ignore_ascii_case(PASSWORDS) {
            // The window draws what is in it, see `browser/vault.rs`.
            Some(data_url("<!doctype html><meta charset=utf-8><title>Passwords</title>"))
        } else {
            None
        }
    }

    fn browser_section(&self) -> String {
        let (yes, no, button, unavailable) = if self.german {
            (
                "Leanium ist der Standardbrowser.",
                "Leanium ist nicht der Standardbrowser.",
                "Als Standardbrowser festlegen",
                "Standardbrowser nicht verfügbar.",
            )
        } else {
            (
                "Leanium is your default browser.",
                "Leanium is not your default browser.",
                "Make default",
                "Default browser unavailable.",
            )
        };
        match self.default_browser {
            Some(true) => format!("<p>{yes}</p>"),
            Some(false) => format!("<form method=get action=\"{FORM}\"><p>{no} <button name=default-browser value=yes>{button}</button></p></form>"),
            None if cfg!(target_os = "macos") => format!("<p>{unavailable}</p>"),
            None => String::new(),
        }
    }

    fn settings_page(&self) -> String {
        self.settings_html(&self.address_list())
    }

    fn settings_html(&self, addresses: &str) -> String {
        let s = &self.settings;
        let field = |label: &str, name: &str, value: Option<&str>, hint: &str| {
            format!(
                "<p><label><b>{label}</b><br><input name={name} value=\"{}\" placeholder=\"{}\" size=48></label></p>",
                escape(value.unwrap_or("")),
                escape(hint)
            )
        };
        let label = if self.german {
            "Standardzoom"
        } else {
            "Default zoom"
        };
        let mut zoom = format!("<p><label>{label} <select name=default-zoom>");
        for step in crate::zoom::STEPS {
            let selected = if step == s.default_zoom.unwrap_or(crate::zoom::USUAL) {
                " selected"
            } else {
                ""
            };
            zoom.push_str(&format!("<option value={step}{selected}>{step}%</option>"));
        }
        zoom.push_str("</select></label></p>");
        let restore = if self.german {
            "Letzte Tabs wieder öffnen. In verschlüsselten Profilen bleiben auch der Tab-Verlauf und geeignete Texteingaben erhalten."
        } else {
            "Reopen the last tabs. Encrypted profiles also keep each tab’s history and eligible text entries."
        };
        let on = if s.restore_tabs { " checked" } else { "" };
        let apart = if s.page_processes.unwrap_or(PAGE_PROCESSES) { " checked" } else { "" };
        let webgl = if s.webgl.unwrap_or(lean_shell::WEBGL_SUPPORTED) { " checked" } else { "" };
        let suggest = if s.suggestions == Some(true) {
            " checked"
        } else {
            ""
        };
        let label = if self.german {
            "Eingaben für Vorschläge an die Suchmaschine senden"
        } else {
            "Send typing to the search engine for suggestions"
        };
        let offers = if s.no_offers { "" } else { " checked" };
        let rules = s.translation_rules.len();
        let bar = if s.bookmark_bar { " checked" } else { "" };
        data_url(&format!(
            "<!doctype html><meta charset=utf-8><title>Settings</title>{STYLE}<main><h1>Settings</h1>\
             <form method=get action=\"{FORM}\">{}{}{zoom}\
             <p><input type=hidden name=suggestions value=off><label><input type=checkbox name=suggestions value=on{suggest}> {label}</label></p>\
             <p><input type=hidden name=restore-tabs value=off>\
             <label><input type=checkbox name=restore-tabs value=on{on}> {restore}</label></p>\
             <p><input type=hidden name=bookmark-bar value=off>\
             <label><input type=checkbox name=bookmark-bar value=on{bar}> Bookmark bar</label></p>\
             <p><input type=hidden name=page-processes value=off>\
             <label><input type=checkbox name=page-processes value=on{apart}> Each page in a process of its own, from the next start (experiment)</label></p>\
             <p><input type=hidden name=webgl value=off>\
             <label><input type=checkbox name=webgl value=on{webgl}> WebGL on Apple silicon, from the next start</label></p>\
             <p><input type=hidden name=offers value=off>\
             <label><input type=checkbox name=offers value=on{offers}> Offer on-device translation into my first Mac language (macOS 26+)</label><br>\
             <label><input type=checkbox name=forget-translations value=yes> Clear all {rules} always and never rules</label></p>\
             <p><button>Save</button></p></form>{}{}</main>",
            field("Search engine", "search", s.search.as_deref(), "default; else https://host/?q=%s"),
            field("Start page", "start-page", s.start_page.as_deref(), "new tab"),
            self.browser_section() + &self.permissions.list(),
            self.updates.as_ref().map(|u| u.section()).unwrap_or_default() + &self.filters.section() + &self.extensions.section() + addresses + &self.password_list() + &self.bookmark_list() + &self.visit_list(),
        ))
    }

    fn address_list(&self) -> String {
        let (title, open) = if self.german { ("Adressen", "Adressen verwalten") } else { ("Addresses", "Manage addresses") };
        format!("<h2>{title}</h2><form method=get action=\"{FORM}\"><button name=addresses value=open>{open}</button></form>")
    }

    fn bookmark_list(&self) -> String {
        format!(
            "<h2>Bookmarks</h2><p>{} are kept. Those of another browser come from the HTML file that it exports.</p><form method=get action=\"{FORM}\"><input type=hidden name=import value=bookmarks><button>Import a file</button></form>",
            self.bookmarks.len()
        )
    }

    fn visit_list(&self) -> String {
        format!(
            "<h2>History</h2><p>{} pages.</p><form method=get action=\"{FORM}\"><input type=hidden name=history value=open><button>Show the list</button></form>\
             <form method=get action=\"{FORM}\"><input type=hidden name=clear-history value=yes><button>Delete all</button></form>",
            self.visits.len()
        )
    }

    /// The way to `about:passwords`, and to delete all. No name or origin is in this page: it
    /// is one like any other to those who show it.
    fn password_list(&self) -> String {
        let p = &self.passwords;
        if !p.is_usable() {
            return "<h2>Passwords</h2><p>This window keeps none.</p>".into();
        }
        let says: String = match p.all().len() {
            _ if p.is_broken() => "The saved passwords cannot be read. None are saved or offered until they are deleted.".into(),
            0 => "None are saved.".into(),
            count => format!("{count} saved."),
        };
        let mut out = format!(
            "<h2>Passwords</h2><p>{says}</p><form method=get action=\"{FORM}\"><input type=hidden name=passwords value=open><button>Show the list</button></form>"
        );
        if p.is_broken() || !p.all().is_empty() || !p.never().is_empty() {
            out.push_str(&format!(
                "<form method=get action=\"{FORM}\"><p><label><input type=checkbox name=clear-passwords value=yes> All passwords, and the sites never asked about</label> <button>Delete all</button></p></form>"
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_non_default_installation_offers_the_button() {
        let mut store = Store::default();
        for german in [true, false] {
            store.german = german;
            for state in [None, Some(true), Some(false)] {
                store.default_browser = state;
                let html = store.browser_section();
                assert_eq!(html.contains("name=default-browser"), state == Some(false));
                if state.is_some() {
                    assert!(html.contains(if german {
                        "Standardbrowser"
                    } else {
                        "default browser"
                    }));
                }
            }
        }
    }

    #[test]
    fn restart_explanation_in_both_languages() {
        let mut store = Store::default();
        for (german, label) in [(true, "Tab-Verlauf"), (false, "Encrypted%20profiles")] {
            store.german = german;
            assert!(store.settings_page().contains(label));
        }
    }

    #[test]
    fn settings_come_back() {
        let s = Settings {
            suggestions: Some(true),
            search: Some("https://s.test/?q=%s".into()),
            start_page: Some("https://a.test/".into()),
            restore_tabs: true,
            default_zoom: Some(125),
            page_processes: None,
            webgl: Some(true),
            bookmark_bar: true,
            no_offers: true,
            translation_rules: [("language:de".into(), true), ("site:a.test".into(), false)].into(),
        };
        assert_eq!(Settings::parse(&s.to_bytes()), s);
        for on in [true, false] {
            let s = Settings { page_processes: Some(on), ..Settings::default() };
            assert_eq!(Settings::parse(&s.to_bytes()), s);
        }
        assert_eq!(Settings::parse(b"garbage\nrestore-tabs on"), Settings::default());
    }

    #[test]
    fn webgl_keeps_both_choices_and_leaves_old_defaults_unset() {
        for (line, choice) in [
            ("", None),
            ("webgl on", Some(true)),
            ("webgl off", Some(false)),
        ] {
            let s = Settings::parse(format!("{HEAD}\nrestore-tabs on\n{line}\n").as_bytes());
            assert!(s.restore_tabs);
            assert_eq!(s.webgl, choice);
            assert_eq!(Settings::parse(&s.to_bytes()), s);
        }
    }

    #[test]
    fn the_box_for_webgl_shows_what_is_set() {
        let mut store = Store::default();
        let is_on = |s: &Store| {
            let page = s.settings_page();
            assert!(page.contains("webgl"));
            // The address of the page has some characters as numbers.
            let box_ = page.split("webgl").last().unwrap();
            box_.split("WebGL").next().unwrap().contains("checked")
        };
        assert_eq!(is_on(&store), lean_shell::WEBGL_SUPPORTED);
        store.settings.webgl = Some(false);
        assert!(!is_on(&store));
        store.settings.webgl = Some(true);
        assert!(is_on(&store));
    }

    #[test]
    fn the_address_of_a_bookmark_survives_the_way() {
        for url in ["https://a.test/?x=1&y=a+b%20c#z", "https://a.test/\u{e4}"] {
            assert_eq!(edited(&format!("{EDIT_BOOKMARK}{}", crate::urlbar::encode_query(url))).as_deref(), Some(url));
        }
        assert!(edited("about:bookmarks").is_none() && edited("https://a.test/?edit=x").is_none());
    }

    #[test]
    fn address_settings_are_localized_and_private_windows_hide_them() {
        let mut store = Store::default();
        for (german, label) in [(true, "Adressen verwalten"), (false, "Manage addresses")] {
            store.german = german;
            assert!(store.address_list().contains(label));
            let to = Navigation::to("about:settings");
            assert!(store.page(&to, true).unwrap().contains("name=addresses"));
            assert!(!store.page(&to, false).unwrap().contains("name=addresses"));
        }
    }

    #[test]
    fn no_page_has_a_saved_login() {
        let dir = std::env::temp_dir().join(format!("lean_window-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profile = Profile::open_with_key(&dir, lean_net::ProfileOptions::default(), [3; 32]).unwrap();
        let mut store = Store::load(&profile);
        assert!(store.passwords.save(&profile, "https://a.test", "somebody", &lean_ipc::secret::Secret::new("made up")));
        assert!(store.passwords.never_ask(&profile, "https://b.test"));
        let mut a = lean_ipc::address::Address::default();
        a.set(lean_ipc::address::Part::Street, "PostalTest");
        a.set(lean_ipc::address::Part::City, "TestTown");
        assert!(store.addresses.change(&profile, None, Some(&a)));
        for url in ["about:addresses", "about:passwords", "about:settings", "about:bookmarks", "ABOUT:Passwords"] {
            let page = store.page(&Navigation::to(url), true).unwrap();
            for secret in ["PostalTest", "TestTown", "a.test", "b.test", "somebody", "made"] {
                assert!(!page.contains(secret), "{url} {secret}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
