//! One local window, one request at a time. Only generated documents can be opened.
use lean_shell::session::AgentAction;
use lean_window::{browser::SamplePage, Browser};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Snapshot {},
    Navigate { keys: Vec<String> },
    Open { keys: Vec<String> },
    Switch { tab: usize },
    Close {},
    Scroll { y: u16 },
    Focus { target: String },
    Press { target: String },
    Fill { target: String, text: String },
    End {},
}

pub(super) struct Session {
    input: Receiver<Option<Request>>,
    tabs: Vec<SamplePage>,
    pending: Option<(Receiver<bool>, Instant)>,
}

fn read(mut source: impl BufRead, send: mpsc::SyncSender<Option<Request>>) {
    loop {
        let mut line = Vec::new();
        if (&mut source).take(513).read_until(b'\n', &mut line).is_err()
            || line.len() > 512 || line.last() != Some(&b'\n') { break; }
        if send.send(serde_json::from_slice(&line).ok()).is_err() { break; }
    }
}

fn reply(value: Value) -> Result<bool, String> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}").and_then(|_| out.flush()).map_err(|_| "local output closed".to_owned())?;
    Ok(true)
}

fn reference(target: &str) -> Option<(u64, usize)> {
    let (a, b) = target.split_once(':')?;
    let (serial, slot) = (a.parse().ok()?, b.parse().ok()?);
    (serial > 0 && slot > 0 && format!("{serial}:{slot}") == target).then_some((serial, slot))
}

impl Session {
    pub(super) fn start() -> Result<Self, String> {
        let (send, input) = mpsc::sync_channel(1);
        std::thread::Builder::new().name("local input".into()).spawn(move || read(std::io::stdin().lock(), send))
            .map_err(|_| "cannot open local input".to_owned())?;
        Ok(Self { input, tabs: Vec::new(), pending: None })
    }

    pub(super) fn tick(&mut self, b: &mut Browser, now: Instant) -> Result<bool, String> {
        if self.tabs.is_empty() {
            let page = SamplePage::new(&["shape", "mark"]).unwrap();
            b.read_aloud(true);
            b.open_tab(page.url(), false, now);
            self.tabs.push(page);
        }
        if let Some((rx, start)) = &self.pending {
            let expired = now.duration_since(*start) >= Duration::from_secs(5);
            // Dropping the snapshot synchronizes with acceptance. Poll once more
            // after cancellation in case the page already committed the action.
            if expired { b.invalidate_agent(); }
            let accepted = match rx.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Empty) if !expired => return Ok(true),
                Err(_) => false,
            };
            self.pending = None;
            return reply(json!({"ok": accepted}));
        }
        let request = match self.input.try_recv() {
            Ok(Some(r)) => r,
            Ok(None) => return reply(json!({"ok":false})),
            Err(TryRecvError::Empty) => return Ok(true),
            Err(TryRecvError::Disconnected) => return Ok(false),
        };
        self.handle(b, now, request)
    }

    fn handle(&mut self, b: &mut Browser, now: Instant, request: Request) -> Result<bool, String> {
        let (count, at) = b.tab_count();
        if count != self.tabs.len() || at >= count { return Ok(false); }
        use Request::*;
        let ok = match request {
            End {} => { reply(json!({"ok":true}))?; return Ok(false); }
            Snapshot {} => return self.snapshot(b, count, at),
            Navigate { keys } => self.document(b, now, keys, false),
            Open { keys } if count < 6 => self.document(b, now, keys, true),
            Switch { tab } if tab < count => { b.select_tab(tab, now); true }
            Close {} if count > 1 => {
                b.close_tab(at, now);
                if b.tab_count().0 != count - 1 { return Ok(false); }
                self.tabs.remove(at);
                true
            }
            Scroll { y } if y <= 2400 => { b.invalidate_agent(); b.scroll_to(y.into(), now); true }
            Focus { target } => self.action(b, now, &target, AgentAction::Focus),
            Press { target } => self.action(b, now, &target, AgentAction::Press),
            Fill { target, text } => self.action(b, now, &target, AgentAction::Fill(text)),
            _ => false,
        };
        if self.pending.is_some() { Ok(true) } else { reply(json!({"ok":ok})) }
    }

    fn snapshot(&self, b: &mut Browser, count: usize, at: usize) -> Result<bool, String> {
        reply(match b.sample_snapshot(&self.tabs[at]) {
            Ok(Some(controls)) => json!({"ok":true,"controls":controls,"tab":at,"tabs":count,"y":b.scroll().0.1}),
            Ok(None) => json!({"ok":false,"error":"wait"}),
            Err(_) => json!({"ok":false}),
        })
    }

    fn document(&mut self, b: &mut Browser, now: Instant, keys: Vec<String>, open: bool) -> bool {
        let keys: Vec<_> = keys.iter().map(String::as_str).collect();
        let Some(page) = SamplePage::new(&keys) else { return false };
        b.invalidate_agent();
        if open {
            b.open_tab(page.url(), false, now);
            self.tabs.insert(b.tab_count().1, page);
        } else {
            b.navigate(page.url(), now);
            self.tabs[b.tab_count().1] = page;
        }
        true
    }

    fn action(&mut self, b: &Browser, now: Instant, target: &str, action: AgentAction) -> bool {
        let Some((serial, slot)) = reference(target) else { return false };
        let page = &self.tabs[b.tab_count().1];
        let Ok(rx) = b.sample_action(page, serial, slot, action) else { return false };
        self.pending = Some((rx, now));
        true
    }
}

#[test]
fn bounded_input_and_closed_vocabulary() {
    for line in [r#"{"op":"snapshot","text":"x"}"#, r#"{"op":"eval"}"#, r#"{"op":"navigate","url":"file:"}"#] {
        assert!(serde_json::from_str::<Request>(line).is_err());
    }
    for keys in [&[][..], &["mark","mark"], &["<input>"], &["file:"], &["url"]] {
        assert!(SamplePage::new(keys).is_none());
    }
    for bad in ["0:1", "1:0", "01:1", "+1:2", "1:2:3"] { assert!(reference(bad).is_none()); }
    let (tx, rx) = mpsc::sync_channel(2);
    read(format!("{}\n{{\"op\":\"end\"}}\n", " ".repeat(512)).as_bytes(), tx);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
}
