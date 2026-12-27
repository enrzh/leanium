//! The developer tools in the panel of F12: the console with a line to type in, the elements with
//! their styles and boxes, and the list of what was fetched. Each press of F12 shows the next of
//! them, after the figures of the browser itself; with Shift it closes the panel.
//!
//! Nothing of this runs or is kept while the panel is closed. What the elements are is asked of
//! the page with a script, as in its console, so a page can show something else there; it is text
//! for the user only.

use std::collections::VecDeque;
use std::time::Instant;

use lean_shell::session::Command;

use super::Browser;
use crate::ext::json::Json;
use crate::input::{Key, Mods};
use crate::page::PageId;

/// Lines and letters that are shown and kept.
const LINES: usize = 26;
const LETTERS: usize = 120;
const KEPT: usize = 500;
/// Longest text that can be typed.
const TYPED: usize = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum View {
    #[default]
    Figures,
    Console,
    Elements,
    Network,
}

/// Who waits for the result of a script.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asked {
    Console,
    Elements,
}

#[derive(Default)]
pub(super) struct State {
    view: View,
    /// The keyboard is for the panel, and not for the page.
    keys: bool,
    /// The pages that send their console.
    watched: [PageId; 2],
    asked: VecDeque<Asked>,
    lines: VecDeque<String>,
    typed: String,
    before: Vec<String>,
    /// Which of those is shown, from the end.
    back: usize,
    /// The way to the element: which child of each.
    path: Vec<usize>,
    element: Vec<String>,
    /// The fetch that is marked, from the end, and whether all of it is shown.
    fetch: usize,
    open: bool,
}

/// Finds an element and says what there is to know of it. `how` has a point, or a way and a step.
const LOOK: &str = r#"(function (how) {
  const at = (path) => { let e = document.documentElement; for (const i of path) e = e?.children[i] ?? e; return e; };
  let e = how.point ? document.elementFromPoint(how.point[0], how.point[1]) : at(how.path);
  if (how.step === 'up') e = e?.parentElement ?? e;
  if (how.step === 'in') e = e?.children[0] ?? e;
  if (how.step === 'next') e = e?.nextElementSibling ?? e;
  if (how.step === 'last') e = e?.previousElementSibling ?? e;
  if (!e) return JSON.stringify({ path: [], lines: ['there is no element'] });
  const path = [];
  for (let x = e; x.parentElement; x = x.parentElement) path.unshift([...x.parentElement.children].indexOf(x));
  const tag = (x) => x.localName + (x.id ? '#' + x.id : '') + [...x.classList].slice(0, 3).map((c) => '.' + c).join('');
  const way = [];
  for (let x = e; x; x = x.parentElement) way.unshift(tag(x));
  const lines = [way.join(' > ').slice(-110), '<' + e.localName + [...e.attributes].map((a) => ' ' + a.name + '="' + a.value.slice(0, 60) + '"').join('') + '>'];
  const own = [...e.childNodes].filter((n) => n.nodeType === 3).map((n) => n.data.trim()).join(' ').slice(0, 100);
  if (own) lines.push('  "' + own + '"');
  for (const c of [...e.children].slice(0, 5)) lines.push('  <' + tag(c) + '>');
  if (e.children.length > 5) lines.push('  and ' + (e.children.length - 5) + ' more');
  const r = e.getBoundingClientRect(), s = getComputedStyle(e);
  const n = (v) => Math.round(v * 100) / 100;
  const sides = (name, end = '') => ['top', 'right', 'bottom', 'left'].map((d) => s.getPropertyValue(name + '-' + d + end).replace(/px$/, '')).join(' ');
  lines.push('', 'box ' + n(r.width) + ' x ' + n(r.height) + ' at ' + n(r.x) + ', ' + n(r.y),
    'margin ' + sides('margin') + '   border ' + sides('border', '-width') + '   padding ' + sides('padding'), '');
  const names = ['display', 'position', 'float', 'width', 'height', 'color', 'background-color', 'background-image', 'font-family', 'font-size', 'font-weight', 'line-height', 'text-align', 'white-space', 'overflow', 'opacity', 'visibility', 'z-index', 'transform', 'flex', 'flex-direction', 'justify-content', 'align-items', 'gap', 'grid-template-columns', 'cursor'];
  const usual = { position: 'static', float: 'none', 'background-image': 'none', 'background-color': 'rgba(0, 0, 0, 0)', 'text-align': 'start', 'white-space': 'normal', overflow: 'visible', opacity: '1', visibility: 'visible', 'z-index': 'auto', transform: 'none', flex: '0 1 auto', 'flex-direction': 'row', 'justify-content': 'normal', 'align-items': 'normal', gap: 'normal', 'grid-template-columns': 'none', cursor: 'auto' };
  const styles = names.map((k) => [k, s.getPropertyValue(k)]).filter(([k, v]) => v && v !== usual[k]).map(([k, v]) => k + ': ' + v.slice(0, 50));
  for (let i = 0; i < styles.length; i += 2) lines.push(styles.slice(i, i + 2).join(';   '));
  return JSON.stringify({ path, lines });
})"#;

/// One line without signs that would do something, and not longer than the panel.
fn line(text: &str) -> String {
    let mut out: String = text.chars().take(LETTERS).map(|c| if c.is_control() { ' ' } else { c }).collect();
    if text.chars().nth(LETTERS).is_some() {
        out.push('\u{2026}');
    }
    out
}

/// What script says of an element: the way to it, and the lines.
fn told(text: &str) -> Option<(Vec<usize>, Vec<String>)> {
    let all = Json::parse(text)?;
    let path = all.get("path")?.items().iter().take(1000).filter_map(|n| n.number().map(|n| n.max(0.0) as usize)).collect();
    Some((path, all.texts("lines").iter().take(LINES).map(|l| line(l)).collect()))
}

impl State {
    fn say(&mut self, text: &str) {
        for part in text.lines().take(20) {
            if self.lines.len() >= KEPT {
                self.lines.pop_front();
            }
            self.lines.push_back(line(part));
        }
    }

    fn console(&self) -> Vec<String> {
        let mut out: Vec<String> = self.lines.iter().skip(self.lines.len().saturating_sub(LINES)).cloned().collect();
        // The end of what is typed is where it goes on.
        let count = self.typed.chars().count();
        let typed: String = self.typed.chars().skip(count.saturating_sub(LETTERS)).collect();
        out.push(format!("> {typed}{}", if self.keys { "_" } else { "" }));
        out
    }
}

fn fetches(all: &[std::sync::Arc<lean_net::Watched>], marked: usize, open: bool) -> Vec<String> {
    let ms = |(from, to): (Instant, Instant)| to.saturating_duration_since(from).as_secs_f64() * 1000.0;
    let marked = marked.min(all.len().saturating_sub(1));
    let status = |w: &lean_net::Watched| w.status.as_ref().map_or_else(|_| "failed".to_owned(), u16::to_string);
    if let Some(w) = all.iter().rev().nth(marked).filter(|_| open) {
        let mut out = vec![line(&format!("{} {}", w.method, w.url)), line(&format!("{} {} {:?}{}", status(w), w.mime, w.protocol, if w.cached { ", from the cache" } else { "" }))];
        out.extend(w.status.as_ref().err().map(|why| line(why)));
        if let Some(t) = &w.timing {
            let phase = |name: &str, span: Option<(Instant, Instant)>| span.map(|s| format!("{name} {:.1}", ms(s)));
            let all = [
                phase("redirects", t.redirect),
                phase("name", t.dns),
                phase("connection", t.connect),
                phase("wait", t.request_start.zip(t.response_start)),
                phase("body", t.response_start.map(|s| (s, t.end))),
                phase("all", Some((t.start, t.end))),
            ];
            out.push(format!("ms: {}", all.into_iter().flatten().collect::<Vec<_>>().join(", ")));
            out.push(format!("{} bytes sent, {} unpacked", t.transfer_size, t.decoded_body_size));
        }
        for (title, headers) in [("asked with", &w.asked), ("answered with", &w.answered)] {
            out.push(title.to_owned());
            out.extend(headers.iter().take(14).map(|(n, v)| line(&format!("  {n}: {v}"))));
        }
        return out;
    }
    // The marked one is in sight, with newer ones below it.
    let below = marked.saturating_sub(LINES - 1);
    let rows = all.iter().rev().enumerate().skip(below).take(LINES);
    let mut out: Vec<String> = rows
        .map(|(i, w)| {
            let time = w.timing.as_ref().map_or(String::new(), |t| format!("{:.0} ms, {} B", ms((t.start, t.end)), t.transfer_size));
            line(&format!("{} {} {} {} ({time})", if i == marked { "*" } else { " " }, status(w), w.method, w.url))
        })
        .collect();
    out.reverse();
    if out.is_empty() {
        out.push("nothing was fetched since the panel was opened".into());
    }
    out
}

impl Browser {
    /// F12: the next view, or none.
    pub(super) fn switch_panel(&mut self, close: bool, now: Instant) {
        let next = match (self.panel_on, self.dev.view) {
            (false, _) => Some(View::Figures),
            _ if close => None,
            (_, View::Figures) => Some(View::Console),
            (_, View::Console) => Some(View::Elements),
            (_, View::Elements) => Some(View::Network),
            (_, View::Network) => None,
        };
        let was = self.panel_on;
        self.panel_on = next.is_some();
        self.dev.view = next.unwrap_or_default();
        self.dev.keys = !matches!(self.dev.view, View::Figures);
        if was != self.panel_on {
            self.shared.client.watch(self.panel_on);
        }
        self.tend_dev(now);
        if self.dev.view == View::Elements && self.dev.element.is_empty() {
            self.inspect(None, "");
        }
        self.redraw_panel();
    }

    /// The window is being closed.
    pub(super) fn end_dev(&mut self) {
        if std::mem::take(&mut self.panel_on) {
            self.shared.client.watch(false);
        }
    }

    fn redraw_panel(&mut self) {
        self.panel = None;
        self.dirty = true;
    }

    /// Follows the tab in front while the panel is open.
    pub(super) fn tend_dev(&mut self, _: Instant) {
        let pages = if self.panel_on { self.tab().map_or([0; 2], |t| t.pages()) } else { [0; 2] };
        let before = self.dev.watched;
        if pages == before {
            return;
        }
        let tabs = self.tabs.iter().flat_map(|t| [t.shown.as_ref().map(|s| &s.page), t.loading.as_ref().map(|l| &l.page)]).flatten();
        for page in tabs {
            match (before.contains(&page.id), pages.contains(&page.id)) {
                (false, true) => _ = page.send(Command::Watch(true)),
                (true, false) => _ = page.send(Command::Watch(false)),
                _ => {}
            }
        }
        if !self.panel_on {
            self.dev = State::default();
            return;
        }
        self.dev.watched = pages;
        if pages[0] != before[0] {
            // Another page: what was asked of the last one gets no answer.
            self.dev.asked.clear();
            self.dev.path.clear();
            self.dev.element.clear();
            self.redraw_panel();
        }
    }

    /// The page in front has written something.
    pub(super) fn heed_console(&mut self, text: &str) {
        if self.panel_on {
            self.dev.say(text);
            if self.dev.view == View::Console {
                self.redraw_panel();
            }
        }
    }

    /// The result of a script, if it was one of these. Else it is given back.
    pub(super) fn heed_evaluated(&mut self, result: Result<String, String>) -> Option<Result<String, String>> {
        match self.dev.asked.pop_front() {
            None => return Some(result),
            Some(Asked::Console) => match result {
                Ok(value) => self.dev.say(&format!("= {value}")),
                Err(why) => self.dev.say(&why),
            },
            Some(Asked::Elements) => match result.as_ref().ok().and_then(|text| told(text)) {
                Some((path, lines)) => (self.dev.path, self.dev.element) = (path, lines),
                None => self.dev.element = vec!["this page cannot be asked".into()],
            },
        }
        self.redraw_panel();
        None
    }

    fn ask_page(&mut self, source: String, what: Asked) {
        let sent = self.shown().map(|s| s.page.send(Command::Eval(source))).is_some();
        if sent {
            self.dev.asked.push_back(what);
        }
    }

    fn inspect(&mut self, point: Option<(f32, f32)>, step: &str) {
        if self.dev.asked.len() > 20 {
            return;
        }
        let how = match point {
            Some((x, y)) => format!("{{point: [{x}, {y}]}}"),
            None => format!("{{path: {:?}, step: '{step}'}}", self.dev.path),
        };
        self.ask_page(format!("{LOOK}({how})"), Asked::Elements);
    }

    /// The primary button went down in the page. Returns whether that was for the panel: with the
    /// elements it chooses one, else the page has the keyboard again.
    pub(super) fn press_dev(&mut self) -> bool {
        if !self.panel_on {
            return false;
        }
        if self.dev.view == View::Elements && self.dev.keys {
            let at = self.page_point();
            self.inspect(Some((at.x, at.y)), "");
            return true;
        }
        if std::mem::take(&mut self.dev.keys) {
            self.redraw_panel();
        }
        false
    }

    /// Whether the panel has the keyboard.
    pub(super) fn dev_has_keys(&self) -> bool {
        self.panel_on && self.dev.keys && !self.in_field() && self.asked().is_none()
    }

    /// Text from an input method.
    pub(super) fn dev_text(&mut self, text: &str) {
        if self.dev.view == View::Console && self.dev.typed.len() + text.len() <= TYPED {
            self.dev.typed.extend(text.chars().filter(|c| !c.is_control()));
            self.redraw_panel();
        }
    }

    /// A key while the panel has the keyboard. The page never sees it.
    pub(super) fn dev_key(&mut self, key: &Key, mods: Mods) {
        if *key == Key::Escape {
            self.dev.keys = false;
            return self.redraw_panel();
        }
        match (self.dev.view, key) {
            (View::Console, Key::Text(t)) if !mods.primary() && !mods.ctrl => return self.dev_text(&t.clone()),
            (View::Console, Key::Backspace) => _ = self.dev.typed.pop(),
            (View::Console, Key::Enter) => {
                let source = std::mem::take(&mut self.dev.typed);
                self.dev.back = 0;
                if source.trim().is_empty() {
                    return;
                }
                self.dev.say(&format!("> {source}"));
                self.dev.before.retain(|b| *b != source);
                self.dev.before.push(source.clone());
                let many = self.dev.before.len().saturating_sub(50);
                self.dev.before.drain(..many);
                self.ask_page(source, Asked::Console);
            }
            (View::Console, Key::Up | Key::Down) => {
                let count = self.dev.before.len();
                let back = if *key == Key::Up { (self.dev.back + 1).min(count) } else { self.dev.back.saturating_sub(1) };
                self.dev.back = back;
                self.dev.typed = if back == 0 { String::new() } else { self.dev.before.get(count - back).cloned().unwrap_or_default() };
            }
            (View::Elements, Key::Up) => self.inspect(None, "last"),
            (View::Elements, Key::Down) => self.inspect(None, "next"),
            (View::Elements, Key::Left) => self.inspect(None, "up"),
            (View::Elements, Key::Right) => self.inspect(None, "in"),
            (View::Elements, Key::Enter) => self.inspect(None, ""),
            (View::Network, Key::Up) => self.dev.fetch = (self.dev.fetch + 1).min(self.shared.client.watched().len().saturating_sub(1)),
            (View::Network, Key::Down) => self.dev.fetch = self.dev.fetch.saturating_sub(1),
            (View::Network, Key::Enter) => self.dev.open = !self.dev.open,
            _ => return,
        }
        self.redraw_panel();
    }

    /// The lines of the panel, but for the figures.
    pub(super) fn dev_lines(&self) -> Option<Vec<String>> {
        let (title, mut lines) = match self.dev.view {
            View::Figures => return None,
            View::Console => ("Console. Enter runs it in the page", self.dev.console()),
            View::Elements => ("Elements. Click one, or use the arrows", self.dev.element.clone()),
            View::Network => ("Network. Arrows mark, Enter shows all of it", fetches(&self.shared.client.watched(), self.dev.fetch, self.dev.open)),
        };
        let keys = if self.dev.keys { "Escape: keyboard to the page" } else { "F12: next" };
        lines.insert(0, format!("{title}. {keys}"));
        Some(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext::json::quote;

    #[test]
    fn lines_are_short_and_do_nothing() {
        assert_eq!(line("a\tb\u{1b}c"), "a b c");
        assert_eq!(line(&"x".repeat(500)).chars().count(), LETTERS + 1);
    }

    #[test]
    fn what_the_page_says_is_bounded() {
        let mut text = String::from("{\"path\":[0,1e99,-3],\"lines\":[");
        for _ in 0..200 {
            quote("line", &mut text);
            text.push(',');
        }
        text.push_str("1]}");
        let (path, lines) = told(&text).unwrap();
        assert_eq!((path.len(), lines.len()), (3, LINES));
        assert!(told("undefined").is_none());
    }

    #[test]
    fn the_console_keeps_so_many_lines() {
        let mut s = State::default();
        (0..KEPT + 10).for_each(|i| s.say(&i.to_string()));
        assert_eq!(s.lines.len(), KEPT);
        s.typed = "1+1".into();
        assert_eq!(s.console().last().map(String::as_str), Some("> 1+1"));
    }
}
