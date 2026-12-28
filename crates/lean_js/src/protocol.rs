//! Secure-context custom scheme registration.
use crate::bindings::{throw_dom, Args, Ret, Scope};
use crate::{ffi, strings::to_text};

fn allowed(s: &str) -> bool {
    matches!(
        s,
        "bitcoin"
            | "ftp"
            | "ftps"
            | "geo"
            | "im"
            | "irc"
            | "ircs"
            | "magnet"
            | "mailto"
            | "matrix"
            | "mms"
            | "news"
            | "nntp"
            | "openpgp4fpr"
            | "sftp"
            | "sip"
            | "sms"
            | "smsto"
            | "ssh"
            | "tel"
            | "urn"
            | "webcal"
            | "wtai"
            | "xmpp"
    ) || s
        .strip_prefix("web+")
        .is_some_and(|tail| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_lowercase()))
}

pub(crate) fn change(scope: Scope, args: Args, _rv: Ret) {
    let (Some(scheme), Some(template)) = (to_text(scope, args.get(0)), to_text(scope, args.get(1)))
    else {
        return;
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme.len() > 128 || !allowed(&scheme) {
        return throw_dom(scope, "SecurityError", "This scheme cannot be registered");
    }
    let shared = ffi::shared(scope);
    let url = shared.state.borrow_mut().resolve(&template);
    let Some(url) = url.filter(|u| u.as_str().len() <= 8192 && u.as_str().contains("%s")) else {
        return throw_dom(
            scope,
            "SyntaxError",
            "A valid handler URL with %s is required",
        );
    };
    let page = url::Url::parse(&shared.state.borrow().url).ok();
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || !page.is_some_and(|p| p.origin() == url.origin())
        || !shared.place.is_main()
        || shared.place.sandbox.get().is_some()
    {
        return throw_dom(
            scope,
            "SecurityError",
            "A same-origin HTTPS handler is required",
        );
    }
    let remove = args.get(2).is_true();
    if remove || shared.state.borrow().live.activation(shared.now()).1 {
        shared
            .host
            .borrow_mut()
            .protocol_handler(&scheme, url.as_str(), remove);
    }
}

#[test]
fn web_prefix_only_allows_letters() {
    assert!(allowed("mailto") && allowed("web+maps"));
    for s in ["https", "file", "web+", "web+x1", "javascript", "data"] {
        assert!(!allowed(s))
    }
}
