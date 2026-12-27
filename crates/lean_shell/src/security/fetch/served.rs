//! Answers of service workers, on their way to the document. They pass the same
//! checks as those from the network; and requests that no service worker hears of.

use std::time::Duration;

use lean_js::FetchOptions;
use lean_net::Client;
use lean_style::Url;

use super::{checks_integrity, integrity_matches, parse_integrity, refuse, type_check, Failure, Part, SubresourceRequest, SubresourceResponse, Tainting};
use crate::security::csp::CspSubject;
use crate::security::page::PageSecurity;
use crate::service::Reply;

/// Fetches a script for a service worker, for the page that registers it or
/// for itself. The network answers.
pub(crate) fn fetch_for_service(
    client: &Client,
    page: &PageSecurity,
    request: &SubresourceRequest,
    options: FetchOptions,
    timeout: Duration,
    max_bytes: usize,
) -> Result<SubresourceResponse, (&'static str, String)> {
    super::run(client, page, request, timeout, max_bytes, None, Some((options, false))).map_err(|failure| {
        let name = if matches!(failure, Failure::Mime(_)) { "SecurityError" } else { "TypeError" };
        (name, failure.tell(page, request))
    })
}

/// Takes the answer of a service worker for a request to `asked`.
pub(super) fn check(
    page: &PageSecurity,
    request: &SubresourceRequest,
    id: Option<u32>,
    reply: Reply,
    asked: &Url,
    max_bytes: usize,
    sink: Option<&mut dyn FnMut(Part) -> bool>,
) -> Result<SubresourceResponse, Failure> {
    let Reply { head, tainting, redirected, mut body, .. } = reply;
    // The policies are for where it came from, too.
    let last = Url::parse(&head.final_url).map_err(|e| Failure::Refused(e.to_string()))?;
    if last != *asked {
        let subject = CspSubject {
            nonce: &request.nonce,
            integrity: request.integrity.first().map_or("", String::as_str),
            parser_inserted: request.parser_inserted,
            redirected_from: Some(asked),
            of_sheet: request.of_sheet,
        };
        page.check_url(request.destination.csp(), &last, subject).map_err(Failure::Refused)?;
    }
    let good = (200..300).contains(&head.status);
    if good {
        type_check(&head, request.destination).map_err(Failure::Refused)?;
    }
    // The worker saw no more than it may.
    let mut result = SubresourceResponse { response: head, tainting, redirected, exposed: vec!["*".to_owned()] };
    let mut size = 0_usize;
    let mut next = move || -> Option<Result<Vec<u8>, Failure>> {
        let piece = body.next()?;
        size = size.saturating_add(piece.as_ref().map_or(0, Vec::len));
        if size > max_bytes {
            return Some(Err(Failure::Network(format!("response larger than {max_bytes} bytes"))));
        }
        Some(piece.map_err(Failure::Network))
    };
    let sink = match sink {
        Some(sink) if !checks_integrity(request) => {
            page.note_response(request.destination, id, &result, &result.response.final_url, false);
            let mut wanted = sink(Part::Head(result.clone()));
            while wanted {
                let Some(piece) = next() else { break };
                wanted = sink(Part::Data(&piece?));
            }
            return Ok(result);
        }
        sink => sink,
    };
    while let Some(piece) = next() {
        result.response.body.extend(piece?);
    }
    for integrity in request.integrity.iter().filter(|i| good && !parse_integrity(i).is_empty()) {
        if tainting == Tainting::Opaque {
            return refuse("integrity can only be checked with CORS; the element needs a crossorigin attribute");
        }
        if !integrity_matches(integrity, &result.response.body) {
            return refuse("the content does not match the integrity attribute");
        }
    }
    page.note_response(request.destination, id, &result, &result.response.final_url, false);
    if let Some(sink) = sink {
        sink(Part::Head(result.clone()));
    }
    Ok(result)
}
