//! Names and passwords for servers that ask for them (`webRequest.onAuthRequired`). Only an
//! extension that the user has given `webRequestAuthProvider` and both sides of the request is asked,
//! one after the other. What was said is kept in memory, so that not each picture asks again.

use std::sync::mpsc::Sender;

use lean_net::Challenge;
use lean_shell::blocker::{Sight, Step};

use super::requests::origin_of;
use super::*;

const NAME: &str = "webRequest.onAuthRequired";
/// Nobody waits longer than that.
const WAIT: Duration = Duration::from_secs(20);
const MAX_KNOWN: usize = 100;

/// The thread of a request waits. If this is dropped, nobody knows an answer.
pub struct LoginAsk {
    /// What the server has said.
    pub challenge: Challenge,
    /// Takes a name and a password.
    pub reply: Sender<(String, String)>,
}

struct Waiting {
    ask: LoginAsk,
    /// Who is to be asked yet, the next one last.
    left: Vec<String>,
    /// Who is asked.
    asked: String,
    details: Json,
    since: Instant,
}

/// For an extension: the origin, and the realm there.
type Place = (String, String, String);

/// See the module.
#[derive(Default)]
pub(super) struct Logins {
    waits: BTreeMap<u64, Waiting>,
    known: VecDeque<(Place, (String, String))>,
}

impl Logins {
    pub(super) fn waits_for(&self, extension: &str) -> bool {
        self.waits.values().any(|w| w.asked == extension)
    }

    pub(super) fn tick(&mut self, now: Instant) {
        self.waits.retain(|_, w| now.saturating_duration_since(w.since) < WAIT);
    }
}

/// The host and the port of an origin.
fn challenger(origin: &str) -> Json {
    let host = origin.split_once("://").map_or(origin, |o| o.1);
    let usual = if origin.starts_with("https:") { 443.0 } else { 80.0 };
    let split = host.rsplit_once(':').and_then(|(h, p)| Some((h, p.parse::<u16>().ok()?)));
    let (host, port) = split.map_or((host, usual), |(h, p)| (h, f64::from(p)));
    object(vec![("host", text(host)), ("port", Json::Number(port))])
}

impl Host {
    /// A server wants a name and a password.
    pub fn asks_login(&mut self, ask: LoginAsk, now: Instant, ms: f64) {
        self.logins.tick(now);
        let c = &ask.challenge;
        let sight = Sight { number: c.request.number, page: c.request.page, by: c.request.by.clone(), url: c.url.clone(), kind: c.request.kind, method: c.method.clone(), step: Step::Begins };
        let mut told = self.told_of(&sight, ms);
        told.extend([
            ("scheme", text("basic")),
            ("realm", text(&c.realm)),
            ("challenger", challenger(origin_of(&c.url))),
            ("isProxy", Json::Bool(false)),
            ("statusCode", Json::Number(401.0)),
        ]);
        let left = self.extensions.iter().rev().filter(|e| e.answers_logins(&c.url, &c.request.by)).map(|e| e.id.clone()).collect();
        self.last += 1;
        self.logins.waits.insert(self.last, Waiting { ask, left, asked: String::new(), details: object(told), since: now });
        self.ask_next(self.last, now);
    }

    fn ask_next(&mut self, n: u64, now: Instant) {
        while let Some(w) = self.logins.waits.get_mut(&n) {
            let Some(id) = w.left.pop() else {
                self.logins.waits.remove(&n);
                return;
            };
            let c = &w.ask.challenge;
            // It may have lost the right meanwhile.
            let Some(e) = self.extensions.iter().find(|e| e.id == id && e.answers_logins(&c.url, &c.request.by)).cloned() else { continue };
            let place = (id.clone(), origin_of(&c.url).to_owned(), c.realm.clone());
            if c.refused > 0 {
                self.logins.known.retain(|k| k.0 != place);
            } else if let Some((_, known)) = self.logins.known.iter().find(|k| k.0 == place) {
                let _ = w.ask.reply.send(known.clone());
                self.logins.waits.remove(&n);
                return;
            }
            w.asked.clone_from(&id);
            let words = object(vec![("do", text("login")), ("x", text(&id)), ("n", Json::Number(n as f64)), ("value", w.details.clone())]).write();
            if self.back_heeds(&id, NAME) {
                return self.tell_back(&e, words, now);
            }
            if let Some(page) = self.listeners(&id, NAME, true).first() {
                return self.send(*page, words);
            }
        }
    }

    /// A page of an extension has said what it knows for a question; perhaps nothing.
    pub(super) fn login_said(&mut self, extension: &str, n: u64, value: Option<&Json>, now: Instant) {
        let Some(w) = self.logins.waits.get(&n).filter(|w| w.asked == extension) else { return };
        let c = &w.ask.challenge;
        if !self.extensions.iter().any(|e| e.id == extension && e.answers_logins(&c.url, &c.request.by)) {
            return self.ask_next(n, now);
        }
        let of = |name: &str| value?.get("authCredentials")?.get(name)?.text().map(str::to_owned);
        if value.and_then(|v| v.get("cancel")).is_some_and(Json::is_true) {
            self.logins.waits.remove(&n);
        } else if let (Some(name), Some(password)) = (of("username"), of("password")) {
            let place = (extension.to_owned(), origin_of(&w.ask.challenge.url).to_owned(), w.ask.challenge.realm.clone());
            let _ = w.ask.reply.send((name.clone(), password.clone()));
            self.logins.waits.remove(&n);
            self.logins.known.retain(|k| k.0 != place);
            if self.logins.known.len() >= MAX_KNOWN {
                self.logins.known.pop_front();
            }
            self.logins.known.push_back((place, (name, password)));
        } else {
            self.ask_next(n, now);
        }
    }
}
