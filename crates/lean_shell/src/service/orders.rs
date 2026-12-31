//! What the browser and a service worker in a process of its own tell each other, as
//! bytes: orders to the worker, and what that reports. See [`engine`](super::engine).
//!
//! The browser reads reports as if somebody had taken the process over: numbers name
//! nothing but what the worker has asked for itself, and all lengths have a limit.

use lean_ipc::serve::MAX_NOTE;
use lean_ipc::wire::{Fault, Reader, Writer};
use lean_js::{
    FetchCache, FetchCredentials, FetchMode, FetchOptions, FetchRedirect, FetchRequest, FetchResponse, Given, JsError, JsErrorKind, LogLevel,
    ParcelRoom, ResponseInfo, ResponseKind, ServiceNote, ServiceReport, SocketClose, SocketEvent, SocketMessage, SocketOrder, SocketRequest,
    WorkerScriptKind, WorkerSource,
};

use crate::far::notes::{bytes, is_brief, is_crowded, read_note, text, write_note};

/// Longest address, and longest text of a request.
const MAX_URL: usize = 2 << 20;
const MAX_TEXT: usize = 64 << 10;
/// Headers of a request or an answer.
const MAX_HEADERS: usize = 4096;
/// Longest text for a developer.
const MAX_SAID: usize = 16 << 10;
/// Most subprotocols of a WebSocket, and the longest one.
const MAX_PROTOCOLS: usize = 100;
const MAX_PROTOCOL: usize = 1024;
/// Most texts that say what a registration is.
const MAX_ABOUT: usize = 64;

const LEVELS: [LogLevel; 5] = [LogLevel::Debug, LogLevel::Log, LogLevel::Info, LogLevel::Warn, LogLevel::Error];
const ERRORS: [JsErrorKind; 5] =
    [JsErrorKind::Compile, JsErrorKind::Exception, JsErrorKind::Terminated, JsErrorKind::OutOfMemory, JsErrorKind::Config];
const SCRIPTS: [WorkerScriptKind; 5] =
    [WorkerScriptKind::Classic, WorkerScriptKind::Module, WorkerScriptKind::Import, WorkerScriptKind::ModuleImport, WorkerScriptKind::JsonImport];
const KINDS: [ResponseKind; 4] = [ResponseKind::Basic, ResponseKind::Cors, ResponseKind::Opaque, ResponseKind::OpaqueRedirect];
const MODES: [FetchMode; 3] = [FetchMode::Cors, FetchMode::NoCors, FetchMode::SameOrigin];
const CREDENTIALS: [FetchCredentials; 3] = [FetchCredentials::SameOrigin, FetchCredentials::Omit, FetchCredentials::Include];
const REDIRECTS: [FetchRedirect; 3] = [FetchRedirect::Follow, FetchRedirect::Error, FetchRedirect::Manual];
const CACHES: [FetchCache; 6] =
    [FetchCache::Default, FetchCache::NoStore, FetchCache::Reload, FetchCache::NoCache, FetchCache::ForceCache, FetchCache::OnlyIfCached];

/// What a worker is made of.
pub(super) struct Beginning {
    pub jitless: bool,
    pub module: bool,
    pub source: WorkerSource,
    pub about: Vec<String>,
    /// The browser client’s identity for worker scripts.
    pub user_agent: String,
    /// Those that requests name, see [`lean_net::Client::languages`].
    pub languages: Vec<String>,
    /// It is a shared worker, and `about` its name.
    pub shared: bool,
    /// The common security status of the owners. Always true for service workers.
    pub secure_creator: bool,
}

/// What the browser tells it.
pub(super) enum Order {
    /// The first one.
    Begin(Beginning),
    Note(ServiceNote),
    Script(WorkerScriptKind, String, Result<WorkerSource, String>),
    Fetched(u32, Result<FetchResponse, String>, Option<ResponseInfo>, bool),
    Data(u32, Vec<u8>),
    End(u32, Result<(), String>),
    /// Of a WebSocket.
    Socket(u32, SocketEvent),
}

/// What it reports.
pub(super) enum Report {
    Service(ServiceReport),
    /// So many bytes of a body have been read by script, in all, or of a WebSocket
    /// ([`lean_js::ServiceWorker::socket_key`]).
    Taken(u32, u64),
    /// Script has been running for so many milliseconds; 0 if it rests. This comes often.
    Busy(u32),
}

/// The place in a list. All values are in there.
fn code<T: PartialEq>(all: &[T], value: &T) -> u8 {
    all.iter().position(|v| v == value).unwrap_or(0) as u8
}

fn of<T: Copy>(all: &[T], from: &mut Reader<'_>) -> Result<T, Fault> {
    all.get(usize::from(from.u8()?)).copied().ok_or(Fault::Value("kind of something about service workers"))
}

/// A text for a developer, or a reason, no longer than it may be.
fn say(to: &mut Writer, text: &str) {
    to.text(&text[..text.floor_char_boundary(MAX_SAID)]);
}

fn said(from: &mut Reader<'_>) -> Result<String, Fault> {
    text(from, MAX_SAID)
}

fn write_result<T>(to: &mut Writer, result: Result<T, String>, write: impl FnOnce(&mut Writer, T)) {
    to.bool(result.is_ok());
    match result {
        Ok(value) => write(to, value),
        Err(why) => say(to, &why),
    }
}

fn read_result<T>(from: &mut Reader<'_>, read: impl FnOnce(&mut Reader<'_>) -> Result<T, Fault>) -> Result<Result<T, String>, Fault> {
    Ok(if from.bool()? { Ok(read(from)?) } else { Err(said(from)?) })
}

fn write_source(to: &mut Writer, source: &WorkerSource) {
    to.text(&source.url);
    to.text(&source.mime);
    to.text(&source.source);
    to.bool(source.allow_eval);
}

fn read_source(from: &mut Reader<'_>) -> Result<WorkerSource, Fault> {
    Ok(WorkerSource { url: text(from, MAX_URL)?, mime: text(from, MAX_URL)?, source: text(from, MAX_NOTE)?, allow_eval: from.bool()? })
}

fn write_headers(to: &mut Writer, headers: &[(String, String)]) {
    to.list(headers, |to, (name, value)| {
        to.text(name);
        to.text(value);
    });
}

fn read_headers(from: &mut Reader<'_>, most: usize) -> Result<Vec<(String, String)>, Fault> {
    from.list(MAX_HEADERS, "headers", |from| Ok((text(from, most)?, text(from, most)?)))
}

fn write_message(to: &mut Writer, message: &SocketMessage) {
    match message {
        SocketMessage::Text(text) => {
            to.bool(false);
            to.text(text);
        }
        SocketMessage::Binary(bytes) => {
            to.bool(true);
            to.bytes(bytes);
        }
    }
}

fn read_message(from: &mut Reader<'_>) -> Result<SocketMessage, Fault> {
    Ok(if from.bool()? { SocketMessage::Binary(bytes(from)?) } else { SocketMessage::Text(text(from, MAX_NOTE)?) })
}

fn write_event(to: &mut Writer, event: SocketEvent) {
    match event {
        SocketEvent::Opened { protocol, extensions } => {
            to.u8(0);
            to.text(&protocol);
            to.text(&extensions);
        }
        SocketEvent::Message(message) => {
            to.u8(1);
            write_message(to, &message);
        }
        SocketEvent::Closed(close) => {
            to.u8(2);
            to.option(close.code, Writer::u16);
            say(to, &close.reason);
        }
        SocketEvent::Failed(why) => {
            to.u8(3);
            say(to, &why);
        }
        SocketEvent::Sent(count) => {
            to.u8(4);
            to.u32(u32::try_from(count).unwrap_or(u32::MAX));
        }
    }
}

fn read_event(from: &mut Reader<'_>) -> Result<SocketEvent, Fault> {
    Ok(match from.u8()? {
        0 => SocketEvent::Opened { protocol: text(from, MAX_TEXT)?, extensions: text(from, MAX_TEXT)? },
        1 => SocketEvent::Message(read_message(from)?),
        2 => SocketEvent::Closed(SocketClose { code: from.option(Reader::u16)?, reason: said(from)? }),
        3 => SocketEvent::Failed(said(from)?),
        4 => SocketEvent::Sent(from.u32()? as usize),
        _ => return Err(Fault::Value("event of a WebSocket")),
    })
}

fn write_socket(to: &mut Writer, order: SocketOrder) {
    match order {
        SocketOrder::Open(request) => {
            to.u8(0);
            to.u32(request.id);
            to.text(&request.url);
            to.list(&request.protocols, |to, p| to.text(p));
        }
        SocketOrder::Send(id, message) => {
            to.u8(1);
            to.u32(id);
            write_message(to, &message);
        }
        SocketOrder::Close(id, code, reason) => {
            to.u8(2);
            to.u32(id);
            to.option(code, Writer::u16);
            say(to, &reason);
        }
        SocketOrder::Drop(id) => {
            to.u8(3);
            to.u32(id);
        }
    }
}

fn read_socket(from: &mut Reader<'_>) -> Result<SocketOrder, Fault> {
    let (kind, id) = (from.u8()?, from.u32()?);
    Ok(match kind {
        0 => SocketOrder::Open(SocketRequest {
            id,
            url: text(from, MAX_URL)?,
            protocols: from.list(MAX_PROTOCOLS, "protocols", |from| text(from, MAX_PROTOCOL))?,
            worker: None,
        }),
        1 => SocketOrder::Send(id, read_message(from)?),
        2 => SocketOrder::Close(id, from.option(Reader::u16)?, said(from)?),
        3 => SocketOrder::Drop(id),
        _ => return Err(Fault::Value("word about a WebSocket")),
    })
}

impl Order {
    /// `None` if it is longer than an order may be.
    /// The second is to be dropped once the bytes are sent, see [`Given`].
    pub fn pack(self, room: &ParcelRoom) -> Option<(Vec<u8>, Given)> {
        let (to, mut given) = (&mut Writer::default(), Given::default());
        match self {
            Order::Begin(b) => {
                to.u8(0);
                to.bool(b.jitless);
                to.bool(b.module);
                write_source(to, &b.source);
                to.list(&b.about, |to, t| to.text(t));
                to.text(&b.user_agent);
                to.list(&b.languages, |to, t| to.text(t));
                to.bool(b.shared);
                to.bool(b.secure_creator);
            }
            Order::Note(note) if is_crowded(&note) => return None,
            Order::Note(note) => {
                to.u8(1);
                write_note(to, note, room, &mut given);
            }
            Order::Script(kind, url, result) => {
                to.u8(2);
                to.u8(code(&SCRIPTS, &kind));
                to.text(&url);
                write_result(to, result, |to, source| write_source(to, &source));
            }
            Order::Fetched(id, result, info, streamed) => {
                to.u8(3);
                to.u32(id);
                write_result(to, result, |to, r| {
                    to.u16(r.status);
                    to.text(&r.url);
                    write_headers(to, &r.headers);
                    to.bytes(&r.body);
                });
                to.option(info, |to, info| {
                    to.u8(code(&KINDS, &info.kind));
                    to.bool(info.redirected);
                });
                to.bool(streamed);
            }
            Order::Data(id, bytes) => {
                to.u8(4);
                to.u32(id);
                to.bytes(&bytes);
            }
            Order::End(id, result) => {
                to.u8(5);
                to.u32(id);
                write_result(to, result, |_, ()| {});
            }
            Order::Socket(id, event) => {
                to.u8(6);
                to.u32(id);
                write_event(to, event);
            }
        }
        Some((std::mem::take(to).finish(), given)).filter(|(bytes, _)| bytes.len() <= MAX_NOTE)
    }

    /// `None` for a message that there is no room for.
    pub fn unpack(all: &[u8], room: &ParcelRoom) -> Result<Option<Order>, Fault> {
        whole(all, |from| Order::read(from, room))
    }

    fn read(from: &mut Reader<'_>, room: &ParcelRoom) -> Result<Option<Order>, Fault> {
        Ok(Some(match from.u8()? {
            0 => Order::Begin(Beginning {
                jitless: from.bool()?,
                module: from.bool()?,
                source: read_source(from)?,
                about: from.list(MAX_ABOUT, "texts", |from| text(from, MAX_URL))?,
                user_agent: text(from, 1024)?,
                languages: from.list(2, "languages", |from| text(from, 35))?,
                shared: from.bool()?,
                secure_creator: from.bool()?,
            }),
            1 => match read_note(from, room)? {
                Some(note) => Order::Note(note),
                None => return Ok(None),
            },
            2 => Order::Script(of(&SCRIPTS, from)?, text(from, MAX_URL)?, read_result(from, read_source)?),
            3 => {
                let id = from.u32()?;
                let result = read_result(from, |from| {
                    Ok(FetchResponse { status: from.u16()?, url: text(from, MAX_URL)?, headers: read_headers(from, MAX_URL)?, body: bytes(from)? })
                })?;
                let info = from.option(|from| Ok(ResponseInfo { kind: of(&KINDS, from)?, redirected: from.bool()? }))?;
                Order::Fetched(id, result, info, from.bool()?)
            }
            4 => Order::Data(from.u32()?, bytes(from)?),
            5 => Order::End(from.u32()?, read_result(from, |_| Ok(()))?),
            6 => Order::Socket(from.u32()?, read_event(from)?),
            _ => return Err(Fault::Value("order")),
        }))
    }
}

/// Reads all of it.
fn whole<T>(bytes: &[u8], read: impl FnOnce(&mut Reader<'_>) -> Result<T, Fault>) -> Result<T, Fault> {
    let mut from = Reader::new(bytes);
    let value = read(&mut from)?;
    from.finish()?;
    Ok(value)
}

impl Report {
    /// `None` if it is longer than a report may be.
    /// The second is to be dropped once the bytes are sent, see [`Given`].
    pub fn pack(self, room: &ParcelRoom) -> Option<(Vec<u8>, Given)> {
        let (to, mut given) = (&mut Writer::default(), Given::default());
        match self {
            Report::Service(ServiceReport::Log(level, text)) => {
                to.u8(0);
                to.u8(code(&LEVELS, &level));
                say(to, &text);
            }
            Report::Service(ServiceReport::Error(e)) => {
                to.u8(1);
                to.u8(code(&ERRORS, &e.kind));
                [&e.message, &e.url, &e.stack].into_iter().for_each(|t| say(to, t));
                to.u32(e.line);
                to.u32(e.column);
            }
            Report::Service(ServiceReport::Fetch(what)) => {
                let (request, options) = *what;
                to.u8(2);
                to.u32(request.id);
                to.text(&request.url);
                to.text(&request.method);
                write_headers(to, &request.headers);
                to.option(request.body.as_deref(), Writer::text);
                to.u8(code(&MODES, &options.mode));
                to.u8(code(&CREDENTIALS, &options.credentials));
                to.u8(code(&REDIRECTS, &options.redirect));
                to.u8(code(&CACHES, &options.cache));
                to.text(&options.integrity);
                to.option(options.referrer.as_deref(), Writer::text);
                to.text(&options.referrer_policy);
                to.bool(options.keepalive);
                to.u32(options.fetch_event);
                to.option(options.body.as_deref(), Writer::bytes);
            }
            Report::Service(ServiceReport::Abort(id)) => {
                to.u8(3);
                to.u32(id);
            }
            Report::Service(ServiceReport::Need { kind, url }) => {
                to.u8(4);
                to.u8(code(&SCRIPTS, &kind));
                to.text(&url);
            }
            Report::Service(ServiceReport::Note(note)) if is_crowded(&note) => return None,
            Report::Service(ServiceReport::Note(note)) => {
                to.u8(5);
                write_note(to, note, room, &mut given);
            }
            Report::Service(ServiceReport::Ended) => to.u8(6),
            Report::Service(ServiceReport::Socket(order)) => {
                to.u8(9);
                // It would be refused there, and the process ended.
                if let SocketOrder::Open(r) = &order {
                    if r.protocols.len() > MAX_PROTOCOLS || r.protocols.iter().any(|p| p.len() > MAX_PROTOCOL) || r.url.len() > MAX_URL {
                        return None;
                    }
                }
                write_socket(to, order);
            }
            Report::Taken(id, bytes) => {
                to.u8(7);
                to.u32(id);
                to.u64(bytes);
            }
            Report::Busy(time) => {
                to.u8(8);
                to.u32(time);
            }
        }
        Some((std::mem::take(to).finish(), given)).filter(|(bytes, _)| bytes.len() <= MAX_NOTE)
    }

    /// `None` for a message that there is no room for.
    pub fn unpack(all: &[u8], room: &ParcelRoom) -> Result<Option<Report>, Fault> {
        whole(all, |from| Report::read(from, room))
    }

    fn read(from: &mut Reader<'_>, room: &ParcelRoom) -> Result<Option<Report>, Fault> {
        Ok(Some(Report::Service(match from.u8()? {
            0 => ServiceReport::Log(of(&LEVELS, from)?, said(from)?),
            1 => {
                let kind = of(&ERRORS, from)?;
                let (message, url, stack) = (said(from)?, said(from)?, said(from)?);
                ServiceReport::Error(JsError { kind, message, url, stack, line: from.u32()?, column: from.u32()? })
            }
            2 => {
                let request = FetchRequest {
                    id: from.u32()?,
                    url: text(from, MAX_URL)?,
                    method: text(from, MAX_TEXT)?,
                    headers: read_headers(from, MAX_TEXT)?,
                    body: from.option(|from| text(from, MAX_NOTE))?,
                    worker: None,
                };
                let options = FetchOptions {
                    mode: of(&MODES, from)?,
                    credentials: of(&CREDENTIALS, from)?,
                    redirect: of(&REDIRECTS, from)?,
                    cache: of(&CACHES, from)?,
                    integrity: text(from, MAX_TEXT)?,
                    referrer: from.option(|from| text(from, MAX_URL))?,
                    referrer_policy: text(from, MAX_TEXT)?,
                    keepalive: from.bool()?,
                    fetch_event: from.u32()?,
                    body: from.option(bytes)?,
                };
                if request.headers.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > MAX_URL {
                    return Err(Fault::Long("headers"));
                }
                ServiceReport::Fetch(Box::new((request, options)))
            }
            3 => ServiceReport::Abort(from.u32()?),
            4 => ServiceReport::Need { kind: of(&SCRIPTS, from)?, url: text(from, MAX_URL)? },
            5 => match read_note(from, room)? {
                Some(note) if is_brief(&note) => ServiceReport::Note(note),
                Some(_) => return Err(Fault::Long("note")),
                None => return Ok(None),
            },
            6 => ServiceReport::Ended,
            7 => return Ok(Some(Report::Taken(from.u32()?, from.u64()?))),
            8 => return Ok(Some(Report::Busy(from.u32()?))),
            9 => ServiceReport::Socket(read_socket(from)?),
            _ => return Err(Fault::Value("report")),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn there(report: ServiceReport) -> String {
        let said = format!("{report:?}");
        let room = ParcelRoom::default();
        let (bytes, _) = Report::Service(report).pack(&room).unwrap();
        // Cut off or with more behind it, it is no report.
        assert!(Report::unpack(&bytes[..bytes.len() - 1], &room).is_err());
        assert!(Report::unpack(&[bytes.as_slice(), &[1]].concat(), &room).is_err());
        let Some(Report::Service(back)) = Report::unpack(&bytes, &room).unwrap() else { panic!("something else") };
        assert_eq!(format!("{back:?}"), said);
        said
    }

    #[test]
    fn reports_come_as_they_were() {
        there(ServiceReport::Log(LogLevel::Warn, "x".into()));
        there(ServiceReport::Abort(9));
        there(ServiceReport::Need { kind: WorkerScriptKind::ModuleImport, url: "https://a.test/m.js".into() });
        there(ServiceReport::Error(JsError { kind: JsErrorKind::Exception, message: "m".into(), url: "u".into(), line: 1, column: 2, stack: "s".into() }));
        there(ServiceReport::Note(ServiceNote { body: Some(vec![1, 2]), ..ServiceNote::new("chunk", 4, vec!["t".into()]) }));
        let request = SocketRequest { id: 5, url: "wss://a.test/".into(), protocols: vec!["p".into()], worker: None };
        there(ServiceReport::Socket(SocketOrder::Open(request)));
        there(ServiceReport::Socket(SocketOrder::Send(5, SocketMessage::Binary(vec![1]))));
        there(ServiceReport::Socket(SocketOrder::Close(5, Some(1000), "r".into())));
        there(ServiceReport::Socket(SocketOrder::Drop(5)));
        let request = FetchRequest {
            id: 3,
            url: "https://a.test/".into(),
            method: "PUT".into(),
            headers: vec![("a".into(), "b".into())],
            body: Some("text".into()),
            worker: None,
        };
        let options = FetchOptions {
            mode: FetchMode::SameOrigin,
            credentials: FetchCredentials::Include,
            redirect: FetchRedirect::Manual,
            cache: FetchCache::OnlyIfCached,
            integrity: "i".into(),
            referrer: Some(String::new()),
            referrer_policy: "origin".into(),
            keepalive: true,
            fetch_event: 17,
            body: Some(vec![255]),
        };
        there(ServiceReport::Fetch(Box::new((request, options))));
        assert!(Report::unpack(&[99], &ParcelRoom::default()).is_err());
        assert!(Report::unpack(&[], &ParcelRoom::default()).is_err());
    }

    #[test]
    fn orders_come_as_they_were() {
        let room = ParcelRoom::default();
        let back = |order: Order| Order::unpack(&order.pack(&room).unwrap().0, &room).unwrap().unwrap();
        let source = WorkerSource { url: "https://a.test/sw.js".into(), mime: "text/javascript".into(), source: "0".into(), allow_eval: true };
        let begin = Beginning {
            jitless: true, module: false, source: source.clone(), about: vec!["1".into()], user_agent: "test".into(), languages: vec!["de".into()],
            shared: true, secure_creator: false,
        };
        let Order::Begin(b) = back(Order::Begin(begin)) else { panic!("something else") };
        assert!(b.shared);
        assert!(!b.secure_creator);
        assert_eq!(b.user_agent, "test");
        assert_eq!((b.jitless, b.module, b.source, b.about.len(), b.languages), (true, false, source.clone(), 1, vec!["de".to_owned()]));
        for event in [
            SocketEvent::Opened { protocol: "p".into(), extensions: String::new() },
            SocketEvent::Message(SocketMessage::Text("\u{e4}".into())),
            SocketEvent::Closed(SocketClose { code: Some(1000), reason: "r".into() }),
            SocketEvent::Failed("no".into()),
            SocketEvent::Sent(3),
        ] {
            let said = format!("{event:?}");
            assert!(matches!(back(Order::Socket(7, event)), Order::Socket(7, e) if format!("{e:?}") == said));
        }
        let Order::Script(kind, _, Ok(found)) = back(Order::Script(WorkerScriptKind::Import, "u".into(), Ok(source.clone()))) else { panic!("something else") };
        assert_eq!((kind, found), (WorkerScriptKind::Import, source));
        let answer = FetchResponse { status: 200, url: "u".into(), headers: vec![("k".into(), "v".into())], body: vec![1] };
        let info = Some(ResponseInfo { kind: ResponseKind::Cors, redirected: true });
        let Order::Fetched(5, Ok(found), i, true) = back(Order::Fetched(5, Ok(answer.clone()), info, true)) else { panic!("something else") };
        assert_eq!((found, i), (answer, info));
        assert!(matches!(back(Order::Data(6, vec![1, 2])), Order::Data(6, b) if b == [1, 2]));
        assert!(matches!(back(Order::End(6, Err("no".into()))), Order::End(6, Err(why)) if why == "no"));
        assert!(matches!(back(Order::End(6, Ok(()))), Order::End(6, Ok(()))));
    }
}
