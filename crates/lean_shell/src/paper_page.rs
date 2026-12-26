//! The document of a tab that shows a PDF file: a bar with a link that saves the
//! file, and the pages below each other. It is HTML that is written here, without
//! scripts and without anything of the file but its name, the sizes of its
//! pages and the values in its form (see [`paper_fields`](crate::paper_fields)), and it
//! never has a script engine.
//!
//! Nothing in this process looks into the file: a process without any rights
//! does ([`lean_decode::papers`]). The pages are images that it draws in the size
//! that is seen ([`ImageStore::add_sheet`](lean_paint::ImageStore::add_sheet)). If it
//! cannot, the document says so, and the file can still be saved. What can be read on
//! them is not in the document, see [`paper_text`](crate::paper_text).
//!
//! No style sheet. The `style` attributes that place the fields are written here, so the
//! policies that came with the file do not take them away (see `feed`); all else that they
//! forbid is forbidden in this document, too.

use std::sync::{mpsc, Arc};

use lean_decode::papers::{Paper, Refused};
use lean_dom::{atoms as a, Document, NodeId};
use lean_ipc::media::fields::{Field, Notes};
use lean_net::suggested_file_name;

use crate::page::LoadedImage;
use crate::paper_text::Texts;
use crate::pictures;
use crate::pool::Wake;
use crate::script_host::Services;
use crate::security::Destination;

/// Longest file that is shown. Others are saved.
pub(crate) const MAX_BYTES: usize = lean_ipc::still::MAX_PAPER;
/// The type of such files.
pub(crate) const MIME: &str = "application/pdf";
/// Where the link leads that saves the file. In other documents it leads nowhere.
pub(crate) const SAVE: &str = "leanium:save";
/// The `id` of what is hidden until a page cannot be drawn.
pub(crate) const TROUBLE: &str = "trouble";
/// The `id` of the element that stands for the link under the pointer.
pub(crate) const LINK: &str = "link";
/// So high the document may get, in CSS pixels. Beyond that places are no longer
/// exact.
const MAX_HEIGHT: f32 = 4_000_000.0;
/// What a page takes besides itself.
const GAP: f32 = 60.0;
/// Longest side of a page that is shown, in CSS pixels.
const MAX_SIDE: f32 = 30_000.0;

/// Whether a type is that of a file which such a document can show.
pub(crate) fn takes(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or("").trim();
    cfg!(target_os = "macos") && essence.eq_ignore_ascii_case(MIME)
}

/// The file that a document shows.
pub(crate) struct Viewer {
    /// What it is called when it is saved.
    pub name: String,
    pub bytes: Arc<[u8]>,
    /// `None` if it cannot be shown.
    pub paper: Option<Arc<Paper>>,
    /// What can be read on the pages, if they are shown.
    pub texts: Option<Texts>,
    /// The values of the last copy that was saved. Only here, and gone with the page.
    pub saved: Option<Vec<String>>,
    /// The document has said that a page cannot be drawn.
    told: bool,
}

impl Viewer {
    /// Whether the document has to say something that it has not said yet.
    pub fn has_trouble(&self) -> bool {
        !self.told && self.paper.as_ref().is_some_and(|p| p.failed() > 0)
    }

    /// Whether there is news about what can be read on them.
    pub fn has_news(&self) -> bool {
        self.texts.as_ref().is_some_and(Texts::has_news)
    }

    /// The same as [`has_trouble`](Self::has_trouble), once.
    pub fn take_trouble(&mut self) -> bool {
        let trouble = self.has_trouble();
        self.told |= trouble;
        trouble
    }
}

type Opened = (Arc<[u8]>, Result<Paper, Refused>);

/// Collects the bytes of a file and has it opened, for which nobody waits.
#[derive(Default)]
pub(crate) struct Reader {
    bytes: Vec<u8>,
    opened: Option<mpsc::Receiver<Opened>>,
}

impl Reader {
    /// The next bytes. Their number is bounded like that of any document.
    pub fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// The file, once all bytes are there and it is known what it is. Rings `wake`
    /// when it is worth asking again.
    pub fn poll(&mut self, wake: &Wake) -> Option<Opened> {
        let opened = self.opened.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            let bytes: Arc<[u8]> = std::mem::take(&mut self.bytes).into();
            let (theirs, wake, late) = (bytes.clone(), wake.clone(), tx.clone());
            // With the job of the page, for which the process is counted.
            let work = lean_sys::same_job(move || {
                let opened = Paper::open(theirs.clone());
                let _ = tx.send((theirs, opened));
                wake.wake();
            });
            if std::thread::Builder::new().name("paper".into()).stack_size(256 << 10).spawn(work).is_err() {
                let _ = late.send((bytes, Err(Refused::Busy)));
            }
            rx
        });
        opened.try_recv().ok()
    }
}

/// Puts the pages where the elements look for them, and returns the markup of the
/// document. `url` is the address of the file.
pub(crate) fn make(services: &mut Services, url: &str, (bytes, opened): Opened) -> String {
    // What script has made has an address that says nothing.
    let url = if services.page.security.made_url().is_some() { "" } else { url };
    let name = suggested_file_name(None, url, MIME);
    let mut viewer = Viewer { name, bytes, paper: None, texts: None, saved: None, told: false };
    let page = match opened {
        Ok(_) if !services.pictures.is_on() => refusal(&viewer.name, "Pictures are turned off, and pages are shown as pictures."),
        Ok(paper) => {
            let paper = Arc::new(paper);
            let bell = services.bell.clone();
            paper.watch(move || bell.ring());
            let sizes = shown(paper.sizes());
            place(services, &paper, &sizes);
            let markup = pages(&viewer.name, &sizes, paper.count(), paper.notes(), paper.fields());
            viewer.texts = Some(Texts::new(paper.clone(), sizes.len(), services.bell.clone()));
            viewer.paper = Some(paper);
            markup
        }
        Err(why) => refusal(
            &viewer.name,
            match why {
                Refused::Locked => "This file is protected with a password. It cannot be opened here.",
                Refused::Damaged => "This file is damaged, or it is no PDF file.",
                Refused::Large => "This file is too large to be shown.",
                Refused::Lost => "This file could not be read: the process that opens it has crashed or took too long.",
                Refused::Busy => "Too much is going on to show this file now. Load the page again to try once more.",
            },
        ),
    };
    services.paper = Some(viewer);
    page
}

/// The sizes of the pages that are shown, in whole CSS pixels.
fn shown(points: &[(f32, f32)]) -> Vec<(u32, u32)> {
    let mut height = 0.0;
    let px = |(w, h): &(f32, f32)| {
        let (w, h) = (w * 96.0 / 72.0, h * 96.0 / 72.0);
        // A larger one is made smaller, as a whole.
        let shrink = (MAX_SIDE / w.max(h)).min(1.0);
        ((w * shrink).round().max(1.0), (h * shrink).round().max(1.0))
    };
    let fits = |size: &(f32, f32)| {
        height += size.1 + GAP;
        height <= MAX_HEIGHT
    };
    points.iter().map(px).take_while(fits).map(|(w, h)| (w as u32, h as u32)).collect()
}

/// The address of a page for its element. Nothing is ever sent for there.
fn address(page: usize) -> String {
    format!("{SHEET}{page}")
}

const SHEET: &str = "blob:sheet:";

/// The elements of the pages, in their order, and the one that stands for links.
pub(crate) fn parts(doc: &Document) -> (Vec<NodeId>, Option<NodeId>) {
    let (mut sheets, mut link) = (Vec::new(), None);
    for n in doc.descendants(doc.root()) {
        match doc.tag(n) {
            Some(a::IMG) if doc.attr(n, a::SRC).is_some_and(|s| s.starts_with(SHEET)) => sheets.push(n),
            Some(a::A) if doc.attr(n, a::ID) == Some(LINK) => link = Some(n),
            _ => {}
        }
    }
    (sheets, link)
}

fn place(services: &mut Services, paper: &Arc<Paper>, sizes: &[(u32, u32)]) {
    let store = services.canvases.borrow().images.clone();
    for (i, (width, height)) in sizes.iter().enumerate() {
        let id = store.add_sheet(paper, i as u32, *width, *height).ok();
        let key = pictures::key(&address(i), false, Destination::Image);
        services.pictures.begin(&key);
        services.pictures.landed(&key, id.map(|id| LoadedImage { id, width: *width, height: *height, bytes: 0, readable: false }));
    }
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The start of the document, with the bar.
fn head(name: &str, about: &str) -> String {
    let name = escape(name);
    format!(
        "<!doctype html><html><head><title>{name}</title></head>\
         <body bgcolor=\"#d4d4d8\" text=\"#1c1c1e\" link=\"#0b57d0\" vlink=\"#0b57d0\" topmargin=0 leftmargin=0 marginwidth=0 marginheight=0>\
         <table width=\"100%\" cellpadding=10 cellspacing=0 border=0 bgcolor=\"#f4f4f6\"><tr><td>{name}{about}</td>\
         <td align=right><a href=\"{SAVE}\">Save file</a></td></tr></table>"
    )
}

fn refusal(name: &str, why: &str) -> String {
    format!("{}<br><p align=center>{}</p></body></html>", head(name, ""), escape(why))
}

fn pages(name: &str, sizes: &[(u32, u32)], all: u32, notes: Notes, fields: &[Field]) -> String {
    use std::fmt::Write;
    let count = sizes.len();
    let about = match all {
        1 => " &ndash; 1 page".to_owned(),
        _ if all as usize > count => format!(" &ndash; the first {count} of {all} pages"),
        _ => format!(" &ndash; {all} pages"),
    };
    let mut out = head(name, &about);
    if !fields.is_empty() {
        out = out.replace(">Save file</a>", ">Save filled copy</a>");
        out.push_str("<p id=copy-error align=center hidden>Could not save the filled copy. Your entries are still here.</p>");
    }
    out.push_str(&crate::paper_fields::told(notes, !fields.is_empty()));
    let _ = write!(out, "<p id={TROUBLE} align=center hidden>Some pages could not be drawn and are grey. The file can still be saved.</p><a id={LINK} hidden></a><center>");
    for (i, (width, height)) in sizes.iter().enumerate() {
        let number = i + 1;
        let overlay = fields.iter().any(|f| f.page as usize == i);
        let wrapper = if overlay {
            format!("<div style=\"position:relative;width:{width}px;height:{height}px;overflow:hidden\">")
        } else {
            String::new()
        };
        let _ = write!(
            out,
            "<p id=\"page={number}\"><font size=2>Page {number} of {all}</font></p>\
             <table cellpadding=0 cellspacing=0 border=0 bgcolor=\"#ffffff\"><tr><td>\
             {wrapper}<img src=\"{}\" width={width} height={height} align=top alt=\"Page {number}\">",
            address(i)
        );
        if overlay {
            crate::paper_fields::layer(&mut out, i, (*width, *height), fields);
            out.push_str("</div>");
        }
        out.push_str("</td></tr></table>");
    }
    out.push_str("<br></center></body></html>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_have_whole_sizes_within_bounds() {
        assert_eq!(shown(&[(595.0, 842.0), (0.1, 72.0)]), [(793, 1123), (1, 96)]);
        assert_eq!(shown(&[(200_000.0, 100_000.0)]), [(30_000, 15_000)]);
        let many = shown(&vec![(72.0, 14_400.0); 5000]);
        assert_eq!(many.len(), (MAX_HEIGHT / (19_200.0 + GAP)) as usize);
    }

    #[test]
    fn a_name_is_no_markup() {
        let name = "a\"<script>x</script>&lt;.pdf";
        for html in [pages(name, &[(10, 20), (30, 40)], 9, Notes::default(), &[]), refusal(name, "no")] {
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let all = |tag| doc.descendants(doc.root()).filter(|n| doc.tag(*n) == Some(tag)).collect::<Vec<_>>();
            assert!(all(a::SCRIPT).is_empty());
            assert!(doc.text_content(all(a::TITLE)[0]) == name);
            assert_eq!(doc.attr(all(a::A)[0], a::HREF), Some(SAVE));
        }
        let doc = lean_dom::parse_html(pages(name, &[(10, 20), (30, 40)], 9, Notes::default(), &[]).as_bytes(), None);
        let images: Vec<_> = doc.descendants(doc.root()).filter(|n| doc.tag(*n) == Some(a::IMG)).collect();
        assert_eq!(images.iter().map(|n| doc.attr(*n, a::SRC).unwrap()).collect::<Vec<_>>(), ["blob:sheet:0", "blob:sheet:1"]);
        let (sheets, link) = parts(&doc);
        assert_eq!(sheets, images);
        assert_eq!(doc.attr(link.unwrap(), a::HREF), None);
        let place = doc.descendants(doc.root()).find(|n| doc.attr(*n, a::ID) == Some("page=2"));
        assert!(place.is_some_and(|n| doc.tag(n) == Some(a::P)));
    }

    #[test]
    fn fields_cannot_add_markup_or_form_actions() {
        use lean_ipc::media::fields::Kind;
        let attack = "\"></textarea><img src=https://invalid.example><script>x</script>";
        let fields = [Kind::Text, Kind::Lines, Kind::Choice(vec![attack.into()])].map(|kind| Field {
            kind, page: 0, group: 7, rect: [1, 1, 400, 400], max: 100, value: attack.into(),
            required: true, locked: false, painted: false,
        });
        let html = pages("form", &[(300, 200)], 1, Notes { signed: true, ..Notes::default() }, &fields);
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let count = |tag| doc.descendants(doc.root()).filter(|n| doc.tag(*n) == Some(tag)).count();
        assert_eq!((count(a::SCRIPT), count(a::FORM), count(a::IMG)), (0, 0, 1));
        assert_eq!((count(a::INPUT), count(a::TEXTAREA), count(a::SELECT)), (1, 1, 1));
    }

    #[test]
    fn which_files() {
        assert_eq!(takes("application/PDF; a=b"), cfg!(target_os = "macos"));
        assert!(!takes("application/x-pdf") && !takes("text/html") && !takes(""));
    }
}
