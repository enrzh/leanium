//! Requests of pages: who may see them (`webRequest`), and rules to refuse them
//! (`declarativeNetRequest`). The blocker does both, see `lean_shell::blocker`.

use lean_shell::blocker::{Sight, Step};

use super::*;
use crate::ext::rules::{Rule, MAX_FILTER, MAX_OWN};

const EVENTS: [&str; 5] = ["onBeforeRequest", "onBeforeRedirect", "onResponseStarted", "onCompleted", "onErrorOccurred"];
const SETS: [&str; 2] = ["dynamic", "session"];

/// Rules that an extension has brought itself, and the files of its manifest that count.
#[derive(Default)]
pub(super) struct Rules {
    /// Those that are kept, and those that end with the browser.
    own: [Vec<(u64, Json, usize)>; 2],
    /// The names of files if they are others than the manifest says.
    sets: Option<Vec<String>>,
}

impl Rules {
    /// What was kept of them.
    pub(super) fn read(kept: Option<&Json>) -> Rules {
        let Some(kept) = kept else { return Rules::default() };
        let own = kept.get("own").map(Json::items).unwrap_or_default().iter().take(MAX_OWN);
        let mut room = MAX_FILTER;
        let own = own.filter_map(|r| {
            let before = room;
            let id = Rule::parse_with_budget(r, &mut room).ok()?.id;
            Some((id, r.clone(), before - room))
        }).collect();
        Rules { own: [own, Vec::new()], sets: kept.get("sets").filter(|s| matches!(s, Json::List(_))).map(|_| kept.texts("sets")) }
    }

    /// What is to be kept.
    pub(super) fn kept(&self) -> Option<Json> {
        if self.own[0].is_empty() && self.sets.is_none() {
            return None;
        }
        let list = Json::List(self.own[0].iter().map(|r| r.1.clone()).collect());
        let sets = self.sets.as_ref().map(|s| ("sets", Json::List(s.iter().map(|s| text(s)).collect())));
        Some(object(std::iter::once(("own", list)).chain(sets).collect()))
    }
}

/// The files with rules in the manifest: the name, whether it counts, and the file.
fn files_of(e: &Extension) -> Vec<(String, bool, String)> {
    let all = e.manifest.whole.get("declarative_net_request").and_then(|d| d.get("rule_resources")).map(Json::items).unwrap_or_default();
    let read = |r: &Json| Some((r.get("id")?.text()?.to_owned(), r.get("enabled").is_some_and(Json::is_true), file_name(r.get("path")?.text()?)?));
    all.iter().take(100).filter_map(read).collect()
}

/// The beginning of an address, up to its path.
pub(super) fn origin_of(url: &str) -> &str {
    url.match_indices('/').nth(2).map_or(url, |(at, _)| &url[..at])
}

impl Host {
    // ----- rules -----

    fn sets_of(&self, e: &Extension) -> Vec<String> {
        let chosen = self.states.get(&e.id).and_then(|s| s.rules.sets.clone());
        let is_on = |(name, on, _): &(String, bool, String)| chosen.as_ref().map_or(*on, |c| c.contains(name));
        files_of(e).into_iter().filter(is_on).map(|f| f.0).collect()
    }

    /// Has the blocker take the rules of an extension as they are now, or none if it has no right
    /// to that.
    pub(super) fn tell_rules(&mut self, e: &Extension) {
        let has = e.has("declarativeNetRequest");
        let sets = self.sets_of(e);
        let files: Vec<String> = files_of(e).into_iter().filter(|f| has && sets.contains(&f.0)).map(|f| f.2).collect();
        let Some(s) = self.states.get_mut(&e.id) else { return };
        let own: Vec<Json> = if has { s.rules.own.iter().flatten().map(|r| r.1.clone()).collect() } else { Vec::new() };
        let is_none = files.is_empty() && own.is_empty();
        if is_none && !s.has_rules {
            return;
        }
        s.has_rules = !is_none;
        self.orders.push_back(Order::Rules { extension: e.id.clone(), files, rules: own });
    }

    pub(super) fn net_rules(&mut self, e: &Extension, name: &str, info: &Json, now: Instant) -> Called {
        let list = |all: Vec<String>| Json::List(all.into_iter().map(Json::Text).collect());
        let numbers = |name: &str| info.get(name).map(|l| l.items().iter().filter_map(Json::number).map(|n| n as u64).collect::<BTreeSet<u64>>());
        let which = usize::from(name.contains("Session"));
        match name {
            "declarativeNetRequest.getEnabledRulesets" => Ok(Came::Now(list(self.sets_of(e)))),
            "declarativeNetRequest.updateEnabledRulesets" => {
                let (on, off) = (info.texts("enableRulesetIds"), info.texts("disableRulesetIds"));
                let all: Vec<String> = files_of(e).into_iter().map(|f| f.0).collect();
                if let Some(lost) = on.iter().chain(&off).find(|n| !all.contains(n)) {
                    return Err(format!("Invalid ruleset id: {lost}."));
                }
                let mut sets = self.sets_of(e);
                sets.retain(|s| !off.contains(s) && !on.contains(s));
                sets.extend(on);
                if let Some(s) = self.states.get_mut(&e.id) {
                    s.rules.sets = Some(sets);
                    s.unwritten.get_or_insert(now + WRITES);
                }
                self.tell_rules(e);
                Ok(Came::Now(Json::Null))
            }
            "declarativeNetRequest.getDynamicRules" | "declarativeNetRequest.getSessionRules" => {
                let meant = numbers("ruleIds");
                let all = self.states.get(&e.id).map(|s| s.rules.own[which].iter().filter(|r| meant.as_ref().is_none_or(|m| m.contains(&r.0))).map(|r| r.1.clone()).collect());
                Ok(Came::Now(Json::List(all.unwrap_or_default())))
            }
            "declarativeNetRequest.updateDynamicRules" | "declarativeNetRequest.updateSessionRules" => {
                let Some(s) = self.states.get_mut(&e.id) else { return Err("the extension is off".into()) };
                let gone = numbers("removeRuleIds").unwrap_or_default();
                // All of it, or nothing.
                let mut all: Vec<_> = s.rules.own[which].iter().filter(|r| !gone.contains(&r.0)).cloned().collect();
                // The blocker compiles both lists together, before the manifest files.
                let used = all.iter().chain(&s.rules.own[1 - which]).map(|r| r.2).sum::<usize>();
                let mut room = MAX_FILTER.saturating_sub(used);
                let mut there: BTreeSet<u64> = all.iter().map(|r| r.0).collect();
                for rule in info.get("addRules").map(Json::items).unwrap_or_default() {
                    let before = room;
                    let id = Rule::parse_with_budget(rule, &mut room)?.id;
                    if !there.insert(id) {
                        return Err(format!("Rule with id {id} does not have a unique ID."));
                    }
                    if all.len() >= MAX_OWN {
                        return Err(format!("{} rule count exceeded.", SETS[which]));
                    }
                    all.push((id, rule.clone(), before - room));
                }
                s.rules.own[which] = all;
                if which == 0 {
                    s.unwritten.get_or_insert(now + WRITES);
                }
                self.tell_rules(e);
                Ok(Came::Now(Json::Null))
            }
            "declarativeNetRequest.isRegexSupported" => Ok(Came::Now(object(vec![("isSupported", Json::Bool(false)), ("reason", text("syntaxError"))]))),
            _ => Err(format!("{name} is not there")),
        }
    }

    // ----- what pages ask for -----

    /// Whether any extension wants to be told of requests. One whose background has yet to begin may
    /// want it, and hears then of what was asked for meanwhile.
    pub fn looks_at_requests(&self) -> bool {
        let is_one = |n: &String| n.starts_with("webRequest.");
        let has = |id: &str| self.extensions.iter().any(|e| e.id == id && e.has("webRequest"));
        let begins = |s: &State| matches!(s.back, Back::Asked(_) | Back::Starting(..));
        self.states.iter().any(|(id, s)| (begins(s) || s.heeds.iter().any(is_one)) && has(id)) || self.heeds.iter().any(|((_, id), names)| names.iter().any(is_one) && has(id))
    }

    /// What extensions are told of a request in any case.
    pub(super) fn told_of(&self, sight: &Sight, ms: f64) -> Vec<(&'static str, Json)> {
        let tab = self.tabs.iter().find(|t| sight.page != 0 && t.pages.contains(&sight.page)).cloned();
        let frame = self.frames_of(sight.page).into_iter().find(|f| !sight.by.is_empty() && self.frames.get(f).is_some_and(|f| f.url == sight.by));
        let is_page = tab.as_ref().is_some_and(|t| t.url == sight.by) || frame.is_none();
        let frame = if is_page { 0 } else { frame.map_or(0, frame_of) };
        let kind = match sight.kind {
            "document" => "main_frame",
            "subdocument" => "sub_frame",
            other => other,
        };
        let mut told = vec![
            ("requestId", Json::Text(sight.number.to_string())),
            ("url", text(&sight.url)),
            ("method", text(&sight.method)),
            ("type", text(kind)),
            ("tabId", Json::Number(tab.as_ref().map_or(-1.0, |t| t.id as f64))),
            ("frameId", Json::Number(f64::from(frame))),
            ("parentFrameId", Json::Number(-1.0)),
            ("timeStamp", Json::Number(ms)),
        ];
        if !sight.by.is_empty() {
            told.push(("initiator", text(origin_of(&sight.by))));
        }
        told
    }

    /// A page has asked for something. Only extensions that may see both sides hear of it.
    pub fn saw(&mut self, sight: &Sight, now: Instant, ms: f64) {
        let mut told = self.told_of(sight, ms);
        let names: &[&str] = match &sight.step {
            Step::Begins => &EVENTS[..1],
            Step::Leads(to, status) => {
                told.extend([("redirectUrl", text(to)), ("statusCode", Json::Number(f64::from(*status)))]);
                &EVENTS[1..2]
            }
            Step::Ends(status) => {
                told.extend([("statusCode", Json::Number(f64::from(*status))), ("fromCache", Json::Bool(false))]);
                &EVENTS[2..4]
            }
            Step::Fails => {
                told.push(("error", text("net::ERR_FAILED")));
                &EVENTS[4..]
            }
        };
        let told = object(told);
        for e in self.extensions.clone() {
            if !e.sees_request(&sight.url, &sight.by) || matches!(&sight.step, Step::Leads(to, _) if !e.sees_request(to, &sight.by)) {
                continue;
            }
            for name in names {
                self.tell(&e, &format!("webRequest.{name}"), vec![told.clone()], false, now);
            }
        }
    }
}
