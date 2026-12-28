//! Poll native sheets on the main thread. A single worker owns the HID channel,
//! even while waiting for the user. Closing the job disconnects any PIN waiter.
use super::{
    ctap::{self, Device},
    Request, Result, DENIED,
};
use crate::browser::{Browser, PageId};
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
    Done(Result<String>),
}
struct Key {
    usb: Usb,
    events: Sender<Event>,
    live: Arc<AtomicBool>,
    end: Instant,
}
impl Key {
    fn live(&self) -> bool {
        self.live.load(Ordering::Acquire) && Instant::now() < self.end
    }
}
impl Device for Key {
    fn exchange(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.usb.call(data, &|| self.live()).ok_or(DENIED)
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
        if let Some(usb) = Usb::open(nonce, &running) {
            return ctap::run(
                &request,
                &mut Key {
                    usb,
                    events,
                    live,
                    end,
                },
            );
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
    sheet: Option<Sheet>,
    pin: Option<Sender<Pin>>,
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
        if let Some(sheet) = &self.sheet {
            if let Some(answer) = sheet.poll() {
                let value = answer.ok_or(DENIED)?;
                self.sheet = None;
                if let Some(sender) = self.pin.take() {
                    sender.send(value).map_err(|_| DENIED)?;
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
                Prompt::Allow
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
        let Some(page) = self.is_at(index, loading, now) else {
            return self.answer_wish(index, loading, number, None);
        };
        let Ok(url) = lean_style::Url::parse(self.url()) else {
            return self.answer_wish(index, false, number, None);
        };
        if url.origin().ascii_serialization() != origin || self.security_key.is_some() {
            return self.answer_wish(index, false, number, None);
        }
        self.leave_fullscreen();
        if let Some(s) = self.shown_mut() {
            s.touched = None;
        }
        let request = match Request::parse(&origin, create, &text) {
            Ok(r) => r,
            Err(name) => return self.answer_wish(index, false, number, Some(name.into())),
        };
        if BUSY.swap(true, Ordering::AcqRel) {
            return self.answer_wish(index, false, number, None);
        }
        let action = if create {
            "Create a credential"
        } else {
            "Sign in"
        };
        let site = format!("{action} for {}\nRequested by {origin}", request.options.rp);
        self.security_key = Some(Job {
            page,
            number,
            site,
            end: now + Duration::from_millis(request.options.timeout),
            live: Arc::new(AtomicBool::new(true)),
            reservation: Arc::new(Reservation),
            request: Some(request),
            sheet: None,
            pin: None,
            events: None,
        });
    }

    /// Drive the active window's native USB security key prompt.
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
        let result = if active && (self.in_front || job.sheet.is_some() || job.request.is_none()) {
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
