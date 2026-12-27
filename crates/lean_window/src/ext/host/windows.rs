//! Windows, tabs and documents as extensions see them.
//!
//! A window that an extension opens is a tab here. It is told that this is a window of its own, which
//! it can bring to the front and close. A window of the user it can only look at.

use super::*;

/// The numbers of such windows begin here; the rest is that of the tab.
const POPUPS: f64 = 1e9;

impl Host {
    pub(super) fn window_number(&self, tab: &Tab) -> f64 {
        if self.popups.contains(&tab.id) { POPUPS + tab.id as f64 } else { tab.window as f64 }
    }

    /// The one that an extension means; that of the page that asks, or the one used last, if it
    /// says -2 or nothing.
    pub(super) fn meant_window(&self, of: Option<&Json>, tab: Option<&Tab>) -> f64 {
        of.and_then(Json::number).filter(|n| *n >= 0.0).unwrap_or_else(|| tab.map_or(self.window as f64, |t| self.window_number(t)))
    }

    /// A popup is in front, over the page that the user was at.
    fn popup_in_front(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.active && t.window == self.window && self.popups.contains(&t.id))
    }

    fn told_window(&self, e: &Extension, id: f64, with_tabs: bool) -> Option<Json> {
        let tabs: Vec<&Tab> = self.tabs.iter().filter(|t| self.window_number(t) == id).collect();
        let first = tabs.first()?;
        let above = self.popup_in_front().map(|t| self.window_number(t));
        let focused = above.map_or(first.window == self.window, |a| a == id);
        let mut all = vec![
            ("id", Json::Number(id)),
            ("focused", Json::Bool(focused)),
            ("type", text(if id >= POPUPS { "popup" } else { "normal" })),
            ("state", text("normal")),
            ("incognito", Json::Bool(self.private)),
            ("alwaysOnTop", Json::Bool(false)),
        ];
        if with_tabs {
            all.push(("tabs", Json::List(tabs.iter().map(|t| self.tab_for(e, t)).collect())));
        }
        Some(object(all))
    }

    fn window_numbers(&self) -> Vec<f64> {
        let mut all: Vec<f64> = self.tabs.iter().map(|t| self.window_number(t)).collect();
        all.sort_by(f64::total_cmp);
        all.dedup();
        all
    }

    pub(super) fn windows(&mut self, e: &Extension, from: (PageId, f64), tab: Option<&Tab>, name: &str, args: &[Json]) -> Called {
        let last = |i: usize| args.get(i).cloned().unwrap_or(Json::Null);
        let with_tabs = |info: &Json| info.get("populate").is_some_and(Json::is_true);
        let lost = |id: f64| format!("No window with id: {id}.");
        match name {
            "windows.getAll" => {
                let info = last(0);
                let kinds = info.texts("windowTypes");
                let is_meant = |id: &f64| kinds.is_empty() || kinds.iter().any(|k| k == if *id >= POPUPS { "popup" } else { "normal" });
                let all = self.window_numbers().into_iter().filter(is_meant).filter_map(|id| self.told_window(e, id, with_tabs(&info)));
                Ok(Came::Now(Json::List(all.collect())))
            }
            "windows.get" => {
                let id = self.meant_window(args.first(), tab);
                self.told_window(e, id, with_tabs(&last(1))).map(Came::Now).ok_or_else(|| lost(id))
            }
            "windows.getCurrent" | "windows.getLastFocused" => {
                let id = self.meant_window(None, tab.filter(|_| name == "windows.getCurrent"));
                self.told_window(e, id, with_tabs(&last(0))).map(Came::Now).ok_or_else(|| lost(id))
            }
            "windows.create" => {
                let info = last(0);
                let url = info.get("url").and_then(|u| u.text().map(str::to_owned).or_else(|| info.texts("url").into_iter().next()));
                let url = url.map_or_else(|| Ok("about:newtab".to_owned()), |u| self.way(e, &u))?;
                if info.get("tabId").is_some() {
                    return Err("a tab cannot be moved to another window here".into());
                }
                if self.orders.len() > MOST {
                    return Err("too many windows at once".into());
                }
                let ask = self.ask(&e.id, Some(from), Vec::new(), false)?;
                self.making.insert(ask);
                self.orders.push_back(Order::Open { url, front: info.get("focused").is_none_or(Json::is_true), ask });
                Ok(Came::Later)
            }
            "windows.update" => {
                let id = self.meant_window(args.first(), tab);
                let told = self.told_window(e, id, false).ok_or_else(|| lost(id))?;
                let own = self.tabs.iter().find(|t| id >= POPUPS && self.window_number(t) == id);
                if let Some(own) = own.filter(|_| last(1).get("focused").is_some_and(Json::is_true)) {
                    self.orders.push_back(Order::Front(own.id));
                }
                Ok(Came::Now(told))
            }
            "windows.remove" => {
                let id = self.meant_window(args.first(), tab);
                let own = self.tabs.iter().find(|t| self.window_number(t) == id).ok_or_else(|| lost(id))?.id;
                if id < POPUPS {
                    return Err("an extension closes only windows that it has opened".into());
                }
                self.orders.push_back(Order::Close(own));
                Ok(Came::Now(Json::Null))
            }
            _ => Err(format!("{name} is not there")),
        }
    }

    /// The window that was asked for is there as this tab, or not. Returns what to say of it.
    pub(super) fn window_opened(&mut self, e: &Extension, tab: Option<u64>, now: Instant) -> Option<Json> {
        let tab = tab?;
        self.popups.insert(tab);
        let told = self.told_window(e, POPUPS + tab as f64, true)?;
        let plain = self.told_window(e, POPUPS + tab as f64, false)?;
        self.tell(e, "windows.onCreated", vec![plain], false, now);
        Some(told)
    }

    /// Tells of windows that have come and gone since these were there.
    pub(super) fn tell_windows(&mut self, before: &[f64], now: Instant) {
        let after = self.window_numbers();
        for id in before.iter().filter(|b| !after.contains(b)) {
            self.tell_tabs("windows.onRemoved", now, |_, _| Some(vec![Json::Number(*id)]));
        }
        for id in after.iter().filter(|a| **a < POPUPS && !before.contains(a)) {
            self.tell_tabs("windows.onCreated", now, |h, e| h.told_window(e, *id, false).map(|w| vec![w]));
        }
        self.popups.retain(|p| self.tabs.iter().any(|t| t.id == *p));
        let focus = self.popup_in_front().map_or(self.window as f64, |t| self.window_number(t));
        if self.focus.replace(focus).is_some_and(|f| f != focus) {
            self.tell_tabs("windows.onFocusChanged", now, |_, _| Some(vec![Json::Number(focus)]));
        }
    }

    /// Called before the tabs change.
    pub(super) fn windows_before(&self) -> Vec<f64> {
        self.window_numbers()
    }

    /// `runtime.getContexts`: the documents of an extension.
    pub(super) fn contexts(&self, e: &Extension, info: &Json) -> Json {
        let name_of = |url: &str| file_name(url.strip_prefix(&e.address("")).unwrap_or_default());
        let mut all: Vec<(&str, String, Option<&Tab>, u32)> = Vec::new();
        if let Some(s) = self.states.get(&e.id) {
            if matches!(s.back, Back::Starting(..) | Back::Awake(..)) {
                all.push(("BACKGROUND", e.address(BACKGROUND), None, 0));
            }
            all.extend(s.beside.address().map(|url| ("OFFSCREEN_DOCUMENT", url.to_owned(), None, 0)));
        }
        for t in self.tabs.iter().filter(|t| owner(&t.url) == Some(&e.id)) {
            let name = name_of(&t.url);
            let is = |page: &Option<String>| page.is_some() && *page == name;
            let kind = if self.popups.contains(&t.id) {
                "TAB"
            } else if is(&self.panel_of(e)) {
                "SIDE_PANEL"
            } else if is(&self.popup_of(e)) {
                "POPUP"
            } else {
                "TAB"
            };
            all.push((kind, t.url.clone(), Some(t), 0));
        }
        for (document, f) in self.frames.iter().filter(|(_, f)| owner(&f.url) == Some(&e.id)) {
            all.push(("TAB", f.url.clone(), self.tabs.iter().find(|t| t.pages.contains(&top(*document))), frame_of(*document)));
        }
        let texts = |name: &str| info.get(name).map(|_| info.texts(name));
        let (kinds, urls) = (texts("contextTypes"), texts("documentUrls"));
        let tabs = info.get("tabIds").map(Json::items);
        let told = all.into_iter().filter_map(|(kind, url, tab, frame)| {
            let id = tab.map_or(-1.0, |t| t.id as f64);
            let meant = kinds.as_ref().is_none_or(|k| k.iter().any(|k| k == kind)) && urls.as_ref().is_none_or(|u| u.contains(&url)) && tabs.is_none_or(|t| t.contains(&Json::Number(id)));
            meant.then(|| {
                object(vec![
                    ("contextId", Json::Text(format!("{kind}-{id}-{frame}"))),
                    ("contextType", text(kind)),
                    ("documentUrl", text(&url)),
                    ("documentOrigin", text(e.address("").trim_end_matches('/'))),
                    ("tabId", Json::Number(id)),
                    ("windowId", Json::Number(tab.map_or(-1.0, |t| self.window_number(t)))),
                    ("frameId", Json::Number(if tab.is_some() { f64::from(frame) } else { -1.0 })),
                    ("incognito", Json::Bool(self.private)),
                ])
            })
        });
        Json::List(told.collect())
    }

    /// The page of the button, as it is now.
    pub(super) fn popup_of(&self, e: &Extension) -> Option<String> {
        self.states.get(&e.id).and_then(|s| s.popup.clone()).or_else(|| e.manifest.popup.clone()).filter(|p| !p.is_empty())
    }

    fn panel_of(&self, e: &Extension) -> Option<String> {
        self.states.get(&e.id).and_then(|s| s.panel.clone()).or_else(|| e.manifest.panel.clone())
    }

    /// `sidePanel`: there is no place beside the page yet, so it opens as a tab.
    pub(super) fn panel(&mut self, e: &Extension, name: &str, info: &Json) -> Called {
        match name {
            "sidePanel.setOptions" => {
                if let Some(path) = info.get("path").and_then(Json::text) {
                    let path = file_name(path).ok_or("this is no file of the extension")?;
                    if let Some(s) = self.states.get_mut(&e.id) {
                        s.panel = Some(path);
                    }
                }
                Ok(Came::Now(Json::Null))
            }
            "sidePanel.getOptions" => {
                let path = self.panel_of(e);
                let mut all = vec![("enabled", Json::Bool(path.is_some()))];
                all.extend(path.map(|p| ("path", Json::Text(p))));
                Ok(Came::Now(object(all)))
            }
            "sidePanel.open" => {
                let url = e.address(&self.panel_of(e).ok_or("there is no page for the side panel")?);
                let same = |t: &&Tab| t.url.split(['?', '#']).next() == Some(url.as_str()) && !self.popups.contains(&t.id);
                let order = match self.tabs.iter().find(same) {
                    Some(t) => Order::Front(t.id),
                    None => Order::Open { url, front: true, ask: 0 },
                };
                self.orders.push_back(order);
                Ok(Came::Now(Json::Null))
            }
            _ => Err(format!("{name} is not there")),
        }
    }
}
