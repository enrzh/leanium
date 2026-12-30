//! Poll native sheets on the main thread. A single worker owns the HID channel,
//! even while waiting for the user. Closing the job disconnects any PIN waiter.
use super::{
    ctap::{self, Device},
    passkey::{Native, Offer},
    Request, Result, DENIED,
};
use crate::browser::{Browser, PageId};
use lean_sys::passkey::{access, Access};
use lean_sys::security_key::{Prompt, Sheet, Usb};
use ring::rand::{SecureRandom, SystemRandom};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender, TryRecvError},
    Arc,
};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

type Pin = Zeroizing<String>;

enum Event {
    Pin(Sender<Pin>),
    Account(Vec<String>, Sender<Pin>),
    Done(Result<String>),
}
struct Key {
    usb: Usb,
    events: Sender<Event>,
    live: Arc<AtomicBool>,
    end: Instant,
    selecting: Option<Arc<AtomicBool>>,
}
impl Key {
    fn live(&self) -> bool {
        self.live.load(Ordering::Acquire)
            && Instant::now() < self.end
            && self
                .selecting
                .as_ref()
                .is_none_or(|s| !s.load(Ordering::Acquire))
    }
}
impl Device for Key {
    fn exchange(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.usb.call(data, &|| self.live()).ok_or(DENIED)
    }
    fn choose(&mut self, names: Vec<String>) -> Result<usize> {
        let (send, recv) = mpsc::channel();
        self.events
            .send(Event::Account(names, send))
            .map_err(|_| DENIED)?;
        recv.recv_timeout(self.end.saturating_duration_since(Instant::now()))
            .map_err(|_| DENIED)?
            .parse()
            .map_err(|_| DENIED)
    }
    fn pin(&mut self) -> Result<Pin> {
        let (send, recv) = mpsc::channel();
        self.events.send(Event::Pin(send)).map_err(|_| DENIED)?;
        recv.recv_timeout(self.end.saturating_duration_since(Instant::now()))
            .map_err(|_| DENIED)
    }
}

fn perform(
    request: Request,
    events: Sender<Event>,
    live: Arc<AtomicBool>,
    end: Instant,
) -> Result<String> {
    let running = || live.load(Ordering::Acquire) && Instant::now() < end;
    while running() {
        let mut nonce = [0; 8];
        SystemRandom::new().fill(&mut nonce).map_err(|_| DENIED)?;
        if let Some(keys) = Usb::open(nonce, &running) {
            // Race only presence tests. No candidate can ask for a PIN.
            let selected = Arc::new(AtomicBool::new(false));
            let mut workers = Vec::new();
            let multiple = keys.len() > 1;
            for usb in keys {
                let won = selected.clone();
                let mut key = Key {
                    usb,
                    events: events.clone(),
                    live: live.clone(),
                    end,
                    selecting: Some(won.clone()),
                };
                if !multiple {
                    let info = ctap::select(&mut key, false)?;
                    return ctap::run_selected(&request, &mut key, info);
                }
                if let Ok(worker) =
                    std::thread::Builder::new().spawn(lean_sys::same_job(move || {
                        let info = ctap::select(&mut key, true).ok()?;
                        if won.swap(true, Ordering::AcqRel) {
                            return None;
                        }
                        key.selecting = None;
                        Some((key, info))
                    }))
                {
                    workers.push(worker);
                }
            }
            let mut winner = None;
            for worker in workers {
                if let Ok(Some(key)) = worker.join() {
                    winner = Some(key);
                }
            }
            let (mut key, info) = winner.ok_or(DENIED)?;
            return ctap::run_selected(&request, &mut key, info);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(DENIED)
}

// Shared by all windows. Keep the reservation until both the worker and UI have stopped.
static BUSY: AtomicBool = AtomicBool::new(false);
struct Reservation;
impl Drop for Reservation {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

pub(in crate::browser) struct Job {
    page: PageId,
    number: u32,
    site: String,
    end: Instant,
    live: Arc<AtomicBool>,
    reservation: Arc<Reservation>,
    request: Option<Request>,
    offer: Offer,
    native: Option<Native>,
    sheet: Option<Sheet>,
    pin: Option<Sender<Pin>>,
    accounts: Option<Vec<String>>,
    events: Option<Receiver<Event>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

impl Job {
    fn step(&mut self, window: &winit::window::Window) -> Result<Option<String>> {
        if Instant::now() >= self.end {
            return Err(DENIED);
        }
        if let Some(native) = &mut self.native {
            return native.step(self.request.as_ref().ok_or(DENIED)?, window);
        }
        if let Some(sheet) = &self.sheet {
            if let Some(answer) = sheet.poll() {
                let value = answer.ok_or(DENIED)?;
                self.sheet = None;
                if let Some(sender) = self.pin.take() {
                    self.accounts = None;
                    sender.send(value).map_err(|_| DENIED)?;
                } else if self.offer.select_native(&value)? {
                    self.native = Some(Native::default());
                } else {
                    let request = self.request.take().ok_or(DENIED)?;
                    let (send, recv) = mpsc::channel();
                    let (reservation, live, end) =
                        (self.reservation.clone(), self.live.clone(), self.end);
                    std::thread::Builder::new()
                        .name("security-key".into())
                        .spawn(lean_sys::same_job(move || {
                            let _reservation = reservation;
                            let result = perform(request, send.clone(), live, end);
                            let _ = send.send(Event::Done(result));
                        }))
                        .map_err(|_| DENIED)?;
                    self.events = Some(recv);
                }
                return Ok(None);
            }
        }
        if self.sheet.is_none() && !Sheet::ready(window).ok_or(DENIED)? {
            return Ok(None);
        }
        if let Some(events) = &self.events {
            match events.try_recv() {
                Ok(Event::Done(result)) => return result.map(Some),
                Ok(Event::Account(names, sender)) => {
                    self.sheet = None;
                    self.accounts = Some(names);
                    self.pin = Some(sender);
                    return Ok(None);
                }
                Ok(Event::Pin(sender)) => {
                    self.sheet = None;
                    self.pin = Some(sender);
                    return Ok(None);
                }
                Err(TryRecvError::Disconnected) => return Err(DENIED),
                Err(TryRecvError::Empty) => (),
            }
        }
        if self.sheet.is_none() {
            let prompt = if self.request.is_some() {
                self.offer.prompt()
            } else if let Some(names) = &self.accounts {
                Prompt::Account(names)
            } else if self.pin.is_some() {
                Prompt::Pin
            } else {
                Prompt::Touch
            };
            self.sheet = Some(Sheet::show(window, &self.site, prompt).ok_or(DENIED)?);
        }
        Ok(None)
    }
}

impl Browser {
    pub(in crate::browser) fn heed_key(
        &mut self,
        index: usize,
        loading: bool,
        number: u32,
        origin: String,
        create: bool,
        options: Option<String>,
        cross: bool,
        now: Instant,
    ) {
        let Some(text) = options else {
            let page = self
                .tabs
                .get(index)
                .and_then(|t| t.shown.as_ref())
                .map(|s| s.page.id);
            self.security_key
                .take_if(|job| !loading && Some(job.page) == page && job.number == number);
            return;
        };
        let Some(page) = self.focused_page(index, loading) else {
            return self.answer_wish(index, loading, number, None);
        };
        let Ok(url) = lean_style::Url::parse(self.url()) else {
            return self.answer_wish(index, false, number, None);
        };
        let top = url.origin().ascii_serialization();
        if (!cross && top != origin)
            || (cross && create && self.is_at(index, loading, now).is_none())
        {
            return self.answer_wish(index, false, number, None);
        }
        let available = || {
            if cross
                || self.is_private()
                || self.options.local_only
                || url.scheme() != "https"
                || super::rp_id(&origin, "").is_err()
            {
                Access::None
            } else {
                access()
            }
        };
        if !create && text == "passkey-capabilities" {
            let status = match available() {
                Access::Allowed { configured: true } => Some("configured".into()),
                Access::Allowed { configured: false } => Some("authorized".into()),
                _ => None,
            };
            return self.answer_wish(index, false, number, status);
        }
        if self.security_key.is_some() {
            return self.answer_wish(index, false, number, None);
        }
        let request =
            match Request::from_document(&origin, create, &text, cross.then_some(top.as_str())) {
                Ok(r) => r,
                Err(name) => return self.answer_wish(index, false, number, Some(name.into())),
            };
        let Ok(offer) = request.offer(available()) else {
            return self.answer_wish(index, false, number, None);
        };
        self.leave_fullscreen();
        if BUSY.swap(true, Ordering::AcqRel) {
            return self.answer_wish(index, false, number, None);
        }
        let mut site = request.prompt(offer != Offer::Usb);
        if cross {
            site.push_str(&format!("\nEmbedded by {top}"));
        }
        self.security_key = Some(Job {
            page,
            number,
            site,
            end: now + Duration::from_millis(request.options.timeout),
            live: Arc::new(AtomicBool::new(true)),
            reservation: Arc::new(Reservation),
            request: Some(request),
            offer,
            native: None,
            sheet: None,
            pin: None,
            accounts: None,
            events: None,
        });
    }

    /// Drive the active window's WebAuthn prompt.
    pub fn tend_security_key(&mut self, window: &winit::window::Window, now: Instant) {
        let Some(mut job) = self.security_key.take() else {
            return;
        };
        let Some(index) = self
            .tabs
            .iter()
            .position(|t| t.shown.as_ref().is_some_and(|s| s.page.id == job.page))
        else {
            return;
        };
        let active = index == self.active && self.tabs[index].loading.is_none() && now < job.end;
        let result = if active
            && (self.in_front
                || job.sheet.is_some()
                || job.request.is_none()
                || job.native.is_some())
        {
            job.step(window)
        } else {
            Err(DENIED)
        };
        match result {
            Ok(None) => self.security_key = Some(job),
            Ok(Some(text)) => self.answer_wish(index, false, job.number, Some(text)),
            Err(name) => self.answer_wish(index, false, job.number, Some(name.into())),
        }
    }
}
