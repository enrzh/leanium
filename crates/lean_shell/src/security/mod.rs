//! The security model of the web: who may load, read and run what.
//!
//! * `origin`: origins, sites and referrer policies (HTML, Referrer Policy).
//! * `csp`: Content Security Policy Level 3.
//! * `integrity`: Subresource Integrity.
//! * `page`: [`PageSecurity`], what a document is and allows, and its inline content.
//! * `fetch`: the one way to the network for everything but the document
//!   itself: mixed content, policies, CORS with preflights, tainting,
//!   cookies, private networks, MIME type checks (Fetch, Mixed Content).
//! * `script`: answers for the script engine, and what script says about its
//!   requests.
//! * `navigate`: fetching the document.
//!
//! There is no switch that turns any of this off. Tests that need a "public"
//! server on 127.0.0.1 say so to the network client
//! ([`lean_net::ClientConfig::test_address_spaces`]).

mod csp;
mod fetch;
mod integrity;
mod navigate;
mod origin;
mod page;
mod script;

pub use csp::{CspSubject, CspUse, Policy};
pub use fetch::{
    fetch_subresource, Credentials, Destination, RequestMode, SubresourceRequest, SubresourceResponse, Tainting,
};
pub use integrity::integrity_matches;
pub use navigate::{FormRules, Initiator};
pub(crate) use fetch::preconnect;
pub(crate) use navigate::{fetch_document, Piece};
pub use origin::{Origin, ReferrerPolicy};
pub(crate) use page::element_nonce;
pub use page::PageSecurity;
pub(crate) use script::ScriptContext;
