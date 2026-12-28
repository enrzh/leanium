//! The context menu: what the page process says is under the pointer. It decides
//! nothing: addresses are only taken if a link of one of its documents may lead there,
//! as the browser reads them, and the menu opens only after the user has pressed for it,
//! see `browser/menu.rs`.

use lean_shell::security::Documents;
use lean_shell::session::Menu;

/// What of it the menu can be about. `by` is the document that all of it is in.
pub(super) fn judged(
    documents: &Documents,
    by: u32,
    link: Option<String>,
    image: Option<String>,
    video: Option<lean_ipc::act::Video<String>>,
    selected: String,
    field: Option<bool>,
) -> Menu {
    let web = |url: &str| url.starts_with("http://") || url.starts_with("https://");
    let lead = |url: Option<String>| documents.navigation(by, &url?, None, false, true).filter(|to| web(&to.url));
    Menu { video: video.map(|v| v.map(|url| lead(Some(url)))), link: lead(link), image: lead(image), selected, field }
}
