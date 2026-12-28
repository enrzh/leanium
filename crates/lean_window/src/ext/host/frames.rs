//! Scripts of extensions in the documents of a tab: which frames there are, what is put into
//! them, and which scripts an extension adds for pages that come.
//!
//! A frame is known here once something of an extension is in it. Its address is the one that the
//! browser has loaded, not one that the page says.

use lean_shell::session::FrameSaid;

use super::super::installed::{code, joined};
use super::*;

/// Most frames of one page that are kept.
const MOST_FRAMES: usize = 100;
/// Most values in all that an extension says of the scripts it adds.
const MOST_VALUES: usize = 100_000;
/// How script calls what `ContentScript::parse` reads.
const NAMES: [&str; 5] = ["excludeMatches", "allFrames", "matchAboutBlank", "matchOriginAsFallback", "runAt"];

/// What is kept of the scripts that an extension has added, for the next time. `None` if that is
/// nothing.
pub(super) fn kept_scripts(added: &[(String, Json, ContentScript)], version: &str) -> Option<Json> {
    let stays = |one: &&Json| one.get("persistAcrossSessions") != Some(&Json::Bool(false));
    let list: Vec<Json> = added.iter().map(|a| &a.1).filter(stays).cloned().collect();
    (!list.is_empty()).then(|| object(vec![("version", text(version)), ("list", Json::List(list))]))
}

/// A document in a frame.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Framed {
    /// The frame that it is in, 0 for the page.
    pub(super) parent: u32,
    pub(super) url: String,
}

/// The document of a frame of this page.
pub fn at(page: u64, frame: u32) -> PageId {
    u64::from(frame) << 32 | page & 0xffff_ffff
}

/// The page that a document is in.
pub fn top(document: PageId) -> u64 {
    document & 0xffff_ffff
}

/// The number of its frame, 0 for the page.
pub fn frame_of(document: PageId) -> u32 {
    (document >> 32) as u32
}

/// Whether a document is one of these pages, or in one, and in this frame if there is a number.
pub(super) fn is_in(document: PageId, pages: [PageId; 2], frame: Option<f64>) -> bool {
    pages.contains(&top(document)) && frame.is_none_or(|f| f == f64::from(frame_of(document)))
}

impl Host {
    /// The documents in frames of a page.
    pub(super) fn frames_of(&self, page: PageId) -> Vec<PageId> {
        if frame_of(page) != 0 {
            return Vec::new();
        }
        self.frames.keys().copied().filter(|p| top(*p) == page).collect()
    }

    /// Takes what is said in a frame of a page.
    pub fn hear_in(&mut self, page: u64, said: &FrameSaid, now: Instant, ms: f64) {
        let document = at(page, said.frame);
        if said.frame == 0 {
            return;
        }
        if said.gone {
            // With all that is in it.
            let mut open = vec![document];
            while let Some(d) = open.pop() {
                self.gone_alone(d);
                open.extend(self.frames_of(page).into_iter().filter(|f| self.frames.get(f).is_some_and(|f| f.parent == frame_of(d))));
            }
            return;
        }
        if said.text.is_empty() {
            self.gone_alone(document);
            if self.frames_of(page).len() < MOST_FRAMES {
                self.frames.insert(document, Framed { parent: said.parent, url: said.url.clone() });
                self.tell_way(document, &["webNavigation.onCommitted", "webNavigation.onDOMContentLoaded", "webNavigation.onCompleted"], now, ms);
            }
            return;
        }
        // A refusal may come from the replacement document. It can only
        // fail a pending request addressed to this frame.
        if let Some((n, extension)) = said.text.strip_prefix('@').and_then(|s| s.split_once(':')) {
            let Ok(n) = n.parse::<u64>() else { return };
            let Some(a) = self.asked.get(&n).filter(|a| a.extension == extension && a.left.contains(&document)) else { return };
            let why = "the frame document changed".to_owned();
            if a.is_script {
                self.script_ends(n, document, Err(why));
            } else if let Some(Asked { from: Some(from), .. }) = self.asked.remove(&n) {
                self.reply(extension, from, Err(why));
            }
            return;
        }
        if self.frames.get(&document).is_some_and(|f| f.url == said.url) {
            self.hear(document, &said.url, &said.text, now, ms);
        }
    }

    // ----- what is put into pages -----

    pub(super) fn scripting(&mut self, e: &Extension, from: (PageId, f64), name: &str, info: &Json, now: Instant) -> Called {
        match name {
            "scripting.executeScript" | "scripting.insertCSS" | "scripting.removeCSS" => self.inject(e, from, info, name, now),
            "scripting.registerContentScripts" | "scripting.updateContentScripts" => self.add_scripts(e, info, name.contains("update"), now),
            "scripting.getRegisteredContentScripts" => {
                let ids = info.get("ids").map(|_| info.texts("ids"));
                let all = self.states.get(&e.id).map(|s| s.added.iter().filter(|a| ids.as_ref().is_none_or(|i| i.contains(&a.0))).map(|a| a.1.clone()).collect());
                Ok(Came::Now(Json::List(all.unwrap_or_default())))
            }
            "scripting.unregisterContentScripts" => {
                let ids = info.get("ids").map(|_| info.texts("ids"));
                if let Some(s) = self.states.get_mut(&e.id) {
                    if let Some(lost) = ids.iter().flatten().find(|i| !s.added.iter().any(|a| a.0 == **i)) {
                        return Err(format!("Nonexistent script ID '{lost}'"));
                    }
                    s.added.retain(|a| ids.as_ref().is_some_and(|i| !i.contains(&a.0)));
                    s.unwritten.get_or_insert(now + WRITES);
                }
                self.tell_added(e);
                Ok(Came::Now(Json::Null))
            }
            _ => Err(format!("{name} is not there")),
        }
    }

    pub(super) fn tell_added(&mut self, e: &Extension) {
        let all = self.states.get(&e.id).map(|s| s.added.iter().map(|a| a.2.clone()).collect()).unwrap_or_default();
        self.orders.push_back(Order::Scripts(e.id.clone(), all));
    }

    /// Takes the scripts back that were kept when the browser was last closed. Those of another
    /// version of the extension are not: it registers them again when it is installed.
    pub(super) fn restore_scripts(&mut self, e: &Extension, kept: &Json) {
        if !e.has("scripting") || kept.get("version").and_then(Json::text) != Some(&e.manifest.version) {
            return;
        }
        let list = kept.get("list").map(Json::items).unwrap_or_default();
        let read = |one: &Json| {
            let id = one.get("id").and_then(Json::text)?.to_owned();
            let script = ContentScript::parse(one, NAMES).ok()?;
            // Its files may have gone.
            (!script.matches.is_empty() && script.js.iter().chain(&script.css).all(|f| e.file(f).is_some())).then(|| (id, one.clone(), script))
        };
        let added: Vec<_> = list.iter().take(MOST).filter_map(read).collect();
        if let Some(s) = self.states.get_mut(&e.id).filter(|_| !added.is_empty()) {
            s.added = added;
        }
    }

    fn add_scripts(&mut self, e: &Extension, list: &Json, is_update: bool, now: Instant) -> Called {
        let Some(s) = self.states.get_mut(&e.id) else { return Err("the extension is off".into()) };
        let mut added = s.added.clone();
        for one in list.items().iter().take(MOST) {
            let id = one.get("id").and_then(Json::text).filter(|i| !i.is_empty() && !i.starts_with('_') && i.len() < 1000).ok_or("a script needs an id")?;
            let old = added.iter().position(|a| a.0 == id);
            let mut whole = one.clone();
            match old {
                Some(at) if is_update => {
                    // What is not named stays.
                    let before = added.remove(at).1;
                    if let Json::Object(all) = &mut whole {
                        all.extend(before.members().iter().filter(|(n, _)| one.get(n).is_none()).cloned());
                    }
                }
                Some(_) => return Err(format!("Duplicate script ID '{id}'")),
                None if is_update => return Err(format!("Nonexistent script ID '{id}'")),
                None => {}
            }
            let script = ContentScript::parse(&whole, NAMES)?;
            if script.matches.is_empty() {
                return Err(format!("Script with ID '{id}' must specify 'matches'"));
            }
            if let Some(lost) = script.js.iter().chain(&script.css).find(|f| e.file(f).is_none()) {
                return Err(format!("Could not load file: '{lost}'."));
            }
            added.push((id.to_owned(), whole, script));
        }
        if added.len() > MOST || added.iter().map(|a| a.1.count()).sum::<usize>() > MOST_VALUES {
            return Err("there are too many scripts".into());
        }
        s.added = added;
        s.unwritten.get_or_insert(now + WRITES);
        self.tell_added(e);
        Ok(Came::Now(Json::Null))
    }

    /// The documents that a script is for, as the extension names them. Those that it may not see
    /// are an error if they are named, and left out if all are meant.
    fn targets(&self, e: &Extension, target: &Json) -> Result<Vec<PageId>, String> {
        const NOT_LET: &str = "Cannot access contents of the page. The extension was not allowed this site.";
        let number = target.get("tabId").and_then(Json::number);
        let tab = self.tabs.iter().find(|t| Some(t.id as f64) == number).ok_or("No tab with that id.")?;
        let page = tab.pages.first().copied().filter(|p| *p != 0).ok_or("the page is not there yet")?;
        let lent = self.is_lent(e, tab);
        let may = |document: PageId| match self.frames.get(&document) {
            Some(f) => e.may_see(&f.url) || lent && same_site(&f.url, &tab.url),
            None => frame_of(document) == 0 && (e.may_see(&tab.url) || lent),
        };
        // A main document can start a world on demand. A frame needs one already.
        let ready = |d| d == page || self.heeds.contains_key(&(d, e.id.clone()));
        if target.get("allFrames").is_some_and(Json::is_true) {
            let all: Vec<PageId> = std::iter::once(page).chain(self.frames_of(page)).filter(|d| may(*d) && ready(*d)).collect();
            return if all.is_empty() { Err(NOT_LET.into()) } else { Ok(all) };
        }
        let Some(frames) = target.get("frameIds").map(Json::items).filter(|f| !f.is_empty()) else {
            return if may(page) { Ok(vec![page]) } else { Err(NOT_LET.into()) };
        };
        let mut all = Vec::new();
        for one in frames.iter().take(MOST_FRAMES) {
            let frame = one.number().filter(|n| (0.0..=f64::from(u32::MAX)).contains(n) && n.fract() == 0.0).ok_or("a frame has a number")?;
            let document = at(page, frame as u32);
            if document != page && !self.frames.contains_key(&document) {
                return Err(format!("No frame with id {frame} in tab with id {}.", tab.id));
            }
            if !may(document) {
                return Err(NOT_LET.into());
            }
            if !ready(document) {
                return Err("the extension is not loaded in this frame".into());
            }
            if !all.contains(&document) {
                all.push(document);
            }
        }
        Ok(all)
    }

    fn inject(&mut self, e: &Extension, from: (PageId, f64), info: &Json, name: &str, now: Instant) -> Called {
        let is_css = name != "scripting.executeScript";
        let targets = self.targets(e, info.get("target").unwrap_or(&Json::Null))?;
        let main = !is_css && info.get("world").and_then(Json::text) == Some("MAIN");
        let mut all = Vec::new();
        let mut left = MAX_TEXT;
        for name in info.texts("files").iter().take(100) {
            let source = e.script_text(name, left).ok_or_else(|| format!("Could not load file: '{name}'."))?;
            left = left.checked_sub(name.len() + source.len()).ok_or("the script is too long")?;
            all.push((name.clone(), source));
        }
        let given = info.get(if is_css { "css" } else { "code" }).and_then(Json::text);
        all.extend(given.map(|t| (String::new(), t.to_owned())));
        if all.is_empty() {
            return Err("there is nothing to put into the page".into());
        }
        let list = if is_css { all.into_iter().map(|(_, t)| Json::Text(t)).collect() } else { all.into_iter().map(|(name, t)| code(&name, t)).collect() };
        let n = self.ask(&e.id, Some(from), targets.clone(), !is_css)?;
        if let Some(asked) = self.asked.get_mut(&n) {
            asked.deadline = Some(now + Duration::from_secs(60));
        }
        let mut words = vec![("do", text("inject")), ("x", text(&e.id)), ("n", Json::Number(n as f64)), (if is_css { "css" } else { "files" }, Json::List(list))];
        words.push(("main", Json::Bool(main)));
        words.push(("off", Json::Bool(name == "scripting.removeCSS")));
        let words = object(words).write();
        let overhead = 4 + n.to_string().len() + e.id.len();
        let too_long = targets.iter().filter_map(|d| self.frames.get(d)).any(|f| f.url.len().saturating_add(overhead) > MAX_TEXT.saturating_sub(words.len()));
        if words.len() > MAX_TEXT || too_long || self.orders.len() + targets.len() + 1 > 10 * MOST {
            self.asked.remove(&n);
            return Err("the script is too long to be put into a page later".into());
        }
        for document in targets {
            if frame_of(document) != 0 {
                if let Some(frame) = self.frames.get(&document) {
                    self.send(document, lean_shell::session::World::for_frame(&frame.url, n, &e.id, &words));
                }
                continue;
            }
            let Some(tab) = self.tabs.iter().find(|t| t.pages[0] == document) else { continue };
            let url = tab.url.clone();
            if !self.heeds.contains_key(&(document, e.id.clone())) {
                let (text, _) = joined([(String::new(), |room: usize| e.for_injection(self.private, room.min(MAX_TEXT - 20)))]);
                let Some(text) = text else {
                    self.asked.remove(&n);
                    return Err("the extension is too large for this page".into());
                };
                self.orders.push_back(Order::Inject(document, url.clone(), n, text));
            }
            self.orders.push_back(Order::Inject(document, url, n, words.clone()));
        }
        Ok(Came::Later)
    }

    /// The approved main document went away before delivery.
    pub fn injection_lost(&mut self, n: u64, page: PageId) {
        if self.asked.get(&n).is_some_and(|a| a.left.contains(&page)) {
            self.script_ends(n, page, Err("the document changed".into()));
        }
    }

    /// What has come of a script in one of the documents that it was put into.
    pub(super) fn script_ends(&mut self, n: u64, document: PageId, came: Result<Json, String>) {
        let Some(asked) = self.asked.get_mut(&n) else { return };
        asked.left.retain(|p| *p != document);
        let is_last = asked.left.is_empty();
        if is_last && asked.results.is_empty() {
            if let Err(why) = came {
                let Some(Asked { extension, from: Some(from), .. }) = self.asked.remove(&n) else { return };
                return self.reply(&extension, from, Err(why));
            }
        }
        let frame = ("frameId", Json::Number(f64::from(frame_of(document))));
        let told = match came {
            Ok(value) => vec![frame, ("result", value)],
            Err(why) => vec![frame, ("result", Json::Null), ("error", Json::Text(why))],
        };
        // The page comes first.
        let place = if frame_of(document) == 0 { 0 } else { asked.results.len() };
        asked.results.insert(place, object(told));
        if is_last {
            let Some(asked) = self.asked.remove(&n) else { return };
            if let Some(from) = asked.from {
                self.reply(&asked.extension, from, Ok(Json::List(asked.results)));
            }
        }
    }

    // ----- webNavigation -----

    fn told_frame(&self, tab: &Tab, document: PageId, ms: Option<f64>) -> Json {
        let framed = self.frames.get(&document);
        let parent = framed.map_or(-1.0, |f| f64::from(f.parent));
        let url = framed.map_or(&tab.url, |f| &f.url);
        let mut all = vec![
            ("tabId", Json::Number(tab.id as f64)),
            ("frameId", Json::Number(f64::from(frame_of(document)))),
            ("parentFrameId", Json::Number(parent)),
            ("processId", Json::Number(0.0)),
            ("url", text(url)),
            ("errorOccurred", Json::Bool(false)),
            ("frameType", text(if framed.is_some() { "sub_frame" } else { "outermost_frame" })),
        ];
        all.extend(ms.map(|ms| ("timeStamp", Json::Number(ms))));
        object(all)
    }

    /// `webNavigation`: only of what the extension may see.
    pub(super) fn ways(&self, e: &Extension, name: &str, info: &Json) -> Result<Json, String> {
        let number = info.get("tabId").and_then(Json::number);
        let Some(tab) = self.tabs.iter().find(|t| Some(t.id as f64) == number) else { return Ok(Json::Null) };
        let page = tab.pages.into_iter().find(|p| *p != 0).unwrap_or(0);
        let sees = |d: PageId| match self.frames.get(&d) {
            Some(f) => e.may_see(&f.url) || owner(&f.url) == Some(&e.id) || self.is_lent(e, tab) && same_site(&f.url, &tab.url),
            None => self.sees(e, tab),
        };
        let all = std::iter::once(page).chain(self.frames_of(page)).filter(|d| sees(*d));
        match name {
            "webNavigation.getAllFrames" => Ok(Json::List(all.map(|d| self.told_frame(tab, d, None)).collect())),
            "webNavigation.getFrame" => {
                let frame = info.get("frameId").and_then(Json::number).unwrap_or(0.0);
                let found = all.into_iter().find(|d| f64::from(frame_of(*d)) == frame);
                Ok(found.map_or(Json::Null, |d| self.told_frame(tab, d, None)))
            }
            _ => Err(format!("{name} is not there")),
        }
    }

    /// Tells the extensions that listen that a document has come.
    pub(super) fn tell_way(&mut self, document: PageId, names: &[&str], now: Instant, ms: f64) {
        let Some(tab) = self.tabs.iter().find(|t| t.pages.contains(&top(document))).cloned() else { return };
        for e in self.extensions.clone() {
            let url = self.frames.get(&document).map_or(&tab.url, |f| &f.url);
            if !e.has("webNavigation") || !e.may_see(url) {
                continue;
            }
            let told = self.told_frame(&tab, document, Some(ms));
            for name in names {
                self.tell(&e, name, vec![told.clone()], false, now);
            }
        }
    }
}
