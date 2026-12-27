//! `tabs.captureVisibleTab`: a picture of the page in front, for an extension that the user has just
//! used there or that has the right for its site.

use super::*;

/// The least time between two of them, as in Chrome.
const BETWEEN: Duration = Duration::from_millis(500);
/// Longest picture as an address, and how much of it a page gets at once.
const MOST_SNAP: usize = 32 << 20;
const PART: usize = 512 << 10;

/// A picture that is to be made.
#[derive(Clone, Debug, PartialEq)]
pub struct Snap {
    /// The window, the tab that is in front there, and the address of its page: another one must
    /// not be seen.
    pub window: u64,
    /// See above.
    pub tab: u64,
    /// See above.
    pub url: String,
    /// How good a JPEG file is, or `None` for PNG.
    pub quality: Option<u8>,
    /// For [`Host::captured`].
    pub ask: u64,
}

impl Host {
    /// Whether it may have a picture of this tab. All tabs here are private, or none is: private
    /// windows have a host of their own.
    fn may_capture(&self, e: &Extension, tab: &Tab) -> bool {
        match owner(&tab.url) {
            Some(id) => id == e.id,
            None => e.is_let_to(&tab.url) && (e.may_see(&tab.url) || self.is_lent(e, tab)),
        }
    }

    pub(super) fn capture(&mut self, e: &Extension, from: (PageId, f64), tab: Option<&Tab>, args: &[Json], now: Instant) -> Called {
        let options = args.iter().find(|a| matches!(a, Json::Object(_)));
        let window = self.meant_window(args.first(), tab);
        let front = self.tabs.iter().find(|t| self.window_number(t) == window && self.is_front(t)).cloned();
        let front = front.ok_or_else(|| format!("No window with id: {window}."))?;
        if !self.may_capture(e, &front) {
            return Err("Either the '<all_urls>' or 'activeTab' permission is required.".into());
        }
        let quality = match options.and_then(|o| o.get("format")).and_then(Json::text) {
            Some("png") => None,
            Some("jpeg") | None => Some(options.and_then(|o| o.get("quality")).and_then(Json::number).map_or(92, |q| q.clamp(1.0, 100.0) as u8)),
            Some(_) => return Err("there is no such format".into()),
        };
        let last = self.states.get(&e.id).and_then(|s| s.snapped);
        if last.is_some_and(|at| now.saturating_duration_since(at) < BETWEEN) {
            return Err("This request exceeds the MAX_CAPTURE_VISIBLE_TAB_CALLS_PER_SECOND quota.".into());
        }
        let ask = self.ask(&e.id, Some(from), Vec::new(), false)?;
        if let Some(s) = self.states.get_mut(&e.id) {
            s.snapped = Some(now);
        }
        self.orders.push_back(Order::Capture(Snap { window: front.window, tab: front.id, url: front.url, quality, ask }));
        Ok(Came::Later)
    }

    /// The picture is there, as a `data:` address, or cannot be made.
    pub fn captured(&mut self, ask: u64, picture: Option<String>) {
        let Some(asked) = self.asked.remove(&ask) else { return };
        let Some(from) = asked.from else { return };
        let Some(picture) = picture.filter(|p| p.is_ascii() && p.len() <= MOST_SNAP) else {
            return self.reply(&asked.extension, from, Err("Failed to capture tab: the page is not in sight".into()));
        };
        // One message has not so much room.
        let mut rest = picture.as_str();
        while rest.len() > PART {
            let (part, more) = rest.split_at(PART);
            let words = object(vec![("do", text("part")), ("x", text(&asked.extension)), ("n", Json::Number(from.1)), ("value", text(part))]);
            self.send(from.0, words.write());
            rest = more;
        }
        self.reply(&asked.extension, from, Ok(text(rest)));
    }
}
