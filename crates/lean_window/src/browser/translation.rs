//! Only a choice in the window or a saved rule can start translation.
//! All outstanding work belongs to one Live page and is dropped with it.
mod helper;
use super::{Browser, Waker};
use crate::{page::PageHandle, ui};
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
        let _ = tx.send(Reply::Error("Translator busy. Try again."));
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
    let batch = page.read_text();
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

impl State {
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
        if let Some(s) = self.shown_mut() {
            let slot = &mut s.live.translation.selection;
            if let Some(rx) = slot {
                match rx.try_recv() {
                    Err(TryRecvError::Empty) => {}
                    result => {
                        *slot = None;
                        self.selection_result(match result {
                            Ok(Reply::Selection(text)) => Ok(text),
                            Ok(Reply::Error(e)) => Err(e),
                            _ => Err("Translation unavailable"),
                        });
                    }
                }
            }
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
                Reply::Error(e) => {
                    t.error = Some(e);
                    if t.source.is_empty() {
                        t.hidden = true
                    }
                }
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
            let key = if by_site {
                site(&s.info.url)
            } else {
                Some(language(&s.live.translation.source))
            };
            if let Some(key) = key {
                let mut store = self.store();
                let rules = &mut store.settings.translation_rules;
                if rules.len() < 96 || rules.contains_key(&key) {
                    rules.insert(key, always);
                    if !self.is_private() {
                        store.keep_settings(self.home_profile());
                    }
                }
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
