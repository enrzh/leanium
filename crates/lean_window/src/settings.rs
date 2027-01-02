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

/// Maximum number of fields submitted together, including hidden checkbox defaults.
pub(crate) const PREFERENCE_FIELDS: usize = 17;

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Settings {
    /// Search engine; `%s` stands for the search term.
    pub search: Option<String>,
    /// Whether typing may be sent to the search provider.
    pub suggestions: Option<bool>,
    /// Opened when the window starts without anything else to show.
    pub start_page: Option<String>,
    pub restore_tabs: bool,
    /// Browser identity from the next start.
    pub user_agent: lean_net::UserAgent,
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
        if self.user_agent != lean_net::UserAgent::Leanium {
            out.push_str(&format!("user-agent {}\n", self.user_agent.key()));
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
            user_agent: settings::user_agent(&text),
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
    pub temporary: bool,
    /// The client keeps its startup identity until the next launch.
    pub active_agent: lean_net::UserAgent,
    pub german: bool,
    /// The part of the settings that is shown when they are loaded next, if that is not all.
    pub open_at: std::cell::Cell<&'static str>,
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
    pub skills: crate::skills::Skills,
    /// None if this program cannot have any.
    pub updates: Option<Arc<Updates>>,
}

/// The parts of `about:settings`, in the order of the page: the name, and what the user reads.
const GROUPS: [(&str, &str, &str); 8] = [
    ("general", "General", "Allgemein"),
    ("appearance", "Appearance", "Darstellung"),
    ("privacy", "Privacy & Security", "Datenschutz & Sicherheit"),
    ("extensions", "Extensions", "Erweiterungen"),
    ("permissions", "Site Permissions", "Websiteberechtigungen"),
    ("passwords", "Passwords & Autofill", "Passwörter & Ausfüllen"),
    ("agents", "Agent Use", "Agent Use"),
    ("advanced", "Advanced", "Erweitert"),
];

/// A picture for each of them: lines on a field of 16 by 16.
fn sign(group: &str) -> String {
    let lines = match group {
        "all" => "M2 4h12M2 8h12M2 12h12",
        "general" => "M2 5h5M11 5h3M9 3v4M2 11h3M9 11h5M7 9v4",
        "appearance" => "M8 2v2M8 12v2M2 8h2M12 8h2M4 4l1 1M11 11l1 1M12 4l-1 1M5 11l-1 1M6 8a2 2 0 1 0 4 0a2 2 0 1 0 -4 0",
        "privacy" => "M8 2l5 2v4c0 3-2 5-5 6c-3-1-5-3-5-6V4z",
        "extensions" => "M3 5h3V4a1.5 1.5 0 0 1 3 0v1h3v3h1a1.5 1.5 0 0 1 0 3h-1v3H3z",
        "permissions" => "M5 7V5a3 3 0 0 1 6 0v2M3 7h10v7H3zM8 10v1",
        "passwords" => "M2 11a3 3 0 1 0 6 0a3 3 0 1 0 -6 0M7 9l6-6M11 5l2 2",
        "agents" => "M3 6h10v7H3zM8 6V3M6 9v1M10 9v1",
        _ => "M5 4L1 8l4 4M11 4l4 4l-4 4M9 3L7 13",
    };
    format!("<svg width=16 height=16 viewBox=\"0 0 16 16\" fill=none stroke=currentColor stroke-width=1.4 stroke-linecap=round stroke-linejoin=round aria-hidden=true><path d=\"{lines}\"/></svg>")
}

/// Search engines that are a click away. The first is the one without a choice.
const ENGINES: [(&str, &str); 5] = [
    ("DuckDuckGo", "https://html.duckduckgo.com/html/?q=%s"),
    ("Google", "https://www.google.com/search?q=%s"),
    ("Bing", "https://www.bing.com/search?q=%s"),
    ("Startpage", "https://www.startpage.com/sp/search?query=%s"),
    ("Ecosia", "https://www.ecosia.org/search?q=%s"),
];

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
            temporary: profile.mode() != lean_net::ProfileMode::ReadWrite,
            active_agent: settings.as_ref().map(|s| s.user_agent).unwrap_or_default(),
            settings: settings.unwrap_or_default(),
            german: false,
            open_at: Default::default(),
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
            skills: crate::skills::Skills::load(profile),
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
    pub fn page(&self, to: &Navigation, allow_addresses: bool, allow_agents: bool) -> Option<String> {
        if to.initiator.is_some() {
            None
        } else if to.url.eq_ignore_ascii_case("about:bookmarks") {
            Some(self.bookmarks.page(self.settings.bookmark_bar))
        } else if let Some(url) = edited(&to.url) {
            Some(self.bookmarks.edit_page(&url).unwrap_or_else(|| self.bookmarks.page(self.settings.bookmark_bar)))
        } else if crate::visits::is_history(&to.url) {
            Some(self.visits.page(timestamp(), &to.url, self.german))
        } else if to.url.eq_ignore_ascii_case("about:settings") {
            let addresses = if allow_addresses { self.address_list() } else { String::new() };
            let agents = if allow_agents { self.skills.section(self.german) } else { String::new() };
            Some(self.settings_html(&addresses, &agents))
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

    /// The settings come back at this part of them once.
    pub fn come_back_to(&self, group: &str) {
        self.open_at.set(GROUPS.iter().find(|g| g.0 == group).map_or("", |g| g.0));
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
            Some(false) => format!("<form method=get action=\"{FORM}\" class=row><span>{no}</span><button name=default-browser value=yes>{button}</button></form>"),
            None if cfg!(target_os = "macos") => format!("<p>{unavailable}</p>"),
            None => String::new(),
        }
    }

    #[cfg(test)]
    fn settings_page(&self) -> String {
        self.settings_html(&self.address_list(), &self.skills.section(self.german))
    }

    fn identity_section(&self) -> String {
        let s = &self.settings;
        let tr = |en, de| if self.german { de } else { en };
        let identity = tr("Browser identity", "Browserkennung");
        use lean_net::UserAgent;
        let name = |agent| match agent {
            UserAgent::Leanium => "Leanium",
            UserAgent::Safari => "Safari (macOS)",
            UserAgent::Chrome => "Chrome (macOS)",
        };
        let mut agents = format!("<h2>{identity}</h2><p class=choice><label><span>User-Agent</span> <select name=user-agent>");
        for agent in [UserAgent::Leanium, UserAgent::Safari, UserAgent::Chrome] {
            let label = if agent == UserAgent::Leanium { tr("Leanium (default)", "Leanium (Standard)") } else { name(agent) };
            let selected = if s.user_agent == agent { " selected" } else { "" };
            agents.push_str(&format!("<option value={}{selected}>{label}</option>", agent.key()));
        }
        agents.push_str(&format!("</select></label></p><p class=identity role=status data-active={}>{}: <b>{}</b>",
            self.active_agent.key(), tr("Active now", "Derzeit aktiv"), name(self.active_agent)));
        if self.active_agent != s.user_agent {
            agents.push_str(&format!("<span id=restart><br>{}: <b>{}</b><br>{}</span>", tr("Saved", "Gespeichert"), name(s.user_agent),
                tr("Restart Leanium to use the saved identity.", "Leanium neu starten, um die gespeicherte Kennung zu verwenden.")));
        }
        agents.push_str("</p><p><small>");
        agents.push_str(tr("Websites see the active identity. Changes take effect after a restart.",
            "Websites sehen die aktive Kennung. Änderungen gelten nach einem Neustart."));
        agents.push_str("</small></p>");
        agents
    }

    fn settings_header(&self, agents: bool) -> String {
        let tr = |en, de| if self.german { de } else { en };
        let title = tr("Settings", "Einstellungen");
        let search = tr("Search settings", "Einstellungen suchen");
        let note = if self.temporary {
            tr("Changes apply only to this session.", "Änderungen gelten nur für diese Sitzung.")
        } else {
            tr("Changes are saved automatically.", "Änderungen werden automatisch gespeichert.")
        };
        let mut html = format!(
            "<!doctype html><html lang={} data-start=\"{}\"><meta charset=utf-8><meta name=viewport content=\"width=device-width, initial-scale=1\"><title>{title}</title>{STYLE}<style>{}</style>\
             <main><header><h1>{title}</h1><div id=tools>\
             <input id=filter aria-label=\"{search}\" placeholder=\"{search}\" autocomplete=off>\
             <button id=clear type=button>{}</button><nav aria-label=\"{title}\">",
            tr("en", "de"), self.open_at.take(), include_str!("settings.css"), tr("Clear search", "Suche löschen")
        );
        for (group, en, de) in std::iter::once(("all", "All settings", "Alle Einstellungen")).chain(GROUPS) {
            if group == "agents" && !agents {
                continue;
            }
            html.push_str(&format!("<button type=button data-group={group}>{}<span>{}</span></button>", sign(group), escape(tr(en, de))));
        }
        html.push_str(&format!(
            "</nav></div><p class=note><small>{note}</small></p></header><div id=panels><div id=empty role=status style=\"display:none\"><h2>{}</h2><p>{}</p></div>\
             <form id=preferences method=get action=\"{FORM}ignore\">",
            tr("No settings found", "Keine Einstellungen gefunden"),
            tr("Try another term or clear the search.", "Versuche einen anderen Begriff oder lösche die Suche.")
        ));
        html
    }

    /// A private window has neither the addresses nor the skills.
    fn settings_html(&self, addresses: &str, agents: &str) -> String {
        let s = &self.settings;
        let tr = |en, de| if self.german { de } else { en };
        let field = |label: &str, name: &str, value: Option<&str>, hint: &str| {
            format!(
                "<p class=field><label><b>{label}</b><input name={name} aria-describedby={name}-error value=\"{}\" placeholder=\"{}\"></label><small class=error role=alert id={name}-error></small></p>",
                escape(value.unwrap_or("")),
                escape(hint)
            )
        };
        let toggle = |name: &str, on: bool, label: &str| {
            let checked = if on { " checked" } else { "" };
            format!(
                "<p class=toggle><input type=hidden name={name} value=off>\
                 <label><input type=checkbox name={name} value=on{checked}> {label}</label></p>"
            )
        };
        let mut zoom = format!("<p class=choice><label><span>{}</span> <select name=default-zoom>", tr("Default zoom", "Standardzoom"));
        for step in crate::zoom::STEPS {
            let selected = if step == s.default_zoom.unwrap_or(crate::zoom::USUAL) { " selected" } else { "" };
            zoom.push_str(&format!("<option value={step}{selected}>{step}%</option>"));
        }
        zoom.push_str("</select></label></p>");

        let mut html = self.settings_header(!agents.is_empty());
        let heading = |group: &str| {
            let (_, en, de) = GROUPS.iter().find(|g| g.0 == group).copied().unwrap_or_default();
            format!("<p class=group data-heading={group} aria-hidden=true>{}</p>", escape(tr(en, de)))
        };
        // What opens another page, or asks for something: a word about it, and the button.
        let action = |words: &str, name: &str, label: &str| {
            format!("<form method=get action=\"{FORM}\" class=row><span>{words}</span><input type=hidden name={name} value=yes><button>{label}</button></form>")
        };
        // The page sends only the edited control. A plain Enter must never clear rules.
        let section = |group: &str, keywords: &str, content: &str| {
            if content.is_empty() {
                String::new()
            } else {
                format!("<section data-category={group} data-keywords=\"{keywords}\">{content}</section>")
            }
        };
        html.push_str(&heading("general"));
        let engines: String = ENGINES.iter().map(|(name, url)| format!("<button type=button class=chip data-search=\"{}\">{name}</button>", escape(url))).collect();
        html.push_str(&section("general", "search engine suggestions suchmaschine vorschläge", &format!(
            "<h2>{}</h2>{}<div class=hint><small>{}</small><span class=chips>{engines}</span></div>{}",
            tr("Search", "Suche"),
            field(tr("Search engine", "Suchmaschine"), "search", s.search.as_deref(), tr("Browser default", "Browserstandard")),
            tr("Use %s for the search term, or take one of these:", "Für den Suchbegriff %s einsetzen, oder eine davon nehmen:"),
            toggle("suggestions", s.suggestions == Some(true), tr("Send typing to the search engine for suggestions", "Eingaben für Vorschläge an die Suchmaschine senden"))
        )));
        html.push_str(&section("general", "startup home tabs startseite", &format!(
            "<h2>{}</h2>{}{}<p class=hint><small>{}</small></p>",
            tr("On startup", "Beim Start"),
            field(tr("Start page", "Startseite"), "start-page", s.start_page.as_deref(), tr("New tab", "Neuer Tab")),
            toggle("restore-tabs", s.restore_tabs, tr("Reopen the last tabs", "Letzte Tabs wieder öffnen")),
            tr("Encrypted profiles also keep each tab’s history and eligible text entries.",
               "In verschlüsselten Profilen bleiben auch der Tab-Verlauf und geeignete Texteingaben erhalten.")
        )));
        let rules = s.translation_rules.len();
        html.push_str(&section("general", "language translation sprache übersetzen", &format!(
            "<h2>{}</h2>{}<p class=row><label><input type=checkbox name=forget-translations value=yes> {} ({rules})</label> <button type=button class=danger id=forget>{}</button></p>",
            tr("Translation", "Übersetzung"),
            toggle("offers", !s.no_offers, tr("Offer on-device translation into my first Mac language (macOS 26+)",
                "Lokale Übersetzung in meine erste Mac-Sprache anbieten (macOS 26+)")),
            tr("Clear all always and never rules", "Alle Immer- und Nie-Regeln löschen"),
            tr("Delete rules", "Regeln löschen")
        )));
        html.push_str(&heading("appearance"));
        html.push_str(&section("appearance", "zoom bookmarks lesezeichen", &format!(
            "<h2>{}</h2>{zoom}{}", tr("Window and pages", "Fenster und Seiten"),
            toggle("bookmark-bar", s.bookmark_bar, tr("Show bookmark bar", "Lesezeichenleiste anzeigen"))
        )));
        html.push_str(&heading("advanced"));
        html.push_str(&section("advanced", "user agent user-agent browser identity browserkennung kennung chrome safari", &self.identity_section()));
        html.push_str(&section("advanced", "webgl processes prozesse engine", &format!(
            "<h2>{}</h2>{}{}<p class=hint><small>{}</small></p>",
            tr("Engine", "Engine"),
            toggle("page-processes", s.page_processes.unwrap_or(PAGE_PROCESSES),
                tr("Use a separate process for each page (experiment)", "Jede Seite in einem eigenen Prozess öffnen (Experiment)")),
            toggle("webgl", s.webgl.unwrap_or(lean_shell::WEBGL_SUPPORTED), tr("WebGL on Apple silicon", "WebGL auf Apple Silicon")),
            tr("Changes apply after restarting Leanium.", "Änderungen gelten nach einem Neustart von Leanium.")
        )));
        html.push_str(&format!(
            "</form><form id=edit method=get action=\"{FORM}edit\"><input type=hidden id=setting></form>\
             <form id=forget-rules method=get action=\"{FORM}\"><input type=hidden name=forget-translations value=yes></form>"
        ));

        // Keep independently submitted forms outside the preferences form.
        let browser = self.browser_section();
        if !browser.is_empty() {
            html.push_str(&section("general", "default browser standardbrowser", &format!(
                "<h2>{}</h2>{browser}", tr("Default browser", "Standardbrowser")
            )));
        }
        html.push_str(&section("general", "bookmarks lesezeichen import", &self.bookmark_list()));
        if let Some(updates) = &self.updates {
            html.push_str(&section("general", "updates aktualisierung", &updates.section()));
        }
        html.push_str(&section("appearance", "zoom sites websites", &if self.zooms.len() > 0 {
            action(&format!("<b>{}</b> ({})", tr("Zoom of single sites", "Zoom einzelner Websites"), self.zooms.len()), "clear-zooms", tr("Reset", "Zurücksetzen"))
        } else {
            String::new()
        }));
        html.push_str(&heading("privacy"));
        html.push_str(&section("privacy", "privacy datenschutz werbung tracker filter ads", &self.filters.section_in(self.german)));
        html.push_str(&section("privacy", "history verlauf", &self.visit_list()));
        html.push_str(&heading("extensions"));
        html.push_str(&section("extensions", "extensions erweiterungen add-ons plugins crx store", &self.extensions.section_in(self.german)));
        html.push_str(&heading("permissions"));
        let mut rights = self.permissions.list_in(self.german);
        if self.quiet.len() > 0 {
            rights.push_str(&action(&format!("{} ({})", tr("Muted sites", "Stummgeschaltete Websites"), self.quiet.len()), "clear-muted", tr("Unmute all", "Alle wieder laut")));
        }
        html.push_str(&section("permissions", "permissions berechtigungen seitenrechte camera kamera microphone mikrofon location standort notifications mitteilungen", &rights));
        html.push_str(&heading("passwords"));
        html.push_str(&section("passwords", "passwords passwörter", &self.password_list()));
        html.push_str(&section("passwords", "addresses adressen autofill", addresses));
        if !agents.is_empty() {
            html.push_str(&heading("agents"));
        }
        html.push_str(&section("agents", "agent agents agenten ki ai skill skills import automation", agents));
        html.push_str(&section("advanced", "about version über profile profil", &format!(
            "<h2>{}</h2><p class=row><span>Leanium</span><span>{}</span></p><p class=row><span>{}</span><span>{}</span></p>",
            tr("About", "Über"), env!("CARGO_PKG_VERSION"), tr("Profile", "Profil"),
            if self.temporary { tr("Kept for this session only", "Gilt nur für diese Sitzung") } else { tr("Saved on this Mac", "Auf diesem Mac gespeichert") }
        )));
        html.push_str("</div></main><script>");
        html.push_str(include_str!("settings.js"));
        html.push_str("</script></html>");
        data_url(&html)
    }

    fn address_list(&self) -> String {
        let (title, open) = if self.german { ("Adressen", "Adressen verwalten") } else { ("Addresses", "Manage addresses") };
        format!("<form method=get action=\"{FORM}\" class=row><span><b>{title}</b></span><button name=addresses value=open>{open}</button></form>")
    }

    fn bookmark_list(&self) -> String {
        let show = if self.german { "Anzeigen" } else { "Show" };
        let (title, hint, import) = if self.german {
            ("Lesezeichen", "Zum Import die HTML-Datei des anderen Browsers auswählen.", "Lesezeichen importieren")
        } else {
            ("Bookmarks", "To import bookmarks, choose the HTML file exported by another browser.", "Import a file")
        };
        format!(
            "<h2>{title} ({})</h2><div class=row><small>{hint}</small><div class=actions><form method=get action=\"{FORM}\">\
             <input type=hidden name=bookmarks value=open><button>{show}</button></form><form method=get action=\"{FORM}\">\
             <input type=hidden name=import value=bookmarks><button>{import}</button></form></div></div>",
            self.bookmarks.len()
        )
    }

    fn visit_list(&self) -> String {
        let (title, open, delete) = if self.german {
            ("Verlauf", "Verlauf anzeigen", "Gesamten Verlauf löschen")
        } else {
            ("History", "Show the list", "Delete all history")
        };
        format!(
            "<div class=row><span><b>{title}</b> ({})</span><div class=actions><form method=get action=\"{FORM}\"><input type=hidden name=history value=open><button>{open}</button></form>\
             <form method=get action=\"{FORM}\"><input type=hidden name=clear-history value=yes><button class=danger>{delete}</button></form></div></div>",
            self.visits.len()
        )
    }

    /// The way to `about:passwords`, and to delete all. No name or origin is in this page.
    fn password_list(&self) -> String {
        let p = &self.passwords;
        let tr = |en, de| if self.german { de } else { en };
        let title = tr("Passwords", "Passwörter");
        if !p.is_usable() {
            return format!("<h2>{title}</h2><p>{}</p>", tr("This window keeps none.", "Dieses Fenster speichert keine Passwörter."));
        }
        let says = match p.all().len() {
            _ if p.is_broken() => tr(
                "The saved passwords cannot be read. None are saved or offered until they are deleted.",
                "Gespeicherte Passwörter sind nicht lesbar. Erst nach dem Löschen können wieder Passwörter gespeichert oder vorgeschlagen werden."
            ).to_owned(),
            0 => tr("None are saved.", "Keine Passwörter gespeichert.").to_owned(),
            count => format!("{count} {}", tr("saved.", "gespeichert.")),
        };
        let mut out = format!(
            "<form method=get action=\"{FORM}\" class=row><span><b>{title}</b><br><small>{says}</small></span><input type=hidden name=passwords value=open><button>{}</button></form>",
            tr("Show the list", "Passwörter anzeigen")
        );
        if p.is_broken() || !p.all().is_empty() || !p.never().is_empty() {
            out.push_str(&format!(
                "<form method=get action=\"{FORM}\" class=row><label><input type=checkbox name=clear-passwords value=yes> {}</label> <button class=danger>{}</button></form>",
                tr("All passwords, and the sites never asked about", "Alle Passwörter und Websites, für die nie gefragt wird"),
                tr("Delete all", "Alle löschen")
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_apply_without_save_buttons() {
        let mut store = Store::default();
        for german in [false, true] {
            store.german = german;
            let page = crate::pages::percent_decode(&store.settings_page());
            assert!(!page.contains("id=save"));
            assert!(!page.contains(">Save</button>") && !page.contains(">Speichern</button>"));
            assert!(page.contains("name=forget-translations") && page.contains("name=clear-history"));
        }
    }

    #[test]
    fn settings_search_is_separate_from_the_complete_preferences_form() {
        let mut store = Store::default();
        store.settings.search = Some("https://example.test/?q=%s&x=\"><script>".into());
        for (german, label) in [(true, "Einstellungen suchen"), (false, "Search settings")] {
            store.german = german;
            let page = crate::pages::percent_decode(&store.settings_page());
            let (tools, rest) = page.split_once("<form id=preferences").unwrap();
            assert!(tools.contains(label) && tools.contains("id=filter"));
            let (head, controls) = tools.split_once("<main>").unwrap();
            assert!(head.contains("<meta name=viewport content=\"width=device-width, initial-scale=1\">"));
            assert!(!controls.contains("name="));
            assert!(rest.contains(if german { "Ordner auswählen" } else { "Choose a folder" }));
            assert!(rest.contains(if german { "Weitere Liste" } else { "Another list" }));
            let (form, _) = rest.split_once("</form>").unwrap();
            assert!(form.contains("https://example.test/?q=%s&amp;x=&quot;&gt;&lt;script&gt;"));
            assert!(!form.contains("<form"));
            assert_eq!(form.matches("name=").count(), PREFERENCE_FIELDS);
            assert_eq!(form.matches("<select name=user-agent>").count(), 1);
            assert!(form.contains(if german { "Leanium (Standard)" } else { "Leanium (default)" }));
            for name in ["suggestions", "restore-tabs", "bookmark-bar", "webgl", "page-processes", "offers"] {
                let off = form.find(&format!("name={name} value=off")).unwrap();
                let on = form.find(&format!("name={name} value=on")).unwrap();
                assert!(off < on);
            }
        }
    }

    #[test]
    fn settings_distinguish_active_and_saved_identity() {
        let mut store = Store::default();
        for (de, now, saved, restart) in [
            (true, "Derzeit aktiv", "Gespeichert", "Leanium neu starten"),
            (false, "Active now", "Saved", "Restart Leanium"),
        ] {
            store.german = de;
            store.settings.user_agent = lean_net::UserAgent::Chrome;
            let html = crate::pages::percent_decode(&store.settings_page());
            assert!(html.contains(&format!("{now}: <b>Leanium</b>")));
            assert!(html.contains(&format!("{saved}: <b>Chrome (macOS)</b>")));
            assert!(html.contains(restart));
            store.settings.user_agent = lean_net::UserAgent::Leanium;
            assert!(!crate::pages::percent_decode(&store.settings_page()).contains(restart));
        }
    }

    #[test]
    fn saved_identity_becomes_active_when_the_store_reopens() {
        let dir = std::env::temp_dir().join(format!("leanium-agent-start-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        {
            let profile = Profile::open(&dir).unwrap();
            let mut store = Store::load(&profile);
            store.settings.user_agent = lean_net::UserAgent::Safari;
            assert!(store.keep_settings(&profile));
            assert_eq!(store.active_agent, lean_net::UserAgent::Leanium);
            let reopened = Store::load(&profile);
            assert_eq!(reopened.active_agent, lean_net::UserAgent::Safari);
            assert!(reopened.identity_section().contains("Active now: <b>Safari (macOS)</b>"));
            assert!(!reopened.identity_section().contains("Restart Leanium"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_zoom_intermediate_sizes_round_trip() {
        let mut store = Store::default();
        for step in [135, 160, 185] {
            store.settings.default_zoom = Some(step);
            let html = crate::pages::percent_decode(&store.settings_page());
            assert!(html.contains(&format!("value={step} selected>{step}%")));
            assert_eq!(Settings::parse(&store.settings.to_bytes()).default_zoom, Some(step));
        }
    }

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
            user_agent: lean_net::UserAgent::Safari,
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
            assert!(store.page(&to, true, true).unwrap().contains("name=addresses"));
            assert!(!store.page(&to, false, true).unwrap().contains("name=addresses"));
        }
    }

    #[test]
    fn agents_have_a_section_but_not_in_private_windows() {
        let store = Store::default();
        let to = Navigation::to("about:settings");
        let page = |all| crate::pages::percent_decode(&store.page(&to, false, all).unwrap());
        assert!(page(true).contains("data-group=agents") && page(true).contains("data-category=agents"));
        assert!(page(true).contains("name=skill value=folder") && page(true).contains("No skills imported."));
        assert!(!page(false).contains("data-group=agents") && !page(false).contains("name=skill "));
    }

    #[test]
    fn the_settings_have_all_parts_and_come_back_at_one() {
        let mut store = Store::default();
        for german in [false, true] {
            store.german = german;
            let page = crate::pages::percent_decode(&store.settings_page());
            for (group, en, de) in GROUPS {
                assert!(page.contains(&format!("data-group={group}>")) && page.contains(&format!("data-heading={group} ")), "{group}");
                assert!(page.contains(&format!("data-category={group} ")), "{group} is empty");
                assert!(page.contains(&format!("<span>{}</span>", escape(if german { de } else { en }))));
            }
            assert!(page.contains("name=extension value=store") && page.contains("name=extension-from"));
            assert!(page.contains(if german { "Erweiterung laden" } else { "Get extension" }));
        }
        store.come_back_to("extensions");
        assert!(crate::pages::percent_decode(&store.settings_page()).contains("data-start=\"extensions\""));
        assert!(crate::pages::percent_decode(&store.settings_page()).contains("data-start=\"\""), "once");
        store.come_back_to("\"><script>");
        assert!(crate::pages::percent_decode(&store.settings_page()).contains("data-start=\"\""));
        for (_, url) in ENGINES {
            assert!(url.starts_with("https://") && url.contains("%s"));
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
            let page = store.page(&Navigation::to(url), true, true).unwrap();
            for secret in ["PostalTest", "TestTown", "a.test", "b.test", "somebody", "made"] {
                assert!(!page.contains(secret), "{url} {secret}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
