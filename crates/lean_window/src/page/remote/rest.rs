//! A page in a process of its own that nobody looks at. The browser drops the
//! pictures of it at once, and the page process its caches; later it stops, when it is
//! asked to or by itself, and at last the process is ended. What is kept of it then is
//! what the browser knows (address, title, history, how far it was scrolled) and what
//! the page process says of its fields.
//!
//! The process is ended by dropping the page: it has a moment for its last words (`bye`),
//! but no say in that. All it can do is claim that something keeps it, as script of any page can by
//! playing something or leaving a request open.

use lean_ipc::rest::{Field, Order, Reply};

use super::*;

/// What the browser knows of that.
pub(super) struct Rest {
    /// The tab is in front.
    visible: bool,
    /// Only the latest request for this spell in the background counts.
    asked: Option<u64>,
    waiting: Option<u64>,
    frozen: bool,
    /// The figures may be others than those that were sent last, and since when.
    report: bool,
    reported: Option<Instant>,
    acted: Instant,
}

impl Rest {
    pub(super) fn new(visible: bool) -> Rest {
        Rest { visible, asked: None, waiting: None, frozen: false, report: true, reported: None, acted: Instant::now() }
    }

    /// The process may hold more or less than before.
    pub(super) fn changed(&mut self) {
        (self.report, self.acted) = (true, Instant::now());
    }

    pub(super) fn is_seen(&self) -> bool {
        self.visible
    }
}

impl Process {
    /// All that the process holds, as the system counts it.
    pub(super) fn bytes(&self) -> usize {
        lean_sys::footprint_of(self.helper.id()).map_or(0, |bytes| usize::try_from(bytes).unwrap_or(usize::MAX))
    }
}

impl Remote<'_> {
    /// The tab goes to the back or comes to the front. The page process hears of it
    /// by itself.
    pub(super) fn look(&mut self, visible: bool, post: &Post) {
        if std::mem::replace(&mut self.rest.visible, visible) == visible {
            return;
        }
        self.rest.asked = None;
        self.rest.waiting = None;
        self.rest.frozen = false;
        if visible {
            // There are no rows. The window asks for them once it looks.
            // The page process sends the layout again, with what does not scroll.
            self.scene.put_layers(&[], None);
            self.scene.announce();
            (post.waker)();
        } else {
            self.scene.clear();
            self.rows = Rows::default();
            self.pads.clear(&self.images);
            lean_sys::release_free_memory();
        }
        // What it holds is told as soon as it has done its part.
        self.rest.reported = None;
    }

    /// Fills in what the user had entered, if this is the page that he had entered it
    /// in: a page that was led elsewhere gets nothing of it.
    pub(super) fn fill(&mut self, asked: &str, forms: Vec<FormValue>) -> Result<(), String> {
        let fields: Vec<Field> = forms.into_iter().map(Field::from).collect();
        if fields.is_empty() || !is_same_document(asked, &self.url) || !lean_ipc::rest::fits(&fields) {
            return Ok(());
        }
        self.process.send(0, Down::Rest(Order::Fill(fields)))
    }

    /// Has the page stop, if it can.
    pub(super) fn freeze(&self, force: bool) -> Result<(), String> {
        self.process.send(0, Down::Rest(Order::Freeze { force }))
    }

    /// Asks what would be lost.
    pub(super) fn part(&mut self, number: u64) -> Result<(), String> {
        if self.rest.visible {
            return Ok(());
        }
        self.rest.asked = None;
        self.rest.waiting = Some(number);
        if !self.far.may_discard() && !self.rest.frozen {
            self.freeze(true)?;
        }
        self.check_rest()
    }

    /// The frame processes may answer after the page. Ask for the fields
    /// only once they agree, and check again when the fields arrive.
    pub(super) fn check_rest(&mut self) -> Result<(), String> {
        if self.rest.frozen {
            self.far.rest();
        }
        if let Some(number) = self.rest.waiting.filter(|_| self.far.may_discard()) {
            self.process.send(number, Down::Rest(Order::Part))?;
            self.rest.waiting = None;
            self.rest.asked = Some(number);
        }
        Ok(())
    }

    /// Has the processes of the page give back what they can make again.
    pub(super) fn relieve(&mut self, pressure: MemoryPressure) -> Result<(), String> {
        if pressure == MemoryPressure::None {
            return Ok(());
        }
        self.rest.changed();
        let critical = pressure == MemoryPressure::Critical;
        self.far.relieve(critical);
        self.process.send(0, Down::Rest(Order::Relieve { critical }))
    }

    /// Takes in what the page process says to these.
    pub(super) fn rested(&mut self, number: u64, reply: Reply, post: &Post) {
        self.rest.reported = None;
        match reply {
            Reply::Frozen(frozen) => {
                // A page that is seen does not stop, whatever its process says.
                if !self.rest.visible {
                    self.rest.frozen = frozen;
                    post.send(PageEvent::Frozen(frozen));
                }
            }
            // An answer to nothing is none: the tab would be dropped for it.
            Reply::Parting { hold, fields } => {
                if self.rest.asked != Some(number) {
                    return;
                }
                self.rest.asked = None;
                if !self.rest.visible && self.far.may_discard() {
                    post.send(PageEvent::Parting(number, hold.map(Hold::from), fields.into_iter().map(FormValue::from).collect()));
                }
            }
        }
    }

    /// Packs the pictures that nobody has needed for a moment. Returns when to look again.
    pub(super) fn rest_pictures(&mut self, now: Instant) -> Option<Instant> {
        self.far.rest_pictures(now).into_iter().chain(self.pads.rest(now)).min()
    }

    /// Sends what the processes of the page hold, if that may have changed, or says when
    /// to do so.
    pub(super) fn report(&mut self, post: &Post) -> Option<Instant> {
        if !self.rest.report {
            return None;
        }
        let now = Instant::now();
        let due = self.rest.reported.map(|last| report_due(last, self.rest.acted));
        if due.is_some_and(|at| at > now) {
            return due;
        }
        (self.rest.report, self.rest.reported) = (false, Some(now));
        let processes = self.process.bytes().saturating_add(self.far.bytes());
        post.send(PageEvent::Memory(PageMemory { processes, ..PageMemory::default() }));
        None
    }
}

/// Whether two addresses are the same but for the fragment.
fn is_same_document(a: &str, b: &str) -> bool {
    let whole = |url: &str| url.split_once('#').map_or(url.len(), |(before, _)| before.len());
    a.get(..whole(a)) == b.get(..whole(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_entered_is_for_the_same_document() {
        assert!(is_same_document("http://a.test/x#1", "http://a.test/x"));
        assert!(!is_same_document("http://a.test/x", "http://b.test/x"));
        assert!(!is_same_document("http://a.test/x", "http://a.test/xy"));
    }
}
