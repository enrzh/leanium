//! The buttons of extensions in the bar, and their pages that are in no tab: the popup below such a
//! button, and the page beside the tabs, `sidePanel`.

use super::*;
use crate::ext::manifest::translate;

/// Most tabs that have a page of their own beside them.
const MOST_PANELS: usize = 200;

/// A page of an extension that a window shows in no tab.
#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    /// Its window.
    pub window: u64,
    /// The number of the page.
    pub page: PageId,
    /// Whose it is.
    pub extension: String,
    /// Its address.
    pub url: String,
    /// It is beside the tabs, and not below a button.
    pub is_beside: bool,
}

/// The button of an extension.
#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    /// Whose it is.
    pub extension: String,
    /// What it says.
    pub title: String,
    /// A few letters on it.
    pub badge: String,
    /// The file with its picture.
    pub icon: Option<String>,
    /// It opens a page.
    pub opens: bool,
}

/// What an extension has said of the page beside the tabs.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Panels {
    /// The page, if script has chosen another one.
    path: Option<String>,
    /// There is none for now.
    off: bool,
    /// The same for single tabs.
    tabs: Vec<(u64, Option<String>, bool)>,
    /// It opens with the button.
    by_button: bool,
}

/// The file for a picture of 32 pixels, of a name or of names by their size.
pub(crate) fn picture_of(icon: &Json) -> Option<String> {
    let name = match icon {
        Json::Text(name) => name,
        _ => {
            let sizes = icon.members().iter().filter_map(|(size, name)| Some((size.parse::<u32>().ok()?, name.text()?)));
            // The smallest one that is large enough, or else the largest.
            sizes.min_by_key(|(size, _)| if *size >= 32 { *size } else { u32::MAX - *size })?.1
        }
    };
    file_name(name)
}

impl Host {
    /// These pages of extensions are in no tab of a window. What is not there any more is gone.
    pub fn set_panes(&mut self, window: u64, panes: Vec<Pane>) {
        let gone: Vec<PageId> = self.panes.iter().filter(|p| p.window == window && !panes.iter().any(|n| n.page == p.page)).map(|p| p.page).collect();
        self.panes.retain(|p| p.window != window);
        self.panes.extend(panes);
        gone.into_iter().for_each(|p| self.gone(p));
    }

    pub(super) fn pane(&self, page: PageId) -> Option<&Pane> {
        self.panes.iter().find(|p| p.page == top(page))
    }

    /// The buttons of the extensions that have one, in the order in which they were added.
    pub fn buttons(&self) -> Vec<Button> {
        self.buttons_in(self.window)
    }

    /// The same for a window, where the tab in front may have a text of its own on them.
    pub fn buttons_in(&self, window: u64) -> Vec<Button> {
        let tab = self.seen_in(window);
        let of = |e: &Arc<Extension>| {
            let action = e.manifest.whole.get("action")?;
            let s = self.states.get(&e.id)?;
            let icon = s.icon.clone().or_else(|| picture_of(action.get("default_icon")?)).or_else(|| picture_of(e.manifest.whole.get("icons")?));
            Some(Button {
                extension: e.id.clone(),
                title: self.title_of(e, tab),
                badge: self.badge_of(&e.id, tab).trim().to_owned(),
                icon,
                opens: self.popup_of(e).is_some() || s.panels.by_button,
            })
        };
        self.extensions.iter().filter_map(of).collect()
    }

    /// The tab that the user sees in a window, also if it has a page of an extension.
    pub(super) fn seen_in(&self, window: u64) -> Option<f64> {
        self.tabs.iter().find(|t| t.window == window && t.active).map(|t| t.id as f64)
    }

    /// What is on the button: for this tab, if script has said something for it, or for all.
    pub(super) fn badge_of(&self, id: &str, tab: Option<f64>) -> String {
        let Some(s) = self.states.get(id) else { return String::new() };
        let own = s.of_tabs.iter().find(|t| Some(t.0 as f64) == tab).and_then(|t| t.2.clone());
        own.unwrap_or_else(|| s.badge.clone())
    }

    /// The same for what it says.
    pub(super) fn title_of(&self, e: &Extension, tab: Option<f64>) -> String {
        let s = self.states.get(&e.id);
        let of_tab = s.and_then(|s| s.of_tabs.iter().find(|t| Some(t.0 as f64) == tab)?.3.clone());
        let first = || e.manifest.whole.get("action")?.get("default_title").and_then(Json::text).map(|t| translate(t, &e.messages)).filter(|t| !t.trim().is_empty());
        let title = of_tab.or_else(|| s?.title.clone()).or_else(first).unwrap_or_else(|| e.manifest.name.clone());
        title.chars().filter(|c| !c.is_control()).take(100).collect()
    }

    /// The page beside a tab, or beside those that have none of their own.
    pub(super) fn panel_of(&self, e: &Extension, tab: Option<u64>) -> Option<String> {
        let panels = &self.states.get(&e.id)?.panels;
        let all = panels.path.clone().or_else(|| e.manifest.panel.clone());
        match panels.tabs.iter().find(|t| Some(t.0) == tab) {
            Some((_, path, on)) => path.clone().or(all).filter(|_| *on),
            None => all.filter(|_| !panels.off),
        }
    }

    /// Opens it in a window. With a tab that has a page of its own it is for that one only.
    fn open_panel(&mut self, e: &Extension, window: u64, tab: Option<u64>) -> Result<(), String> {
        let url = e.address(&self.panel_of(e, tab).ok_or("there is no page for the side panel")?);
        let of_tab = tab.filter(|t| self.states.get(&e.id).is_some_and(|s| s.panels.tabs.iter().any(|p| p.0 == *t)));
        self.orders.push_back(Order::Panel { extension: e.id.clone(), url, window, tab: of_tab });
        Ok(())
    }

    /// The user has clicked the button of an extension that has no popup. True if that is for the
    /// page beside the tabs, which comes, or goes if it is there.
    pub(super) fn button_for_panel(&mut self, e: &Extension, tab: &Tab) -> bool {
        if !self.states.get(&e.id).is_some_and(|s| s.panels.by_button) || self.panel_of(e, Some(tab.id)).is_none() {
            return false;
        }
        let there = self.panes.iter().find(|p| p.window == tab.window && p.is_beside && p.extension == e.id).map(|p| p.page);
        match there {
            Some(page) => self.orders.push_back(Order::Dismiss(page)),
            None => return self.open_panel(e, tab.window, Some(tab.id)).is_ok(),
        }
        true
    }

    /// `sidePanel`.
    pub(super) fn panel(&mut self, e: &Extension, from: PageId, tab: Option<&Tab>, name: &str, info: &Json) -> Called {
        let id = info.get("tabId").and_then(Json::number);
        let meant = id.map(|id| self.tabs.iter().find(|t| t.id as f64 == id).cloned().ok_or_else(|| format!("No tab with id: {id}")));
        let meant = meant.transpose()?;
        match name {
            "sidePanel.setOptions" => {
                let path = match info.get("path").and_then(Json::text) {
                    Some(path) => Some(file_name(path.strip_prefix(&e.address("")).unwrap_or(path)).ok_or("this is no file of the extension")?),
                    None => None,
                };
                let on = info.get("enabled").map(Json::is_true);
                let there: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
                let Some(s) = self.states.get_mut(&e.id) else { return Ok(Came::Now(Json::Null)) };
                let panels = &mut s.panels;
                panels.tabs.retain(|t| there.contains(&t.0));
                let is_full = panels.tabs.len() >= MOST_PANELS;
                match &meant {
                    Some(t) => match panels.tabs.iter_mut().find(|p| p.0 == t.id) {
                        Some(own) => (own.1, own.2) = (path.or(own.1.take()), on.unwrap_or(own.2)),
                        None if is_full => return Err("there are too many pages beside tabs".into()),
                        None => panels.tabs.push((t.id, path, on.unwrap_or(true))),
                    },
                    None => {
                        panels.path = path.or(panels.path.take());
                        panels.off = on.map_or(panels.off, |on| !on);
                    }
                }
                // What is not to be there any more goes, and another page comes in its place.
                for p in self.panes.iter().filter(|p| p.is_beside && p.extension == e.id).cloned().collect::<Vec<_>>() {
                    let front = self.tabs.iter().find(|t| t.window == p.window && t.active).map(|t| t.id);
                    match self.panel_of(e, front) {
                        None => self.orders.push_back(Order::Dismiss(p.page)),
                        Some(now) if p.url.split(['?', '#']).next() != Some(e.address(&now).as_str()) => self.open_panel(e, p.window, front)?,
                        Some(_) => {}
                    }
                }
                Ok(Came::Now(Json::Null))
            }
            "sidePanel.getOptions" => {
                let path = self.panel_of(e, meant.map(|t| t.id));
                let mut all = vec![("enabled", Json::Bool(path.is_some()))];
                all.extend(path.map(|p| ("path", Json::Text(p))));
                Ok(Came::Now(object(all)))
            }
            "sidePanel.setPanelBehavior" => {
                if let (Some(s), Some(on)) = (self.states.get_mut(&e.id), info.get("openPanelOnActionClick")) {
                    s.panels.by_button = on.is_true();
                }
                Ok(Came::Now(Json::Null))
            }
            "sidePanel.getPanelBehavior" => {
                let on = self.states.get(&e.id).is_some_and(|s| s.panels.by_button);
                Ok(Came::Now(object(vec![("openPanelOnActionClick", Json::Bool(on))])))
            }
            "sidePanel.open" => {
                let asked = info.get("windowId").and_then(Json::number).and_then(|id| self.tabs.iter().find(|t| self.window_number(t) == id)).map(|t| t.window);
                let own = tab.map(|t| t.window).or_else(|| self.pane(from).map(|p| p.window));
                let window = meant.as_ref().map(|t| t.window).or(asked).or(own).unwrap_or(self.window);
                self.open_panel(e, window, meant.map(|t| t.id))?;
                Ok(Came::Now(Json::Null))
            }
            _ => Err(format!("{name} is not there")),
        }
    }
}
