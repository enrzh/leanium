//! Only a choice in the window or a saved rule can start translation.
//! All outstanding work belongs to one Live page and is dropped with it.
mod helper;
use super::{Browser, Waker};
use crate::{page::PageHandle, settings::Store, ui};
use lean_shell::session::translation::Batch;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Action {
    Selection(String),
    Start,
    Original,
    Dismiss,
    Rule(bool, bool),
}

pub(super) fn available() -> bool {
    helper::available()
}

const BUSY_MESSAGE: &str = "Translator busy. Try again.";

enum Reply {
    Detected(String),
    Text(Batch, Vec<String>),
    Selection(String),
    Empty,
    Error(&'static str),
}

#[derive(Default)]
pub(super) struct State {
    source: String,
    active: bool,
    hidden: bool,
    error: Option<&'static str>,
    pending: Option<Receiver<Reply>>,
    selection: Option<Receiver<Reply>>,
    layout: Option<u64>,
    after: Option<Instant>,
}

fn base(tag: &str) -> &str {
    tag.split(['-', '_']).next().unwrap_or("")
}
fn known(tag: &str, languages: &[String]) -> bool {
    languages
        .iter()
        .any(|l| base(tag).eq_ignore_ascii_case(base(l)))
}
fn site(url: &str) -> Option<String> {
    let url = lean_style::Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(format!("site:{}", url.host_str()?))
}
fn language(tag: &str) -> String {
    format!("language:{}", base(tag).to_ascii_lowercase())
}

fn job(wake: Waker, run: impl FnOnce() -> Reply + Send + 'static) -> Receiver<Reply> {
    // A stream of navigations must not start an unbounded number of helpers.
    static BUSY: AtomicUsize = AtomicUsize::new(0);
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            BUSY.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let (tx, rx) = channel();
    if BUSY
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < 4).then_some(n + 1)
        })
        .is_err()
    {
        let _ = tx.send(Reply::Error(BUSY_MESSAGE));
        wake();
        return rx;
    }
    let slot = Slot;
    let failed = wake.clone();
    if std::thread::Builder::new()
        .name("translation".into())
        .spawn(lean_sys::same_job(move || {
            let answer = run();
            drop(slot);
            let _ = tx.send(answer);
            wake();
        }))
        .is_err()
    {
        failed();
    }
    rx
}

fn read(page: &PageHandle, wake: Waker, from: String, to: String) -> Receiver<Reply> {
    let batch = page.read_text(from.is_empty());
    job(wake, move || {
        let Ok(batch) = batch.recv_timeout(Duration::from_secs(8)) else {
            return Reply::Error("Page unavailable");
        };
        let words: Vec<_> = batch.words().collect();
        if words.is_empty() {
            return Reply::Empty;
        }
        let detect = from.is_empty();
        match helper::run(&from, if detect { "" } else { &to }, &words) {
            Ok(mut out) if detect => Reply::Detected(out.pop().unwrap_or_default()),
            Ok(out) => Reply::Text(batch, out),
            Err(e) => Reply::Error(e),
        }
    })
}

fn save_rule(
    store: &mut Store,
    host: Option<String>,
    tag: &str,
    by_site: bool,
    always: bool,
    keep: impl FnOnce(&Store) -> bool,
) -> Result<(), &'static str> {
    let rules = &mut store.settings.translation_rules;
    let mut next = rules.clone();
    let key = if by_site {
        host.ok_or("No site for this translation rule")?
    } else {
        // A more specific exception on this page would undo the user's choice.
        if let Some(site) = host {
            if next.get(&site) == Some(&!always) {
                next.remove(&site);
            }
        }
        language(tag)
    };
    if key.len() > 260 {
        return Err("Translation rule too long");
    }
    next.insert(key, always);
    if next.len() > 96 {
        return Err("Translation rules full. Clear rules in Settings.");
    }
    let old = std::mem::replace(rules, next);
    if !keep(store) {
        store.settings.translation_rules = old;
        return Err("Could not save translation rule");
    }
    Ok(())
}

impl State {
    fn selection_ready(&mut self, blocked: bool) -> Option<Result<String, &'static str>> {
        if blocked {
            return None;
        }
        let result = match self.selection.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Ok(Reply::Selection(text)) => Ok(text),
            Ok(Reply::Error(e)) => Err(e),
            _ => Err("Translation unavailable"),
        };
        self.selection = None;
        Some(result)
    }

    fn failed(&mut self, message: &'static str, now: Instant) {
        if self.source.is_empty() && message == BUSY_MESSAGE {
            self.layout = None;
            self.after = Some(now + Duration::from_secs(2));
        } else {
            self.error = Some(message);
            self.hidden = self.source.is_empty();
        }
    }

    fn detected(
        &mut self,
        tag: String,
        languages: &[String],
        rules: &std::collections::BTreeMap<String, bool>,
        host: Option<&str>,
        disabled: bool,
    ) {
        let rule = host
            .and_then(|k| rules.get(k))
            .or_else(|| rules.get(&language(&tag)))
            .copied();
        self.hidden = disabled
            || rule == Some(false)
            || known(&tag, languages)
            || (languages.is_empty() && base(&tag) == "en");
        self.source = tag;
        self.active = !self.hidden && rule == Some(true);
        self.layout = None;
    }

    fn label(&self) -> Option<&'static str> {
        if self.hidden || self.source.is_empty() {
            None
        } else if self.error == Some(helper::PACKS) {
            Some("Need packs")
        } else if self.error.is_some() {
            Some("Translate !")
        } else if self.active {
            Some("Original")
        } else {
            Some("Translate")
        }
    }
    fn needs(&self, layout: u64) -> bool {
        !self.hidden
            && self.pending.is_none()
            && self.error.is_none()
            && (self.source.is_empty() || self.active)
            && self.layout != Some(layout)
    }
}

impl Browser {
    fn target(&self) -> String {
        self.options
            .languages
            .first()
            .cloned()
            .unwrap_or_else(|| "en".into())
    }

    pub(super) fn translation_label(&self) -> Option<&'static str> {
        self.shown()?.live.translation.label()
    }
    pub(super) fn translation_at(&self) -> Option<Instant> {
        let s = self.shown()?;
        let t = &s.live.translation;
        t.after.filter(|_| t.needs(s.info.layout))
    }

    pub(super) fn tend_translation(&mut self, now: Instant) {
        if !helper::available() {
            return;
        }
        let blocked =
            self.in_field() || self.asked().is_some() || self.is_covered() || self.has_menu();
        if let Some(result) = self
            .shown_mut()
            .and_then(|s| s.live.translation.selection_ready(blocked))
        {
            self.selection_result(result);
        }
        if self.shared.page_processes {
            return;
        }
        let Some(s) = self.shown_mut() else { return };
        let t = &mut s.live.translation;
        if t.hidden {
            return;
        }
        if let Some(rx) = &t.pending {
            let answer = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return,
                Err(_) => Reply::Error("Translation unavailable"),
            };
            t.pending = None;
            match answer {
                Reply::Empty => {}
                Reply::Error(e) => t.failed(e, now),
                Reply::Text(batch, words) => {
                    s.page.translate(Some((batch, words)));
                    t.layout = None;
                    t.after = Some(now + Duration::from_millis(100));
                }
                Reply::Detected(tag) => {
                    let key = site(&s.info.url);
                    let disabled = self.home_store().settings.no_offers;
                    let rules = self.store().settings.translation_rules.clone();
                    let languages = &self.options.languages;
                    if let Some(s) = self
                        .tabs
                        .get_mut(self.active)
                        .and_then(|t| t.shown.as_mut())
                    {
                        s.live.translation.detected(
                            tag,
                            languages,
                            &rules,
                            key.as_deref(),
                            disabled,
                        );
                    }
                }
                Reply::Selection(_) => {}
            }
            self.toolbar_dirty = true;
            self.dirty = true;
        }
        let Some(s) = self.shown() else { return };
        let t = &s.live.translation;
        if !t.needs(s.info.layout) || t.after.is_some_and(|at| at > now) {
            return;
        }
        if t.source.is_empty()
            && (s.info.failed
                || site(&s.info.url).is_none()
                || self.home_store().settings.no_offers)
        {
            if let Some(s) = self.shown_mut() {
                s.live.translation.hidden = true;
            }
            return;
        }
        let wake = self.waker.clone();
        let target = self.target();
        if let Some(s) = self.shown_mut() {
            let t = &mut s.live.translation;
            t.pending = Some(read(&s.page, wake, t.source.clone(), target));
            t.layout = Some(s.info.layout);
            t.after = Some(now + Duration::from_millis(800));
        }
    }

    pub(super) fn press_translation(&mut self, x: f32) -> bool {
        if self.focused
            || self.find.is_some()
            || self.zoom_notice().is_some()
            || self.bar_question().is_some()
            || self.translation_label().is_none()
        {
            return false;
        }
        let width = self.size.0 as f32 / self.scale - self.right_room() - self.star_room();
        let end = width
            - if self.refused.is_some() {
                ui::REFUSALS
            } else {
                0.0
            };
        if width - 8.0 - ui::URL_X <= 3.0 * ui::REFUSALS || !ui::on_refusals(end, x) {
            return false;
        }
        let Some(s) = self.shown() else { return false };
        let t = &s.live.translation;
        let mut rows = vec![];
        if let Some(e) = t.error {
            if e == helper::PACKS {
                rows.push(("Language pack missing. Download both in".into(), None));
                rows.push(("System Settings → Language & Region.".into(), None));
            } else {
                rows.push((e.into(), None));
            }
        }
        if t.active {
            rows.push(("Show original".into(), Some(Action::Original)));
        }
        rows.push((
            format!("Translate {} to {} on this Mac", t.source, self.target()),
            Some(Action::Start),
        ));
        for (by_site, name) in [(false, t.source.as_str()), (true, "this site")] {
            rows.push((
                format!("Always translate {name}"),
                Some(Action::Rule(by_site, true)),
            ));
            rows.push((
                format!("Never translate {name}"),
                Some(Action::Rule(by_site, false)),
            ));
        }
        rows.push(("Dismiss".into(), Some(Action::Dismiss)));
        self.translation_menu(rows);
        true
    }

    pub(super) fn translate_action(&mut self, action: Action) {
        if let Action::Selection(text) = action {
            let target = self.target();
            let wake = self.waker.clone();
            if let Some(s) = self.shown_mut() {
                s.live.translation.selection = Some(job(wake, move || {
                    match helper::run("", &target, &[&text]) {
                        Ok(mut out) => Reply::Selection(out.pop().unwrap_or_default()),
                        Err(e) => Reply::Error(e),
                    }
                }));
            }
            return;
        }
        let Some(s) = self.shown() else { return };
        if let Action::Rule(by_site, always) = action {
            let result = save_rule(
                &mut self.store(),
                site(&s.info.url),
                &s.live.translation.source,
                by_site,
                always,
                |store| self.is_private() || store.keep_settings(self.home_profile()),
            );
            if let Err(message) = result {
                self.tell(message.into());
                self.toolbar_dirty = true;
                self.dirty = true;
                return;
            }
        }
        if let Some(s) = self.shown_mut() {
            let t = &mut s.live.translation;
            t.pending = None;
            t.error = None;
            t.layout = None;
            t.after = Some(Instant::now());
            t.hidden = matches!(action, Action::Dismiss | Action::Rule(_, false));
            t.active = matches!(action, Action::Start | Action::Rule(_, true));
            if !t.active {
                s.page.translate(None);
            }
        }
        self.toolbar_dirty = true;
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_waits_while_the_address_is_being_edited() {
        let (tx, rx) = channel();
        let mut t = State {
            selection: Some(rx),
            ..Default::default()
        };
        tx.send(Reply::Selection("hello".into())).ok().unwrap();
        assert_eq!(t.selection_ready(true), None);
        assert_eq!(t.selection_ready(false), Some(Ok("hello".into())));
        assert_eq!(t.selection_ready(false), None);
    }

    #[test]
    fn busy_detection_retries_on_the_same_layout() {
        let mut t = State {
            layout: Some(1),
            ..Default::default()
        };
        let now = Instant::now();
        t.failed(BUSY_MESSAGE, now);
        assert!(t.needs(1));
        assert_eq!(t.after, Some(now + Duration::from_secs(2)));
    }

    #[test]
    fn language_choice_removes_a_conflicting_site_exception() {
        let mut store = Store::default();
        let host = site("https://example.test");
        save_rule(&mut store, host.clone(), "fr", true, true, |_| true).unwrap();
        save_rule(&mut store, host.clone(), "fr", false, false, |_| true).unwrap();
        let mut t = State::default();
        t.detected(
            "fr".into(),
            &[],
            &store.settings.translation_rules,
            host.as_deref(),
            false,
        );
        assert!(t.hidden && !t.active);
    }

    #[test]
    fn failed_rule_saves_leave_the_old_rules_in_place() {
        let mut store = Store::default();
        store.settings.translation_rules = (0..96).map(|i| (format!("site:{i}"), true)).collect();
        let old = store.settings.translation_rules.clone();
        assert!(save_rule(&mut store, None, "fr", false, true, |_| true).is_err());
        assert!(save_rule(
            &mut store,
            Some("site:1".into()),
            "fr",
            false,
            false,
            |_| false
        )
        .is_err());
        assert_eq!(store.settings.translation_rules, old);
    }

    #[test]
    fn translation_needs_a_choice_or_a_saved_rule() {
        let languages = ["de-AT".into(), "en-US".into()];
        let rules = [
            ("language:fr".into(), true),
            ("site:example.test".into(), false),
        ]
        .into();
        let mut t = State::default();
        t.detected("es".into(), &languages, &rules, None, false);
        assert_eq!(t.label(), Some("Translate"));
        assert!(!t.needs(1));
        t.detected("en".into(), &languages, &rules, None, false);
        assert_eq!(t.label(), None);
        t.detected("fr".into(), &languages, &rules, None, false);
        assert!(t.needs(1));
        t.layout = Some(1);
        assert!(!t.needs(1) && t.needs(2));
        let host = site("https://example.test/other?x=1");
        t.detected("fr".into(), &languages, &rules, host.as_deref(), false);
        assert!(!t.needs(1) && t.label().is_none());
        t.detected("fr".into(), &languages, &rules, None, true);
        assert!(!t.needs(1));
        assert!(site("about:settings").is_none());
    }
}
