//! What a page process asks of the user or of the browser, see
//! [`lean_ipc::favor`], and what became of it.
//!
//! | asked for            | only if                                            |
//! |----------------------|----------------------------------------------------|
//! | list of a `<select>` | the user has just pressed something in the page    |
//! | files                | the same, once for each press                      |
//! | bytes of a file      | the user has chosen that file for this page        |
//! | a form with files    | the same, for each of them                         |
//! | saving an address    | it is of the origin of the document, or `data:`, and no sandbox forbids it |
//! | saving bytes         | no sandbox forbids it, as for the one above        |
//! | saving a PDF         | the user prints, or as for other bytes             |
//! | showing bytes        | their address (`blob:`) is of the origin of the document; in a new tab, if no sandbox forbids it and the user has just pressed something |
//! | results of a search  | the user searches the page                         |
//! | dialogs of scripts   | no other is open, the document is of the origin of the page, and no sandbox forbids it |
//! | the one before the page is left | the browser wants to leave it, and the user has used it |
//!
//! The origin and the sandbox are those of the document that asks, which may be in
//! a frame. The process may name any of its own documents: all are of one site.
//! For files that the user chooses no sandbox counts, so a frame gets them as the
//! page does.
//!
//! The process of far frames has a desk of its own, and gets less: whatever it asks for
//! needs a press in one of its frames, as the browser has passed it on. That also goes
//! for dialogs and for all that is to be saved, see `far::favors`.
//!
//! What is saved without a press waits for the user in the list of downloads. That
//! list also says what was too large or could not be read.
//!
//! Whether the user has pressed something is what the browser has seen, not
//! what the page says. Paths stay here.

use std::collections::HashMap;

use lean_ipc::drag::MAX_INSIDE;
use lean_ipc::favor::{Ask, Deed, Favor, List, Picked, Post, Question, Reply, Saved, MAX_FILES};
use lean_ipc::frame_want::FIRST;
use lean_shell::dialogs::DialogKind;
use lean_shell::download::{Answer, Offer, Save};
use lean_shell::session::{Found, PickedFile, Popup, FOR_HANDLE};

use super::*;
use crate::favors::{self, MAX_FILE};

/// Most files that one page may read at a time. No more can be chosen then.
const MAX_KEPT: usize = 10_000;

/// Most bytes of a file that the user has not asked for: it waits in memory.
const MAX_UNASKED: usize = 16 << 20;
/// So long a page may take to print.
const PRINTING: Duration = Duration::from_secs(120);
/// Most files that have arrived and are not looked at yet.
const MAX_DONE: usize = 16;

/// Files that the page asks the user for.
struct Asked {
    /// The browser's number for the question, and the one of the page process.
    number: u64,
    theirs: u64,
    /// The far frame that it is about, by its room; 0 for the page.
    about: u64,
    multiple: bool,
    folder: bool,
}

/// A file that the page has made.
struct Made {
    job: Option<u64>,
    name: String,
    mime: String,
    /// The document that has made it.
    by: u32,
    /// How many bytes are still to come.
    left: u64,
    /// Else it is too much, and dropped.
    kept: bool,
    /// It is too much by itself.
    large: bool,
    /// The press that it is for, in a far frame.
    touched: Option<Instant>,
    /// It is to be shown.
    page: Option<Page>,
    /// It is the body of this form, and no file.
    form: Option<Post>,
    bytes: Vec<u8>,
    /// So many of the links that wait came before it.
    behind: usize,
}

impl Made {
    /// It leads the tab of the page elsewhere.
    fn leaves(&self) -> bool {
        self.page.as_ref().is_some_and(|p| !p.new_tab) || self.form.as_ref().is_some_and(|f| !f.new_tab)
    }
}

/// Where a page is to be shown that script has made.
struct Page {
    url: String,
    new_tab: bool,
    replace: bool,
}

/// A file that is not saved.
struct Lost {
    name: String,
    by: u32,
    why: &'static str,
}

const LARGE: &str = "Not saved: larger than 128 MB";
const CROWDED: &str = "Not saved: too much from this page at once";
const UNASKED: &str = "Not saved: too large without a click";
const UNFIT: &str = "Not saved: the link is damaged";

/// What is open between a page process and the user.
#[derive(Default)]
pub(super) struct Desk {
    asked: Option<Asked>,
    /// The files that the user has chosen for this page.
    files: HashMap<u64, PickedFile>,
    /// The file that arrives, and those that have.
    coming: Option<Made>,
    made: Vec<Made>,
    /// Links to addresses that the page has clicked and that wait to be heard, since the
    /// browser waited for something else when they came.
    links: usize,
    /// Those that will not come, no more than [`MAX_DONE`].
    lost: Vec<Lost>,
    /// When the user has asked for a PDF of the page that is not here yet.
    printing: Option<(u64, Instant)>,
    print_result: Option<Update>,
    /// It is that of far frames, and nothing is saved without a press.
    pub(super) is_strict: bool,
    /// The press that the next file is for, in a far frame.
    pub(super) press: Option<Instant>,
}

impl Desk {
    /// Takes in a part of a file that the page has made.
    pub(super) fn save(&mut self, saved: Saved) -> Result<(), String> {
        let mut made = match (saved, self.coming.take()) {
            (Saved::Page { url, mime, length, by, new_tab, replace }, None) => {
                self.press = None;
                let page = Some(Page { url, new_tab, replace });
                let kept = !self.is_strict && self.has_room(length);
                // The page that the last one leads to counts, as with other addresses.
                if kept && !new_tab {
                    self.made.retain(|m| !m.leaves());
                }
                Made { job: None, name: String::new(), mime, by, left: length, kept, large: false, touched: None, page, form: None, bytes: Vec::new(), behind: 0 }
            }
            // From a far frame only with a press, as all that it has to say to the tab.
            (Saved::Form { post, length }, None) => {
                let touched = self.press.take();
                let kept = (touched.is_some() || !self.is_strict) && self.has_room(length.into());
                if kept && !post.new_tab {
                    self.made.retain(|m| !m.leaves());
                }
                Made { job: None, name: String::new(), mime: String::new(), by: post.by, left: length.into(), kept, large: false, touched, page: None, form: Some(post), bytes: Vec::new(), behind: 0 }
            }
            (Saved::PrintFailed { job, why }, None) => {
                self.print_failed(job, why);
                return Ok(());
            }
            (Saved::Printed { job, name, length }, None) => {
                let kept = self.is_printing(job) && self.has_room(length);
                Made { job: Some(job), name, mime: "application/pdf".into(), by: FIRST, left: length, kept, large: false,
                    touched: None, page: None, form: None, bytes: Vec::new(), behind: 0 }
            }
            (Saved::Head { name, mime, length, by }, None) => {
                let touched = self.press.take();
                let may = touched.is_some() || !self.is_strict;
                let kept = may && self.has_room(length);
                let large = length > MAX_FILE as u64;
                Made { job: None, name, mime, by, left: length, kept, large, touched, page: None, form: None, bytes: Vec::new(), behind: 0 }
            }
            (Saved::Piece(bytes), Some(mut made)) => {
                made.left = made.left.checked_sub(bytes.len() as u64).ok_or("a file is longer than it said")?;
                if made.kept {
                    made.bytes.extend(bytes);
                }
                made
            }
            (Saved::Lost { name, by, large }, None) => {
                if self.press.take().is_none() && self.is_strict {
                    return Ok(());
                }
                self.lose(name, by, if large { LARGE } else { UNFIT });
                return Ok(());
            }
            _ => return Err("parts of files out of order".into()),
        };
        if made.left > 0 {
            self.coming = Some(made);
        } else if let Some(job) = made.job {
            if made.kept {
                self.printed(job, made.name, Some(made.bytes));
            } else {
                self.print_failed(job, CROWDED.into());
            }
        } else if made.kept {
            made.bytes.shrink_to_fit();
            made.behind = self.links;
            self.made.push(made);
        } else if made.page.is_none() && made.form.is_none() && (made.touched.is_some() || !self.is_strict) {
            self.lose(made.name, made.by, if made.large { LARGE } else { CROWDED });
        }
        Ok(())
    }

    /// A link to an address has to wait. The files that arrive now were made after it.
    pub(super) fn link_waits(&mut self) {
        self.links += 1;
    }

    /// A link to an address was heard, one that has waited if there are any.
    pub(super) fn link_heard(&mut self) {
        self.links = self.links.saturating_sub(1);
        self.made.iter_mut().for_each(|m| m.behind = m.behind.saturating_sub(1));
    }

    /// Takes what no link that waits comes before.
    fn ready(&mut self) -> Vec<Made> {
        let (ready, rest) = std::mem::take(&mut self.made).into_iter().partition(|m| m.behind == 0);
        self.made = rest;
        ready
    }

    /// Whether so many bytes more may wait here.
    fn has_room(&self, length: u64) -> bool {
        let held: usize = self.made.iter().map(|m| m.bytes.len()).sum();
        self.made.len() < MAX_DONE && usize::try_from(length).is_ok_and(|l| l <= MAX_FILE.saturating_sub(held))
    }

    /// Whether the user waits for a PDF of the page.
    pub(super) fn is_printing(&self, job: u64) -> bool {
        self.printing.is_some_and(|(id, at)| id == job && at.elapsed() < PRINTING)
    }

    fn print_failed(&mut self, job: u64, why: String) {
        if job == 0 && !self.is_strict {
            self.lose("page.pdf".into(), FIRST, "Could not print the page");
        } else if self.printing.take_if(|(id, _)| *id == job).is_some() {
            self.print_result = Some(Update::Printed(job, Save::Failed { name: "page.pdf".into(), why }));
        }
    }

    /// Both process-generated and browser-composited files end here.
    pub(super) fn printed(&mut self, job: u64, name: String, file: Option<Vec<u8>>) {
        let Some(bytes) = file else { return self.print_failed(job, "Could not compose the printed page".into()) };
        if !self.has_room(bytes.len() as u64) {
            return self.print_failed(job, CROWDED.into());
        }
        let mime = "application/pdf".to_owned();
        if job == 0 {
            self.made.push(Made { job: None, name, mime, by: FIRST, left: 0, kept: true, large: false, touched: None, page: None, form: None, bytes, behind: 0 });
        } else if let Some((_, at)) = self.printing.take_if(|(id, _)| *id == job) {
            let answer = Answer::of(&name, &mime, bytes, Some(at));
            self.print_result = Some(Update::Printed(job, Save::Take(Offer::from(answer))));
        }
    }

    fn lose(&mut self, name: String, by: u32, why: &'static str) {
        if self.lost.len() < MAX_DONE {
            self.lost.push(Lost { name, by, why });
        }
    }

    /// Takes files that the user has chosen, and says what the page may know. Of a `folder` that he
    /// was asked for the first path is that of the folder, and the others are in it.
    fn take(&mut self, paths: &[std::path::PathBuf], multiple: bool, folder: bool) -> Vec<Picked> {
        let most = if multiple { MAX_FILES } else { 1 };
        let files = if folder { PickedFile::all_of(paths.to_vec()) } else { paths.iter().take(most).cloned().map(PickedFile::new).collect() };
        self.tell(files, most)
    }

    /// The page can read these from now on, as far as there is room.
    fn tell(&mut self, files: Vec<PickedFile>, most: usize) -> Vec<Picked> {
        let room = MAX_KEPT.saturating_sub(self.files.len());
        let mut told = Vec::new();
        for file in files.into_iter().take(most.min(room)) {
            let number = next_id();
            told.push(picked(number, &file));
            self.files.insert(number, file);
        }
        if !Deed::files_fit(&told) {
            for file in told.drain(..) {
                self.files.remove(&file.number);
            }
        }
        told
    }

    /// The one that the page wants to read by its handle, maybe not for the first time.
    fn take_handled(&mut self, paths: &[std::path::PathBuf]) -> Vec<Picked> {
        let Some(file) = paths.first().map(|p| PickedFile::new(p.clone())) else { return Vec::new() };
        // One that is not there has no size, and is not for the page.
        if file.size().is_err() {
            return Vec::new();
        }
        match self.files.iter().find(|(_, f)| **f == file) {
            Some((&number, _)) => vec![picked(number, &file)],
            None => {
                // What the page knew of it before cannot be read any more, and would only take up room.
                self.files.retain(|_, f| f.path() != file.path() || f.size().is_ok());
                self.take(paths, false, false)
            }
        }
    }

    /// The same for files that he has dropped on it, which it can read from now on.
    pub(super) fn drop_files(&mut self, files: &[PickedFile]) -> Vec<PickedFile> {
        let told = self.tell(files.to_vec(), MAX_INSIDE).into_iter();
        told.map(|f| PickedFile::handed(f.number, f.name, f.size, f.modified)).collect()
    }

    /// Bytes of a file, if the page has it and it is still the same.
    fn bytes(&self, file: u64, start: u64, length: u32) -> Option<Vec<u8>> {
        let file = self.files.get(&file)?;
        // Nothing is taken for what is not there.
        let end = start.checked_add(u64::from(length))?;
        if file.size().ok()? < end {
            return None;
        }
        let mut bytes = vec![0; length as usize];
        file.read_at(start, &mut bytes).ok().map(|()| bytes)
    }

    /// The files of a form in their places; `None` if one of them is not of
    /// this page. That the places are in order was looked at when it arrived.
    fn placed(&self, files: &[(u32, u64)]) -> Option<Vec<(usize, PickedFile)>> {
        files.iter().map(|(at, number)| Some((*at as usize, self.files.get(number)?.clone()))).collect()
    }
}

/// What the page is told of a file.
fn picked(number: u64, file: &PickedFile) -> Picked {
    let name = file.within().map_or_else(|| file.name(), str::to_owned);
    Picked { number, name, size: file.size().unwrap_or(0), modified: file.modified_ms() }
}

/// A list as the window shows it. It covers nothing above or left of the page.
pub(super) fn popup(list: List) -> Popup {
    let [x, y, width, height] = list.area;
    Popup {
        rect: Rect::new(x.max(0.0), y.max(0.0), width, height),
        fixed: list.fixed,
        options: list.options,
        selected: list.selected.map(|s| s as usize),
    }
}

impl Process {
    /// The page, or the far frame in the room `about`, wants files of the user. It only
    /// waits for the last ones.
    pub(super) fn ask_files(&mut self, about: u64, theirs: u64, (multiple, folder): (bool, bool)) -> Update {
        let number = next_id();
        self.desk.asked = Some(Asked { number, theirs, about, multiple, folder });
        Update::Files { ask: number, multiple, folder }
    }

    /// The user has chosen files, if they were asked for from here. Returns what to say,
    /// and about which room.
    pub(super) fn hand(&mut self, ask: u64, paths: &[std::path::PathBuf]) -> Option<(u64, Deed)> {
        let asked = self.desk.asked.take_if(|a| a.number == ask)?;
        Some((asked.about, Deed::Files { ask: asked.theirs, files: self.desk.take(paths, asked.multiple, asked.folder) }))
    }

    /// The long forms of far frames that have arrived meanwhile, each for a press.
    pub(super) fn forms_there(&mut self) -> Vec<(Post, Option<Instant>)> {
        let forms = self.desk.made.extract_if(.., |m| m.form.is_some());
        forms.filter_map(|m| Some((Post { body: m.bytes, ..m.form? }, m.touched))).collect()
    }

    /// Where a form leads, with the files that the user has chosen for this process.
    pub(super) fn posted(&self, post: Post) -> Option<Navigation> {
        let files = self.desk.placed(&post.files)?;
        let mut to = self.documents.navigation(post.by, &post.url, Some((post.kind, post.body)), true, post.new_tab)?;
        to.post.as_mut()?.files = files;
        Some(to)
    }

    /// The files of far frames that have arrived meanwhile, each for a press.
    pub(super) fn saved_there(&mut self) -> Vec<Save> {
        let documents = &self.documents;
        let may = |by: u32| documents.get(by).is_some_and(|who| who.may_save());
        let made = std::mem::take(&mut self.desk.made).into_iter().filter(|m| may(m.by));
        let mut out: Vec<Save> = made.map(|m| Save::Take(Offer::from(Answer::of(&m.name, &m.mime, m.bytes, m.touched)))).collect();
        let lost = std::mem::take(&mut self.desk.lost).into_iter().filter(|l| may(l.by));
        out.extend(lost.map(|l| Save::Failed { name: l.name, why: l.why.to_owned() }));
        out
    }

    /// Answers a thread of the page that waits for bytes of a file. The disk may
    /// be slow, but only this page waits for it.
    pub(super) fn read_file(&self, about: u64, file: u64, start: u64, length: u32) -> Result<(), String> {
        self.send(about, Down::Bytes(self.desk.bytes(file, start, length)))
    }

    /// Has the user answer a script of the page that waits for a dialog. Who asks
    /// is what the browser knows of the document; `top` is that of the page.
    pub(super) fn consent(&mut self, question: Question, top: &Judge) -> Result<(), String> {
        if self.asking.load(Ordering::Acquire) > 0 {
            return Err("the page process asks again".into());
        }
        let number = question.number;
        // It is the page that is left, whoever minds.
        let who = match question.ask {
            Ask::Leave => Some(self.documents.first()),
            _ => self.documents.get(question.document).filter(|who| who.may_ask(top)),
        };
        // Nobody that the browser knows, or one that may not.
        let Some(who) = who else { return self.send(0, Down::Answer(Reply { number, ..Reply::default() })) };
        let kind = match question.ask {
            // A page that the user has not used cannot keep him.
            Ask::Leave if self.leaving && self.used => None,
            Ask::Leave => return self.send(0, Down::Answer(Reply { number, accept: self.leaving, ..Reply::default() })),
            // Nor can one that is being left ask anything else.
            _ if self.leaving => return self.send(0, Down::Answer(Reply { number, ..Reply::default() })),
            Ask::Alert => Some(DialogKind::Alert),
            Ask::Confirm => Some(DialogKind::Confirm),
            Ask::Prompt => Some(DialogKind::Prompt),
        };
        let (dialogs, port, asking, site) = (self.dialogs.clone(), self.port.clone(), self.asking.clone(), who.site());
        asking.fetch_add(1, Ordering::AcqRel);
        let thread = std::thread::Builder::new().name("page-dialog".into()).stack_size(128 << 10);
        let spawned = thread.spawn(move || {
            let reply = match kind {
                None => Reply { number, accept: dialogs.confirm_leave(site), ..Reply::default() },
                Some(kind) => {
                    let answer = dialogs.relay(kind, &question.message, &question.default, site);
                    Reply { number, accept: answer.accept, text: answer.text, stop: answer.stop }
                }
            };
            asking.fetch_sub(1, Ordering::AcqRel);
            let _ = send(&port, 0, Down::Answer(reply));
        });
        spawned.map(drop).map_err(told)
    }
}

impl Remote<'_> {
    /// Whether the user has just pressed something in the page.
    fn is_pressed(&self) -> bool {
        self.process.pressed.is_some_and(|at| at.elapsed() < ACTIVATION)
    }

    /// Does what the page asks for, or has the window do it.
    pub(super) fn favor(&mut self, about: u64, favor: Favor) -> Result<Option<PageEvent>, String> {
        let update = match favor {
            Favor::List(None) => Update::Popup(None),
            Favor::List(Some(list)) if self.is_pressed() => Update::Popup(Some(popup(list))),
            Favor::List(Some(_)) => {
                self.process.send(self.passed, Down::Deed(Deed::Choose(None)))?;
                return Ok(None);
            }
            Favor::Files { ask, multiple, folder } => {
                if !self.is_pressed() {
                    self.process.send(self.passed, Down::Deed(Deed::Files { ask, files: Vec::new() }))?;
                    return Ok(None);
                }
                self.process.pressed = None;
                self.process.ask_files(0, ask, (multiple, folder))
            }
            Favor::Post(post) => {
                let Some(update) = self.post(post) else { return Ok(None) };
                update
            }
            Favor::Save { url, name, by } => {
                let Some(mut to) = self.process.documents.get(by).and_then(|who| who.download(&url, name)) else { return Ok(None) };
                to.touched = self.process.pressed.take().filter(|at| at.elapsed() < ACTIVATION);
                Update::Save(Save::Fetch(to))
            }
            Favor::Marks(marks) => {
                self.overlay = favors::overlay(marks);
                if !self.finding {
                    self.overlay.found.clear();
                    self.overlay.found_now.clear();
                }
                return Ok(Some(PageEvent::Overlay(self.marks())));
            }
            Favor::FindSelection(words) => Update::FindSelection(words),
            // A count of nothing also ends a search.
            Favor::Found { count, more, at } if self.finding || count == 0 => {
                Update::Found(self.far.page_found(Found { count: count as usize, more, at: at.map(|at| at as usize) }))
            }
            Favor::Found { .. } => return Ok(None),
            // Answered where it arrives.
            Favor::Contact(_) | Favor::Read { .. } | Favor::Family { .. } => return Ok(None),
        };
        Ok(Some(PageEvent::Update(about, update)))
    }

    /// The files that have arrived meanwhile, and the pages to be shown.
    pub(super) fn saved(&mut self) -> Vec<Update> {
        let mut out = Vec::new();
        out.extend(self.process.desk.print_result.take());
        for made in self.process.desk.ready() {
            if let Some(page) = made.page {
                out.extend(self.lead_to(page, made.by, &made.mime, made.bytes));
                continue;
            }
            if let Some(form) = made.form {
                out.extend(self.post(Post { body: made.bytes, ..form }));
                continue;
            }
            if !self.process.documents.get(made.by).is_some_and(|who| who.may_save()) {
                continue;
            }
            let touched = self.process.pressed.take().filter(|at| at.elapsed() < ACTIVATION);
            if touched.is_none() && made.bytes.len() > MAX_UNASKED {
                self.process.desk.lose(made.name, made.by, UNASKED);
            } else {
                out.push(Update::Save(Save::Take(Offer::from(Answer::of(&made.name, &made.mime, made.bytes, touched)))));
            }
        }
        for lost in std::mem::take(&mut self.process.desk.lost) {
            if self.process.documents.get(lost.by).is_some_and(|who| who.may_save()) {
                out.push(Update::Save(Save::Failed { name: lost.name, why: lost.why.to_owned() }));
            }
        }
        out
    }

    /// Leads the tab, or a new one, to a page that script has made, if what the browser
    /// knows of the document that says so allows it.
    fn lead_to(&mut self, page: Page, by: u32, mime: &str, bytes: Vec<u8>) -> Option<Update> {
        let Page { url, new_tab, replace } = page;
        let mut to = self.process.documents.to_made(by, &url, mime, bytes, new_tab)?;
        to.touched = self.process.pressed.take().filter(|at| at.elapsed() < ACTIVATION);
        Some(Update::Navigate { to, new_tab, replace })
    }

    fn post(&mut self, post: Post) -> Option<Update> {
        let (new_tab, replace) = (post.new_tab, post.replace);
        let mut to = self.process.posted(post)?;
        to.touched = self.process.pressed.take().filter(|at| at.elapsed() < ACTIVATION);
        Some(Update::Navigate { to, new_tab, replace })
    }

    /// What the page process is told of a command, if it goes this way.
    pub(super) fn deed(&mut self, command: &Command) -> Option<Deed> {
        Some(match command {
            Command::Choose(entry) => Deed::Choose(entry.and_then(|e| u32::try_from(e).ok())),
            Command::Files { ask, paths } if ask & FOR_HANDLE != 0 => Deed::Files { ask: *ask, files: self.process.desk.take_handled(paths) },
            Command::Files { ask, paths } => self.process.hand(*ask, paths)?.1,
            Command::FindSelection => Deed::FindSelection,
            Command::Find(words) => Deed::Find(words.clone()),
            Command::FindNext { back } => Deed::FindNext { back: *back },
            Command::Print { keep } => {
                Deed::Print { job: 0, keep: *keep, backgrounds: false, percent: 100 }
            }
            Command::PrintWith { job, keep, backgrounds, percent } => {
                self.process.desk.printing = Some((*job, Instant::now()));
                Deed::Print { job: *job, keep: *keep, backgrounds: *backgrounds, percent: *percent }
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use lean_ipc::favor::MAX_SAVED;

    use super::*;

    #[test]
    fn a_page_gets_only_the_files_that_were_chosen_for_it() {
        let dir = std::env::temp_dir().join(format!("lean_window-desk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = [dir.join("a.txt"), dir.join("b.txt")];
        paths.iter().for_each(|p| std::fs::write(p, "0123456789").unwrap());
        let (mut desk, mut other) = (Desk::default(), Desk::default());
        let told = desk.take(&paths, false, false);
        assert_eq!(told.len(), 1, "it has asked for one");
        assert_eq!((told[0].name.as_str(), told[0].size), ("a.txt", 10));
        let number = told[0].number;
        assert_eq!(desk.bytes(number, 2, 3).as_deref(), Some(&b"234"[..]));
        assert_eq!((desk.bytes(number, 8, 3), desk.bytes(number, u64::MAX, 1), desk.bytes(number + 1, 0, 1)), (None, None, None));
        // The numbers of one page are nothing in another.
        assert_eq!(other.take(&paths, true, false).len(), 2);
        assert_eq!(other.bytes(number, 0, 1), None);
        assert!(other.placed(&[(0, number)]).is_none() && desk.placed(&[(0, number), (3, number)]).is_some());
        std::fs::write(&paths[0], "something else").unwrap();
        assert_eq!(desk.bytes(number, 0, 1), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_among_other_things_is_only_one_of_them() {
        let dir = std::env::temp_dir().join(format!("lean_window-desk-folder-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        let paths = [dir.join("in"), dir.join("in/a.txt"), dir.join("b.txt")];
        paths[1..].iter().for_each(|p| std::fs::write(p, "0123456789").unwrap());
        let names = |told: Vec<Picked>| told.into_iter().map(|f| f.name).collect::<Vec<_>>();
        let dropped: Vec<_> = paths.iter().cloned().map(PickedFile::new).collect();
        let got = Desk::default().drop_files(&dropped);
        assert_eq!(got.iter().map(PickedFile::name).collect::<Vec<_>>(), ["in", "a.txt", "b.txt"]);
        // If it was asked for, it is what the others are in.
        assert_eq!(names(Desk::default().take(&paths, true, true)), ["in/a.txt"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_changes_takes_the_room_of_one() {
        let dir = std::env::temp_dir().join(format!("lean_window-desk-changes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = [dir.join("a.txt"), dir.join("b.txt")];
        paths.iter().for_each(|p| std::fs::write(p, "").unwrap());
        let mut desk = Desk::default();
        let other = desk.take(&paths[1..], false, false)[0].number;
        let mut last = 0;
        for i in 1..=20usize {
            std::fs::write(&paths[0], "x".repeat(i)).unwrap();
            let told = desk.take_handled(&paths[..1]);
            assert!(told[0].size == i as u64 && told[0].number != last);
            last = told[0].number;
            assert_eq!(desk.take_handled(&paths[..1])[0].number, last, "it is the same");
        }
        assert_eq!(desk.files.len(), 2);
        assert!(desk.bytes(last, 0, 20).is_some() && desk.bytes(other, 0, 0).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// They arrive at once, but the link may have to wait for a layout.
    #[test]
    fn a_file_does_not_overtake_a_link_that_was_clicked_before() {
        let file = |name: &str| Saved::Head { name: name.into(), mime: String::new(), length: 0, by: FIRST };
        let names = |made: Vec<Made>| made.into_iter().map(|m| m.name).collect::<Vec<_>>();
        let mut desk = Desk::default();
        desk.save(file("before")).unwrap();
        desk.link_waits();
        desk.save(file("between")).unwrap();
        desk.link_waits();
        desk.save(file("after")).unwrap();
        assert_eq!(names(desk.ready()), ["before"]);
        desk.link_heard();
        assert_eq!(names(desk.ready()), ["between"]);
        desk.link_heard();
        assert_eq!(names(desk.ready()), ["after"]);
        // One that did not have to wait.
        desk.link_heard();
        desk.save(file("later")).unwrap();
        assert_eq!(names(desk.ready()), ["later"]);
    }

    #[test]
    fn files_of_a_page_are_as_long_as_they_say() {
        let head = |length| Saved::Head { name: "a".into(), mime: String::new(), length, by: FIRST };
        let mut desk = Desk::default();
        desk.save(head(3)).unwrap();
        desk.save(Saved::Piece(vec![1, 2])).unwrap();
        assert!(desk.made.is_empty());
        desk.save(Saved::Piece(vec![3])).unwrap();
        desk.save(head(0)).unwrap();
        assert_eq!(desk.made.iter().map(|m| m.bytes.len()).collect::<Vec<_>>(), [3, 0]);
        assert!(desk.save(Saved::Piece(vec![1])).is_err(), "of none");
        desk.save(head(1)).unwrap();
        assert!(desk.save(Saved::Piece(vec![1, 2])).is_err());
        // Too much with the others.
        desk.save(head(MAX_FILE as u64)).unwrap();
        desk.save(Saved::Piece(vec![1, 2])).unwrap();
        assert!(desk.made.len() == 2 && desk.coming.as_ref().is_some_and(|m| m.bytes.is_empty()));
        desk.save(Saved::Piece(vec![0; MAX_FILE - 2])).unwrap();
        desk.save(Saved::Lost { name: "b".into(), by: FIRST, large: true }).unwrap();
        desk.save(Saved::Lost { name: "c".into(), by: FIRST, large: false }).unwrap();
        assert_eq!(desk.lost.iter().map(|l| (l.name.as_str(), l.why)).collect::<Vec<_>>(), [("a", CROWDED), ("b", LARGE), ("c", UNFIT)]);
        (0..100).for_each(|_| desk.save(Saved::Lost { name: String::new(), by: FIRST, large: true }).unwrap());
        assert_eq!((desk.made.len(), desk.lost.len()), (2, MAX_DONE));
        desk.save(head(2)).unwrap();
        assert!(desk.save(head(1)).is_err(), "one after the other");
    }

    #[test]
    fn of_pages_for_the_tab_the_last_one_counts() {
        let page = |url: &str, new_tab| Saved::Page { url: url.into(), mime: String::new(), length: 1, by: FIRST, new_tab, replace: false };
        let mut desk = Desk::default();
        for (url, new_tab) in [("a", false), ("b", true), ("c", false)] {
            desk.save(page(url, new_tab)).unwrap();
            assert!(desk.save(page("d", false)).is_err(), "one after the other");
            desk.save(page(url, new_tab)).unwrap();
            desk.save(Saved::Piece(vec![1])).unwrap();
        }
        let left = |desk: &Desk| desk.made.iter().filter_map(|m| m.page.as_ref()).map(|p| p.url.clone()).collect::<Vec<_>>();
        assert_eq!(left(&desk), ["b", "c"]);
        // Nor does a far frame lead there.
        let mut far = Desk { is_strict: true, press: Some(Instant::now()), ..Desk::default() };
        far.save(page("a", true)).unwrap();
        far.save(Saved::Piece(vec![1])).unwrap();
        assert!(far.made.is_empty() && far.lost.is_empty() && far.press.is_none());
    }

    #[test]
    fn a_long_form_waits_for_its_body() {
        let form = |new_tab, length| {
            let post = Post { url: "http://127.0.0.1/".into(), kind: "text/plain".into(), body: Vec::new(), files: Vec::new(), new_tab, replace: false, by: FIRST };
            Saved::Form { post, length }
        };
        let mut desk = Desk::default();
        desk.save(form(false, 3)).unwrap();
        desk.save(Saved::Piece(vec![1, 2])).unwrap();
        assert!(desk.made.is_empty() && desk.save(form(false, 1)).is_err(), "one after the other");
        // Of those that lead the tab elsewhere the last one counts.
        let mut desk = Desk::default();
        for (new_tab, byte) in [(false, 1), (true, 2), (false, 3)] {
            desk.save(form(new_tab, 1)).unwrap();
            desk.save(Saved::Piece(vec![byte])).unwrap();
        }
        assert_eq!(desk.made.iter().map(|m| m.bytes[0]).collect::<Vec<_>>(), [2, 3]);
        // One that is too long is read and not kept, and is no file that was lost.
        desk.save(form(false, MAX_FILE as u32 + 1)).unwrap();
        (0..MAX_FILE / MAX_SAVED).for_each(|_| desk.save(Saved::Piece(vec![0; MAX_SAVED])).unwrap());
        desk.save(Saved::Piece(vec![0])).unwrap();
        assert!(desk.made.len() == 2 && desk.lost.is_empty() && desk.coming.is_none());
        // A far frame needs a press for each.
        let mut far = Desk { is_strict: true, press: Some(Instant::now()), ..Desk::default() };
        for _ in 0..2 {
            far.save(form(true, 1)).unwrap();
            far.save(Saved::Piece(vec![1])).unwrap();
        }
        assert!(far.made.len() == 1 && far.made[0].touched.is_some());
    }

    #[test]
    fn far_frames_save_one_file_for_each_press() {
        let mut desk = Desk { is_strict: true, press: Some(Instant::now()), ..Desk::default() };
        let head = |length| Saved::Head { name: "a".into(), mime: String::new(), length, by: FIRST };
        (0..3).for_each(|_| desk.save(head(0)).unwrap());
        desk.save(Saved::Lost { name: "b".into(), by: FIRST, large: true }).unwrap();
        desk.save(head(2)).unwrap();
        desk.save(Saved::Piece(vec![1])).unwrap();
        assert_eq!((desk.made.len(), desk.lost.len()), (1, 0));
        assert!(desk.made[0].touched.is_some() && desk.coming.is_some_and(|m| m.bytes.is_empty()));
    }

    #[test]
    fn a_list_does_not_cover_the_bars_of_the_window() {
        let list = List { area: [-50.0, -500.0, 10.0, 10.0], fixed: true, options: Vec::new(), selected: None };
        assert_eq!(popup(list).rect, Rect::new(0.0, 0.0, 10.0, 10.0));
    }
}

#[test]
fn print_failure_ends_only_its_request() {
    let mut desk = Desk {
        printing: Some((7, Instant::now())),
        ..Default::default()
    };
    desk.save(Saved::PrintFailed {
        job: 6,
        why: "late".into(),
    })
    .unwrap();
    desk.save(Saved::Lost {
        name: "other".into(),
        by: FIRST,
        large: true,
    })
    .unwrap();
    desk.save(Saved::Head {
        name: "other.pdf".into(),
        mime: "application/pdf".into(),
        length: 0,
        by: FIRST,
    })
    .unwrap();
    assert!(desk.is_printing(7));
    desk.save(Saved::PrintFailed { job: 7, why: "budget".into() }).unwrap();
    assert!(!desk.is_printing(7));
    assert!(matches!(desk.print_result.take(), Some(Update::Printed(7, Save::Failed { why, .. })) if why == "budget"));
    desk.printing = Some((8, Instant::now()));
    desk.printed(8, String::new(), None);
    assert!(matches!(desk.print_result, Some(Update::Printed(8, Save::Failed { .. }))));
}

#[test]
fn print_file_keeps_its_number_across_pieces() {
    let mut desk = Desk {
        printing: Some((9, Instant::now())),
        ..Default::default()
    };
    desk.save(Saved::Printed {
        job: 9,
        name: "out.pdf".into(),
        length: 2,
    })
    .unwrap();
    desk.save(Saved::Piece(vec![1, 2])).unwrap();
    assert!(matches!(
        desk.print_result,
        Some(Update::Printed(9, Save::Take(_)))
    ));
    assert!(desk.ready().is_empty());
}
