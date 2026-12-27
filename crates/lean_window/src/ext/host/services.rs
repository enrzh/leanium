//! What extensions use of the browser and the system: keys, notifications, a document out of
//! sight, and whether the user is there.

use super::*;
use crate::ext::commands::Keys;

/// How often it is looked whether the user is there, if anybody wants to be told.
const LOOKS: Duration = Duration::from_secs(15);
/// He is not if he has done nothing for so long, if an extension does not say otherwise.
const AWAY: f64 = 60.0;
const MOST_TEXT: usize = 1000;

/// The document out of sight. An extension has one at most.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Beside {
    #[default]
    None,
    /// It was asked for: its address, the question, and since when.
    Asked(String, u64, Instant),
    /// It has begun.
    Starting(String, u64, Instant, PageId),
    /// It is there.
    Ready(String, PageId),
}

impl Beside {
    pub(super) fn page(&self) -> Option<PageId> {
        match self {
            Beside::Starting(.., page) | Beside::Ready(_, page) => Some(*page),
            _ => None,
        }
    }

    pub(super) fn address(&self) -> Option<&str> {
        match self {
            Beside::Ready(url, _) => Some(url),
            _ => None,
        }
    }

    /// When it takes too long.
    pub(super) fn until(&self) -> Option<Instant> {
        match self {
            Beside::Asked(.., since) | Beside::Starting(_, _, since, _) => Some(*since + BEGINS),
            _ => None,
        }
    }
}

impl Host {
    // ----- the document out of sight -----

    pub(super) fn offscreen(&mut self, e: &Extension, from: (PageId, f64), name: &str, info: &Json, now: Instant) -> Called {
        let Some(beside) = self.states.get(&e.id).map(|s| s.beside.clone()) else { return Err("the extension is off".into()) };
        match name {
            "offscreen.hasDocument" => Ok(Came::Now(Json::Bool(beside != Beside::None))),
            "offscreen.createDocument" => {
                if beside != Beside::None {
                    return Err("Only a single offscreen document may be created.".into());
                }
                let url = self.way(e, info.get("url").and_then(Json::text).unwrap_or_default())?;
                if owner(&url) != Some(&e.id) || url.split(['?', '#']).next() == Some(&e.address(BACKGROUND)) {
                    return Err("the document has to be a page of the extension".into());
                }
                let n = self.ask(&e.id, Some(from), Vec::new(), false)?;
                if let Some(s) = self.states.get_mut(&e.id) {
                    s.beside = Beside::Asked(url.clone(), n, now);
                }
                self.orders.push_back(Order::StartBeside(e.id.clone(), url));
                Ok(Came::Later)
            }
            "offscreen.closeDocument" => {
                self.end_beside(&e.id, "the document was closed");
                if beside == Beside::None { Err("No current offscreen document.".into()) } else { Ok(Came::Now(Json::Null)) }
            }
            _ => Err(format!("{name} is not there")),
        }
    }

    /// That document has begun as this page. False if nobody wants it any more.
    pub fn begun_beside(&mut self, extension: &str, page: PageId) -> bool {
        let Some(s) = self.states.get_mut(extension) else { return false };
        let Beside::Asked(url, n, since) = s.beside.clone() else { return false };
        s.beside = Beside::Starting(url, n, since, page);
        true
    }

    pub(super) fn is_beside(&self, extension: &str, page: PageId) -> bool {
        self.states.get(extension).is_some_and(|s| s.beside.page() == Some(page))
    }

    /// A page has run its scripts, perhaps that document.
    pub(super) fn beside_ready_if(&mut self, extension: &str, page: PageId) {
        let Some(s) = self.states.get_mut(extension).filter(|s| s.beside.page() == Some(page)) else { return };
        let Beside::Starting(url, n, ..) = s.beside.clone() else { return };
        s.beside = Beside::Ready(url, page);
        self.settle(n, Ok(Json::Null));
    }

    /// It ends, or it did not come.
    pub(super) fn end_beside(&mut self, extension: &str, why: &str) {
        let Some(s) = self.states.get_mut(extension) else { return };
        let beside = std::mem::take(&mut s.beside);
        if let Beside::Asked(_, n, _) | Beside::Starting(_, n, ..) = beside {
            self.settle(n, Err(why.to_owned()));
        }
        if let Some(page) = beside.page() {
            self.orders.push_back(Order::End(page));
            self.gone(page);
        }
    }

    fn settle(&mut self, n: u64, came: Result<Json, String>) {
        if let Some(Asked { extension, from: Some(from), .. }) = self.asked.remove(&n) {
            self.reply(&extension, from, came);
        }
    }

    // ----- keys -----

    /// What the user means by these keys: an extension, and its command.
    pub fn command(&self, pressed: &Keys) -> Option<(String, String)> {
        self.extensions.iter().find_map(|e| {
            let found = e.manifest.commands.iter().find(|c| c.keys.as_ref().is_some_and(|k| k.are(pressed)))?;
            Some((e.id.clone(), found.name.clone()))
        })
    }

    /// The user has pressed the keys of a command on this tab. As with a click on the button, that
    /// lends the page to the extension.
    pub fn run_command(&mut self, extension: &str, name: &str, tab: u64, now: Instant) {
        if name == "_execute_action" {
            let item = Item { extension: extension.to_owned(), id: None, label: String::new() };
            return self.choose(&item, tab, &Under::default(), now);
        }
        let Some(e) = self.extensions.iter().find(|e| e.id == extension).cloned() else { return };
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab).cloned() else { return };
        self.lend(&e, &tab);
        let there = self.tab_for(&e, &tab);
        self.tell(&e, "commands.onCommand", vec![text(name), there], false, now);
    }

    // ----- notifications -----

    pub(super) fn notices(&mut self, e: &Extension, name: &str, first: &Json, second: &Json) -> Called {
        match name {
            "notifications.create" => {
                // The name may be left out.
                let (id, info) = if first.text().is_some() { (first.text(), second) } else { (None, first) };
                let of = |name: &str| info.get(name).and_then(Json::text).unwrap_or_default().chars().take(MOST_TEXT).collect::<String>();
                if of("title").is_empty() && of("message").is_empty() {
                    return Err("Some of the required properties are missing: type, iconUrl, title and message.".into());
                }
                self.last += 1;
                let id = id.filter(|i| !i.is_empty() && i.len() <= 500).map_or_else(|| self.last.to_string(), str::to_owned);
                self.orders.push_back(Order::Notice { name: e.manifest.name.clone(), title: of("title"), body: of("message") });
                Ok(Came::Now(Json::Text(id)))
            }
            // The system has them, and does not tell what becomes of them.
            "notifications.clear" | "notifications.update" => Ok(Came::Now(Json::Bool(false))),
            "notifications.getAll" => Ok(Came::Now(object(Vec::new()))),
            "notifications.getPermissionLevel" => Ok(Came::Now(text("granted"))),
            _ => Err(format!("{name} is not there")),
        }
    }

    // ----- whether the user is there -----

    fn presence(&self, away: f64) -> &'static str {
        match self.sense.map_or((0.0, false), |s| s()) {
            (_, true) => "locked",
            (seconds, _) if seconds >= away => "idle",
            _ => "active",
        }
    }

    pub(super) fn idle(&mut self, e: &Extension, name: &str, info: &Json) -> Called {
        let seconds = info.number().unwrap_or(AWAY).max(15.0);
        match name {
            "idle.queryState" => Ok(Came::Now(text(self.presence(seconds)))),
            "idle.setDetectionInterval" => {
                if let Some(s) = self.states.get_mut(&e.id) {
                    s.away = Some(seconds);
                }
                Ok(Came::Now(Json::Null))
            }
            _ => Err(format!("{name} is not there")),
        }
    }

    fn hears_of_idle(&self, e: &Extension) -> bool {
        const NAME: &str = "idle.onStateChanged";
        e.has("idle") && (self.states.get(&e.id).is_some_and(|s| s.heeds.contains(NAME)) || !self.listeners(&e.id, NAME, true).is_empty())
    }

    /// Tells who wants to know whether the user has come or gone.
    pub(super) fn look_for_user(&mut self, now: Instant) {
        if self.looked.is_some_and(|at| now < at + LOOKS) {
            return;
        }
        for e in self.extensions.clone() {
            if !self.hears_of_idle(&e) {
                continue;
            }
            self.looked = Some(now);
            let is = self.presence(self.states.get(&e.id).and_then(|s| s.away).unwrap_or(AWAY));
            let before = self.states.get_mut(&e.id).map(|s| std::mem::replace(&mut s.presence, is)).unwrap_or_default();
            if before != is && !(before.is_empty() && is == "active") {
                self.tell(&e, "idle.onStateChanged", vec![text(is)], false, now);
            }
        }
    }

    pub(super) fn looks_at(&self) -> Option<Instant> {
        let at = self.looked.map(|at| at + LOOKS)?;
        self.extensions.iter().any(|e| self.hears_of_idle(e)).then_some(at)
    }
}
