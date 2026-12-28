//! The rights of an extension while it runs: what it asks the user for, and what it gives back.
//!
//! It can only ask for what its manifest has as optional, and only from a page of its own that
//! the user has just used. Whether that is so, the window knows, which also asks the user. What he
//! allows is kept by `ext::store` and comes back with the next list of extensions.

use std::sync::Arc;
use std::time::Instant;

use super::*;

/// Rights in one question.
const MOST_ASKED: usize = 50;

fn list(all: impl Iterator<Item = String>) -> Json {
    Json::List(all.map(Json::Text).collect())
}

/// Rights as script has them.
fn told(all: &[String]) -> Json {
    let (sites, names): (Vec<String>, Vec<String>) = all.iter().cloned().partition(|r| Pattern::parse(r).is_some());
    object(vec![("permissions", list(names.into_iter())), ("origins", list(sites.into_iter()))])
}

impl Host {
    pub(super) fn rights(&mut self, e: &Extension, from: (PageId, f64), tab: Option<&Tab>, name: &str, info: &Json, now: Instant) -> Called {
        let has = |right: &String| if Pattern::parse(right).is_some() { e.covers(right) } else { e.has(right) };
        let mut all = info.texts("permissions");
        // What is no pattern is no site.
        let sites = info.texts("origins");
        if let Some(wrong) = sites.iter().find(|s| Pattern::parse(s).is_none()) {
            return Err(format!("Invalid value for origin pattern {wrong}"));
        }
        all.extend(sites);
        match name {
            "permissions.contains" => Ok(Came::Now(Json::Bool(all.iter().all(has)))),
            "permissions.getAll" => {
                let mut all = e.manifest.permissions.clone();
                all.extend(e.manifest.whole.texts("host_permissions"));
                all.extend(e.granted.iter().cloned());
                Ok(Came::Now(told(&all)))
            }
            "permissions.request" => {
                all.retain(|r| !has(r));
                all.sort();
                all.dedup();
                if all.is_empty() {
                    return Ok(Came::Now(Json::Bool(true)));
                }
                if self.private {
                    return Err("extensions get no more rights in a private window".into());
                }
                if all.len() > MOST_ASKED || !all.iter().all(|r| e.offers(r)) {
                    // Also what is in the manifest, but not in this browser.
                    let known = all.iter().all(|r| e.offers(r) || e.manifest.whole.texts("optional_permissions").contains(r));
                    return if known { Ok(Came::Now(Json::Bool(false))) } else { Err("Only permissions specified in the manifest may be requested.".into()) };
                }
                let pane = self.pane(from.0).is_some_and(|p| p.page == from.0 && p.extension == e.id && p.window == self.window);
                if !pane && !tab.is_some_and(|t| t.active && t.window == self.window) {
                    return Err("This function must be called during a user gesture".into());
                }
                if self.asking.as_ref().is_some_and(|a| self.asked.contains_key(&a.0)) {
                    return Err("the user is being asked already".into());
                }
                let n = self.ask(&e.id, Some(from), Vec::new(), false)?;
                self.asking = Some((n, all.clone()));
                self.orders.push_back(Order::Ask { page: top(from.0), extension: e.id.clone(), wants: all, ask: n });
                Ok(Came::Later)
            }
            "permissions.remove" => {
                if self.private {
                    return Err("the rights of extensions are not changed in a private window".into());
                }
                if all.iter().any(|r| has(r) && !e.granted.contains(r)) {
                    return Err("You cannot remove required permissions.".into());
                }
                let left: Vec<String> = e.granted.iter().filter(|g| !all.contains(g)).cloned().collect();
                let changes = left.len() < e.granted.len();
                if changes {
                    self.regive(&e.id, &left, now);
                    self.orders.push_back(Order::Give(e.id.clone(), left));
                }
                Ok(Came::Now(Json::Bool(changes)))
            }
            _ => Err(format!("{name} is not there")),
        }
    }

    /// From now on an extension has these rights besides those of its manifest.
    fn regive(&mut self, id: &str, all: &[String], now: Instant) {
        let Some(at) = self.extensions.iter().position(|e| e.id == id) else { return };
        let Some(old) = self.extensions.get(at).cloned() else { return };
        let mut new = (*old).clone();
        new.set_granted(all);
        let new = Arc::new(new);
        if let Some(place) = self.extensions.get_mut(at) {
            *place = new.clone();
        }
        self.tell_rights(&old, &new, now);
        self.tell_rules(&new);
    }

    /// Tells an extension how its rights have changed.
    pub(super) fn tell_rights(&mut self, old: &Extension, new: &Extension, now: Instant) {
        // A permission can be withdrawn while the extension is running.
        if let Some(s) = self.states.get_mut(&new.id) {
            if !new.has("activeTab") {
                s.lent.clear();
            }
            if !new.has("contextMenus") {
                s.entries.clear();
            }
            if !new.has("alarms") {
                s.alarms.clear();
            }
            if !new.has("notifications") {
                s.notices.clear();
            }
            if !new.has("sidePanel") {
                s.panels = Panels::default();
                self.orders.extend(self.panes.iter().filter(|p| p.extension == new.id && p.is_beside).map(|p| Order::Dismiss(p.page)));
            }
        }
        if old.has("offscreen") && !new.has("offscreen") {
            self.end_beside(&new.id, "the permission was removed");
        }
        let more = |a: &Extension, b: &Extension| a.granted.iter().filter(|g| !b.granted.contains(g)).cloned().collect::<Vec<_>>();
        for (name, change) in [("permissions.onAdded", more(new, old)), ("permissions.onRemoved", more(old, new))] {
            if !change.is_empty() {
                self.tell(new, name, vec![told(&change)], false, now);
            }
        }
    }

    /// What the user has said to an [`Order::Ask`]. If it was yes, the rights are given before.
    pub fn answered(&mut self, ask: u64, yes: bool) {
        if self.asking.take_if(|a| a.0 == ask).is_none() {
            return;
        }
        let Some(asked) = self.asked.remove(&ask) else { return };
        if let Some(from) = asked.from {
            self.reply(&asked.extension, from, Ok(Json::Bool(yes)));
        }
    }
}
