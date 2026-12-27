//! Notifications (`chrome.notifications`): what an extension wants the user to read, and what he
//! does with it.

use super::*;

const MOST_TEXT: usize = 1000;
/// Most of one extension at once. The oldest goes for a new one.
const MOST: usize = 10;
/// Buttons on one, and letters on a button.
const BUTTONS: usize = 2;
const LABEL: usize = 60;

/// One of them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    /// Whose it is, and what that is called.
    pub extension: String,
    pub name: String,
    /// What the extension calls it.
    pub id: String,
    pub title: String,
    pub body: String,
    pub buttons: Vec<String>,
    /// It does not go by itself.
    pub stays: bool,
}

/// What has become of one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Said {
    /// The user has clicked it, or this button on it.
    Clicked,
    Button(usize),
    /// He has closed it.
    Closed,
    /// Nobody has looked at it.
    Gone,
}

impl Notice {
    /// Takes what is there of a description.
    fn read(&mut self, info: &Json) {
        let of = |name: &str| info.get(name).and_then(Json::text).map(|t| t.chars().take(MOST_TEXT).collect::<String>());
        self.title = of("title").unwrap_or_else(|| std::mem::take(&mut self.title));
        self.body = of("message").unwrap_or_else(|| std::mem::take(&mut self.body));
        if let Some(all) = info.get("buttons") {
            let label = |b: &Json| Some(b.get("title")?.text()?.chars().take(LABEL).collect());
            self.buttons = all.items().iter().take(BUTTONS).filter_map(label).collect();
        }
        if let Some(stays) = info.get("requireInteraction") {
            self.stays = stays.is_true();
        }
    }
}

impl Host {
    pub(super) fn notices(&mut self, e: &Extension, name: &str, first: &Json, second: &Json, now: Instant) -> Called {
        let Some(all) = self.states.get_mut(&e.id).map(|s| &mut s.notices) else { return Err("the extension is off".into()) };
        match name {
            "notifications.create" => {
                // The name may be left out.
                let (id, info) = if first.text().is_some() { (first.text(), second) } else { (None, first) };
                self.last += 1;
                let id = id.filter(|i| !i.is_empty() && i.len() <= 500).map_or_else(|| self.last.to_string(), str::to_owned);
                let mut notice = Notice { extension: e.id.clone(), name: e.manifest.name.clone(), id: id.clone(), ..Notice::default() };
                notice.read(info);
                if notice.title.is_empty() && notice.body.is_empty() {
                    return Err("Some of the required properties are missing: type, iconUrl, title and message.".into());
                }
                all.retain(|n| n.id != id);
                if all.len() >= MOST {
                    all.remove(0);
                }
                all.push(notice.clone());
                self.orders.push_back(Order::Notice(notice));
                Ok(Came::Now(Json::Text(id)))
            }
            "notifications.update" => {
                let notice = all.iter_mut().find(|n| Some(n.id.as_str()) == first.text());
                let Some(notice) = notice else { return Ok(Came::Now(Json::Bool(false))) };
                notice.read(second);
                self.orders.push_back(Order::Notice(notice.clone()));
                Ok(Came::Now(Json::Bool(true)))
            }
            "notifications.clear" => {
                let id = first.text().unwrap_or_default();
                let there = all.iter().any(|n| n.id == id);
                self.notice_said(&e.id, id, Said::Gone, now);
                Ok(Came::Now(Json::Bool(there)))
            }
            "notifications.getAll" => Ok(Came::Now(Json::Object(all.iter().map(|n| (n.id.clone(), Json::Bool(true))).collect()))),
            "notifications.getPermissionLevel" => Ok(Came::Now(text("granted"))),
            _ => Err(format!("{name} is not there")),
        }
    }

    /// Whether the extension still wants it to be seen.
    pub fn has_notice(&self, extension: &str, id: &str) -> bool {
        self.states.get(extension).is_some_and(|s| s.notices.iter().any(|n| n.id == id))
    }

    /// It is over. The extension is told how.
    pub fn notice_said(&mut self, extension: &str, id: &str, said: Said, now: Instant) {
        if !self.has_notice(extension, id) {
            return;
        }
        if let Some(s) = self.states.get_mut(extension) {
            s.notices.retain(|n| n.id != id);
        }
        let Some(e) = self.extensions.iter().find(|e| e.id == extension && e.has("notifications")).cloned() else { return };
        match said {
            Said::Clicked => self.tell(&e, "notifications.onClicked", vec![text(id)], false, now),
            Said::Button(i) => self.tell(&e, "notifications.onButtonClicked", vec![text(id), Json::Number(i as f64)], false, now),
            Said::Closed | Said::Gone => {}
        }
        self.tell(&e, "notifications.onClosed", vec![text(id), Json::Bool(said != Said::Gone)], false, now);
    }
}
