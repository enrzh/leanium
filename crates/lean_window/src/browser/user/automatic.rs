//! Single-control submissions from the settings document. Debounce in the window:
//! a background or closing document cannot be relied on to run a final JS timer.

use super::{Browser, Duration, Instant, Navigation, Url, FORM};
use crate::page::PageId;

pub(super) struct Draft {
    page: PageId,
    key: String,
    value: String,
    due: Instant,
}

fn valid(key: &str, value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if value.encode_utf16().count() > 4096 || value.contains(char::is_whitespace) || value.contains(char::is_control) {
        return false;
    }
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    let web = web_address(&url, value);
    match key {
        "search" => web && value.contains("%s"),
        "start-page" => web || (url.scheme() == "about" && !url.path().is_empty()),
        _ => false,
    }
}

fn web_address(url: &Url, value: &str) -> bool {
    matches!(url.scheme(), "http" | "https")
        && value.split_once(':').is_some_and(|(_, rest)| rest.starts_with("//"))
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
}

impl Browser {
    pub(in crate::browser) fn setting_due(&self) -> Option<Instant> {
        self.user.draft.as_ref().map(|d| d.due)
    }

    pub(in crate::browser) fn finish_tab_setting(&mut self, index: usize) {
        let page = self.tabs.get(index).and_then(|t| t.shown.as_ref()).map(|s| s.page.id);
        if self.user.draft.as_ref().is_some_and(|d| Some(d.page) == page) {
            self.finish_setting();
        }
    }

    pub(in crate::browser) fn finish_setting(&mut self) {
        if let Some(draft) = self.user.draft.take() {
            self.set(&draft.key, &draft.value);
        }
    }

    /// Handle only the editor and its inert parent form. Expired edits must not
    /// turn into network loads. The caller has already checked the shown document.
    pub(super) fn handle_setting_edit(
        &mut self,
        index: usize,
        page: PageId,
        to: &Navigation,
        form: bool,
        now: Instant,
    ) -> bool {
        let Some(path) = to.url.strip_prefix(FORM).and_then(|s| s.split('?').next()) else {
            return false;
        };
        match path {
            "ignore" => true,
            "edit" => {
                if form && to.touched.is_some() {
                    let leaving =
                        index != self.active || !self.in_front || self.focused || self.tabs.get(index).is_some_and(|t| t.loading.is_some());
                    self.automatic_setting(page, &to.url, leaving, now);
                }
                true
            }
            _ => false,
        }
    }

    fn automatic_setting(&mut self, page: PageId, target: &str, leaving: bool, now: Instant) {
        let Ok(url) = Url::parse(target) else { return };
        let mut pairs = url.query_pairs();
        let Some((key, value)) = pairs.next() else {
            return;
        };
        if pairs.next().is_some() {
            return;
        }
        let (key, value) = (key.as_ref(), value.trim());
        match key {
            "cancel" | "flush" => {
                if self
                    .user
                    .draft
                    .as_ref()
                    .is_some_and(|d| d.page == page && d.key == value)
                {
                    if key == "flush" {
                        self.finish_setting();
                    } else {
                        self.user.draft = None;
                    }
                }
            }
            "search" | "start-page" => self.edit_setting(page, key, value, leaving, now),
            "blocker" | "filter-list-0" | "filter-list-1" | "filter-list-2" | "filter-list-3" => {
                self.change_filters(key, value);
            }
            "updates" => {
                self.change_updates(key, value);
            }
            "suggestions" | "restore-tabs" | "bookmark-bar" | "offers" | "page-processes" | "webgl"
            | "default-zoom" | "user-agent" => {
                self.set(key, value);
            }
            _ => {}
        }
    }

    fn edit_setting(&mut self, page: PageId, key: &str, value: &str, leaving: bool, now: Instant) {
        if self.user.draft.as_ref().is_some_and(|d| d.page != page || d.key != key) {
            self.finish_setting();
        }
        self.user.draft = None;
        if !valid(key, value) {
            self.tell("Invalid address".into());
        } else {
            self.user.draft = Some(Draft {
                page,
                key: key.into(),
                value: value.into(),
                due: now + Duration::from_millis(350),
            });
            if leaving {
                self.finish_setting();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_validate_text_before_it_can_reach_the_profile() {
        for value in ["", "https://example.test/search?q=%s", "http://localhost:9000/?q=%s"] {
            assert!(valid("search", value));
        }
        for value in [
            "https://",
            "not a url",
            "javascript:void(0)",
            "https://a.test/\nwebgl",
            "about:",
        ] {
            assert!(!valid("start-page", value));
        }
        for value in [
            "https://example.test/",
            "about:search?q=%s",
            "https://a.test/%s\nwebgl on",
        ] {
            assert!(!valid("search", value));
        }
        assert!(valid("start-page", "about:newtab"));
        assert!(!valid(
            "start-page",
            &format!("https://example.test/{}", "x".repeat(4096))
        ));
    }

    #[test]
    fn settings_only_the_latest_draft_can_be_flushed_by_its_page() {
        let mut b = Browser::new(Default::default(), (600, 400), 1.0, std::sync::Arc::new(|| {}));
        let now = Instant::now();
        let send = |b: &mut Browser, page, pair, at| {
            b.automatic_setting(page, &format!("{}edit?{pair}", crate::settings::FORM), false, at);
        };
        send(&mut b, 1, "start-page=about:blank", now);
        let later = now + Duration::from_millis(200);
        send(&mut b, 1, "start-page=about:newtab", later);
        assert_eq!(b.setting_due(), Some(later + Duration::from_millis(350)));
        send(&mut b, 2, "flush=start-page", later);
        assert_eq!(b.start_page(), None);
        send(&mut b, 1, "flush=start-page", later);
        assert_eq!(b.start_page().as_deref(), Some("about:newtab"));
        assert_eq!(b.setting_due(), None);
        send(&mut b, 1, "start-page=bad", later);
        send(&mut b, 1, "start-page=about:blank&restore-tabs=on", later);
        b.finish_setting();
        assert_eq!(b.start_page().as_deref(), Some("about:newtab"));
        assert!(!b.home_store().settings.restore_tabs);
        b.home_store()
            .settings
            .translation_rules
            .insert("language:de".into(), true);
        send(&mut b, 1, "forget-translations=yes", later);
        assert_eq!(b.home_store().settings.translation_rules.len(), 1);
    }
}
