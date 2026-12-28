//! What a page has of a context: it collects calls, sends them, and waits for answers.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use lean_ipc::gl::{Extra, Look, News, Order, Reply, Step, FULL, MAX_DATA, MAX_INLINE, MAX_NUMBERS, MAX_PIECE, MAX_STEPS};
use lean_paint::webgl::{Answer, Call, Data};
use lean_sys::Sheet;

use crate::office::{Office, LONGEST};
use crate::own::Own;
use crate::record::{asks, size_of, wants};
use crate::{available, cost, far, CONTEXT_LOST, INVALID_VALUE, OUT_OF_MEMORY};

/// What may be under way before this waits, see [`cost`].
const WINDOW: usize = 16 << 20;
/// The browser says when something takes too long. This is for the case that it does not.
const PATIENCE: Duration = LONGEST.saturating_add(Duration::from_secs(30));

/// News with the number of the order.
pub(crate) type Told = (u64, News, Option<OwnedFd>);

enum Way {
    /// In the browser.
    Own(Own),
    /// In the process of a page.
    Far(far::Line),
    Closed,
}

/// A WebGL context.
pub struct Context {
    way: Way,
    news: Receiver<Told>,
    /// Of the last order.
    number: u64,
    /// Calls that are not sent yet, and how many bytes they are.
    steps: Vec<Step>,
    held: usize,
    /// What each order under way costs, and all of them.
    under: VecDeque<usize>,
    waiting: usize,
    size: [u32; 2],
    bytes: usize,
    sheet: Option<Sheet>,
    /// Shown and not yet painted.
    shown: bool,
    pending_picture: bool,
    /// The context is of no use any more. It still answers unless it is gone.
    lost: bool,
    gone: bool,
    trouble: bool,
    /// Of one that is gone.
    errors: Vec<u32>,
}

/// The drawing buffer as a canvas shows it.
pub struct Frame<'a> {
    /// Its width.
    pub width: u32,
    /// Its height.
    pub height: u32,
    /// Whether the colors are multiplied by alpha already.
    pub premultiplied: bool,
    sheet: &'a Sheet,
}

impl Frame<'_> {
    /// Copies the beginning of a row, the highest is 0. False if there is none. Another process can write there at any time: the colors may be
    /// any.
    pub fn row(&self, y: usize, into: &mut [u8]) -> bool {
        let (width, height) = (self.width as usize, self.height as usize);
        into.len() <= width * 4 && y < height && self.sheet.read((height - 1 - y) * width * 4, into)
    }
}

impl Context {
    /// Opens one for a document of this site ("" for all with an opaque origin). In the process of a page the browser knows
    /// the site better. This waits until the process with the graphics processor runs.
    pub fn open(width: u32, height: u32, look: Look, site: &str) -> Option<Context> {
        if !available() {
            return None;
        }
        Context::with(width, height, look, site, None)
    }

    /// The same, in this office if there is one.
    pub(crate) fn with(width: u32, height: u32, look: Look, site: &str, office: Option<Office>) -> Option<Context> {
        let (tell, news) = mpsc::channel::<Told>();
        let size = [width, height];
        let way = match (office, far::is_connected()) {
            (None, true) => Way::Far(far::Line::open(size, look, 1, tell)?),
            (office, _) => {
                // Nobody hears it when the context is gone.
                let tell = Box::new(move |number, news, file| drop(tell.send((number, news, file))));
                Way::Own(Own::open(office.unwrap_or_else(Office::get), size, look, site, 1, tell)?)
            }
        };
        let mut context = Context {
            way,
            news,
            number: 1,
            steps: Vec::new(),
            held: 0,
            under: VecDeque::from([0]),
            waiting: 0,
            size: [1, 1],
            bytes: 0,
            sheet: None,
            shown: false,
            pending_picture: false,
            lost: false,
            gone: false,
            trouble: false,
            errors: Vec::new(),
        };
        match context.wait(1) {
            Some(News::Opened(size)) => context.size = size,
            _ => return None,
        }
        Some(context)
    }

    /// The size of the drawing buffer.
    pub fn size(&self) -> (u32, u32) {
        (self.size[0], self.size[1])
    }

    /// Whether the context is of no use any more, as far as is known here.
    pub fn is_lost(&self) -> bool {
        self.lost || self.gone
    }

    /// Picks up loss notifications even for a canvas that has stopped drawing.
    /// No synchronous question is outstanding between calls.
    pub fn poll_loss(&mut self) -> bool {
        while !self.gone {
            match self.news.try_recv() {
                Ok(told) => drop(self.hear(told)),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.end(),
            }
        }
        self.is_lost()
    }

    /// Whether that was the fault of its site, or trouble with its work.
    pub fn had_trouble(&self) -> bool {
        self.trouble
    }

    /// Bytes that it holds, about.
    pub fn bytes(&self) -> usize {
        self.bytes.saturating_add(self.held).saturating_add(self.sheet.as_ref().map_or(0, Sheet::len))
    }

    /// Does what a call asks for, now or a little later. What is wrong with it waits for `getError`.
    pub fn call(&mut self, call: Call, numbers: &[f64], data: Data) -> Answer {
        if self.gone {
            return self.after(call, numbers);
        }
        if call == Call::lose {
            // Close even the drawing buffer. Keep only the local loss/error
            // state for script until restoration opens a new context.
            self.end();
            return Answer::None;
        }
        let size = match &data {
            Data::None => 0,
            Data::Bytes(b) => b.len(),
            Data::Text(t) => t.len(),
        };
        let step = if numbers.len() > MAX_NUMBERS {
            Step { call: Call::fail as u16, numbers: vec![INVALID_VALUE.into()], extra: Extra::None }
        } else if size > MAX_DATA || size > MAX_INLINE && matches!(data, Data::Text(_)) {
            Step { call: Call::fail as u16, numbers: vec![OUT_OF_MEMORY.into()], extra: Extra::None }
        } else {
            let extra = match data {
                Data::None => Extra::None,
                Data::Text(text) => Extra::Text(text),
                Data::Bytes(bytes) if size <= MAX_INLINE => Extra::Bytes(bytes),
                Data::Bytes(bytes) => {
                    self.flush();
                    self.order(Order::Long(size as u32));
                    bytes.chunks(MAX_PIECE).for_each(|piece| self.order(Order::Data(piece.to_vec())));
                    Extra::Sent
                }
            };
            Step { call: call as u16, numbers: numbers.to_vec(), extra }
        };
        if asks(call, numbers) {
            self.flush();
            self.order(Order::Ask(step));
            return self.answer(call, wants(call, numbers, size).unwrap_or(0));
        }
        self.held += step.size();
        self.steps.push(step);
        // `flush` of script, or enough of them.
        if call == Call::sync || self.held >= FULL || self.steps.len() >= MAX_STEPS {
            self.flush();
        }
        Answer::None
    }

    /// What was drawn since the last call, if it is anything new.
    pub fn show(&mut self) -> Option<Frame<'_>> {
        self.flush();
        self.order(Order::Show);
        let reply = self.wait(self.number);
        self.pending_picture = matches!(reply, Some(News::Retry));
        let Some(News::Shown { size: [width, height], premultiplied }) = reply else { return None };
        let sheet = self.sheet.as_ref()?;
        self.shown = true;
        Some(Frame { width, height, premultiplied, sheet })
    }

    /// Whether the last presentation failed with a picture still to be copied.
    pub fn pending_picture(&self) -> bool {
        self.pending_picture && !self.is_lost()
    }

    /// The page was painted with what [`show`](Self::show) returned.
    pub fn painted(&mut self) {
        if std::mem::take(&mut self.shown) {
            self.flush();
            self.order(Order::Painted);
        }
    }

    /// Sends the calls that wait here.
    fn flush(&mut self) {
        if !self.steps.is_empty() {
            self.held = 0;
            let steps = std::mem::take(&mut self.steps);
            self.order(Order::Steps(steps));
        }
    }

    fn order(&mut self, order: Order) {
        // What has come in the meantime.
        self.poll_loss();
        let cost = cost(&order);
        while !self.gone && self.waiting > 0 && self.waiting + cost > WINDOW {
            self.next();
        }
        if self.gone {
            return;
        }
        self.number += 1;
        self.under.push_back(cost);
        self.waiting += cost;
        let sent = match &mut self.way {
            Way::Own(own) => own.send(self.number, order).is_ok(),
            Way::Far(line) => line.send(self.number, order),
            Way::Closed => false,
        };
        if !sent {
            self.end();
        }
    }

    /// The answer to the last order.
    fn answer(&mut self, call: Call, most: usize) -> Answer {
        let mut bytes = Vec::new();
        loop {
            match self.next() {
                Some((number, News::Piece(piece))) if number == self.number && piece.len() <= most - bytes.len() => bytes.extend_from_slice(&piece),
                Some((number, News::Answer(reply))) if number == self.number => {
                    return match reply {
                        Reply::None => Answer::None,
                        Reply::Bool(v) => Answer::Bool(v),
                        Reply::Number(v) => Answer::Number(v),
                        Reply::Numbers(v) => {
                            if let (Call::resize, Some(size)) = (call, size_of(&v)) {
                                self.size = size;
                            }
                            Answer::Numbers(v)
                        }
                        Reply::Text(v) => Answer::Text(v),
                        Reply::Info(name, size, kind) => Answer::Info(name, size, kind),
                        Reply::Sent => Answer::Bytes(bytes),
                    };
                }
                Some(_) => {}
                None => return self.after(call, &[]),
            }
        }
    }

    /// Waits for the news about an order that are not pieces.
    fn wait(&mut self, number: u64) -> Option<News> {
        while let Some((about, news)) = self.next() {
            if about == number && !matches!(news, News::Lost(_) | News::Memory(_)) {
                return Some(news);
            }
        }
        None
    }

    /// Waits for the next news. `None` once the context is gone.
    fn next(&mut self) -> Option<(u64, News)> {
        if self.gone {
            return None;
        }
        match self.news.recv_timeout(PATIENCE) {
            Ok(told) => self.hear(told),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                self.end();
                None
            }
        }
    }

    /// Notes what the news mean here.
    fn hear(&mut self, (number, news, file): Told) -> Option<(u64, News)> {
        match &news {
            News::Closed(trouble) => {
                self.trouble |= *trouble;
                self.end();
                return None;
            }
            News::Lost(trouble) => {
                self.lost = true;
                self.trouble |= *trouble;
            }
            News::Memory(length) => self.sheet = file.and_then(|file| Sheet::open(&file, *length as usize).ok()),
            News::Busy | News::Piece(_) => {}
            News::Done(_) | News::Opened(_) | News::Refused | News::Answer(_) | News::Shown { .. } | News::Nothing | News::Retry => {
                if let News::Done(bytes) = news {
                    self.bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
                }
                self.waiting -= self.under.pop_front().unwrap_or(0).min(self.waiting);
            }
        }
        Some((number, news))
    }

    /// The context is gone with its process.
    fn end(&mut self) {
        if !std::mem::replace(&mut self.gone, true) {
            // Release the page's slot even if script keeps the lost object.
            self.way = Way::Closed;
            self.news = mpsc::channel().1;
            self.errors = vec![CONTEXT_LOST];
            self.steps = Vec::new();
            self.sheet = None;
            (self.held, self.bytes, self.waiting) = (0, 0, 0);
        }
    }

    /// What a context says that is gone.
    fn after(&mut self, call: Call, numbers: &[f64]) -> Answer {
        match call {
            Call::getError => Answer::Number(if self.errors.is_empty() { 0 } else { self.errors.remove(0) }.into()),
            Call::fail => {
                let error = numbers.first().map_or(0, |e| *e as u32);
                if !self.errors.contains(&error) && self.errors.len() < 8 {
                    self.errors.push(error);
                }
                Answer::None
            }
            _ => Answer::None,
        }
    }
}
