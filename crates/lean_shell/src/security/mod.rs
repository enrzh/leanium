//! The security model of the web: who may load, read and run what.
//!
//! * `origin`: origins, sites and referrer policies (HTML, Referrer Policy).
//! * `csp`: Content Security Policy Level 3.
//! * `blocked`: the filter lists of the user.
//! * `integrity`: Subresource Integrity.
//! * `preloads`: what `<link rel=preload>` has sent for, until it is used.
//! * `page`: [`PageSecurity`], what a document is and allows, and its inline content.
//! * `fetch`: the one way to the network for everything but the document
//!   itself: mixed content, policies, CORS with preflights, tainting,
//!   cookies, private networks, MIME type checks (Fetch, Mixed Content).
//! * `script`: answers for the script engine, and what script says about its
//!   requests.
//! * `navigate`: fetching the document.
//! * `made`: documents that script has made and leads a tab to (`blob:`).
//! * `frame`: documents in frames: who may embed whom, `sandbox`, third parties.
//! * `fullscreen`: which documents may fill the screen, keep it on, and ask where the user is
//!   (Permissions Policy).
//! * `socket`: WebSockets.
//!
//! # Requests ahead of time
//!
//! The page is faster if it sends for files before it is sure to need them. Two
//! kinds of this are told apart while it is parsed, by where the element stands:
//!
//! * In front of the first script that holds up the parser, every element is
//!   there to stay, and no script can have added a policy. Images and
//!   fonts are fetched as soon as the parser has made the element.
//! * Behind it, elements are guesses from the text. Only style sheets, scripts
//!   and `modulepreload`s are fetched, as the page can hardly do without them;
//!   for hosts of others there is at most a connection, without a request.
//!
//! A `<link rel=preload>` or `modulepreload` that the parser has reached, or that script has
//! made, is no guess: its request is sent under the policies of then, and script hears how it
//! ended. The real request gets the answer if it would have asked for the same (`preloads`).
//!
//! A page that is captured also sends for the images and fonts that it shows at
//! its `load` event, under the policies of then, and does not wait for its
//! scripts to come to rest. If a policy was added until then, these are thrown
//! away and asked for again, or refused.
//!
//! What holds for all of them:
//!
//! * They are the requests that the element would make: same mode, credentials,
//!   nonce, integrity and referrer policy, through [`fetch_subresource`]. So they
//!   carry no cookies that the element would not send, and from a public page
//!   they do not reach private addresses, also not by redirects or by
//!   connections alone.
//! * They obey the policies of the header and of every `<meta>` in front of the
//!   element, guessed or not.
//! * A guess is used only if the parser finds the element, if that asks for
//!   exactly the same, and if no policy was added meanwhile. Otherwise the element
//!   makes a request of its own, or is refused. Elements that scripts insert and
//!   `import()` never get one that was not used so far.
//! * Script does not learn of a guess that was not used: there is no event, no
//!   entry in `performance`, and styles and sizes do not change.
//!
//! What a policy that a script adds later would have forbidden has then been
//! requested, but not used. This is what other browsers do too; the server
//! learns no more than that the page was loaded, from a request that the markup
//! asks for.
//!
//! There is no switch that turns any of this off. Tests that need a "public"
//! server on 127.0.0.1 say so to the network client
//! ([`lean_net::ClientConfig::test_address_spaces`]).

mod ahead;
mod blocked;
mod csp;
mod documents;
mod fetch;
mod frame;
mod fullscreen;
mod integrity;
mod judge;
mod made;
mod meta;
mod metadata;
pub(crate) use metadata::NavigationMetadata;
mod navigate;
mod origin;
mod page;
mod permissions;
mod preloads;
mod script;
mod service;
mod socket;
mod timing;
mod violation;

/// Whether `require-trusted-types-for` and `trusted-types` count. Off until the
/// engine has passed its second review; only tests switch it on.
#[doc(hidden)]
pub static TRUSTED_TYPES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn has_trusted_types() -> bool {
    TRUSTED_TYPES.load(std::sync::atomic::Ordering::Relaxed)
}

pub use csp::{CspSubject, CspUse, Policy};
pub use fetch::{
    fetch_subresource, Pieces, StreamPart, Upload, Credentials, Destination, RequestMode, SubresourceRequest, SubresourceResponse, Tainting,
};
pub use integrity::integrity_matches;
pub use documents::{Away, Documents, Embedder, Landed};
pub use judge::Judge;
pub use made::MadePage;
pub use navigate::{Confinement, FormRules, Initiator};
pub(crate) use csp::declared_type;
pub(crate) use ahead::Ahead;
pub(crate) use frame::{Embedding, Framing};
pub(crate) use service::asks_for;
pub(crate) use origin::is_trustworthy;
pub(crate) use fetch::{is_javascript, ask_for_frame, document_of, fetch_for_service, is_in_page_process, preconnect, stream_subresource, Carriage, Part};
pub(crate) use navigate::{fetch_document, Piece};
pub use origin::{Origin, ReferrerPolicy};
pub(crate) use page::element_nonce;
pub use page::PageSecurity;
pub use permissions::{Permission, PermissionAsk, WantsPermission, POINTER_HELD};
pub(crate) use script::ScriptContext;
