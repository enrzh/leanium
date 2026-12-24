//! What `securitypolicyviolation` tells a page about its own policies.
//!
//! Requests are checked on other threads, so what was refused is collected here
//! and told as tasks of the document. A page may only learn what it knows: of a
//! request the URL that it has asked for itself, never where a server of another
//! origin has led it, and of anything but `http(s)` only the scheme.

use std::collections::HashSet;
use std::sync::Arc;

use lean_js::PolicyViolation;
use lean_style::Url;

use super::csp::{CspUse, Policy};
use super::page::PageSecurity;

/// More are not told before the page has heard of these.
const MAX_WAITING: usize = 1000;
/// So much of a text is a sample.
const SAMPLE: usize = 40;

/// A decision against the page, or one that would be.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Violation {
    enforced: bool,
    blocked: String,
    directive: &'static str,
    policy: Arc<str>,
    sample: String,
}

#[derive(Debug, Default)]
pub(super) struct Violations {
    waiting: Vec<Violation>,
    /// Of resources that are asked for more than once, such as ahead of the
    /// document and by it.
    told: HashSet<Violation>,
}

/// A URL as a report may have it.
fn stripped(url: &Url) -> String {
    if !matches!(url.scheme(), "http" | "https") {
        return url.scheme().to_owned();
    }
    let mut url = url.clone();
    url.set_fragment(None);
    // Never fails for these schemes.
    let _ = (url.set_username(""), url.set_password(None));
    url.into()
}

pub(super) fn sample(text: &str) -> String {
    text.chars().take(SAMPLE).collect()
}

impl PageSecurity {
    fn violate(&self, policy: &Policy, directive: &'static str, blocked: String, sample: String, once: bool) {
        if self.silent {
            return;
        }
        let new = Violation { enforced: !policy.report_only, blocked, directive, policy: policy.text.clone(), sample };
        let all = &mut *self.violations();
        if all.waiting.len() >= MAX_WAITING || once && (all.told.len() >= MAX_WAITING || !all.told.insert(new.clone())) {
            return;
        }
        all.waiting.push(new);
    }

    /// A resource. `asked` is the URL before all redirects.
    pub(super) fn violated_by_url(&self, policy: &Policy, kind: CspUse, asked: &Url) {
        let once = matches!(kind, CspUse::Script | CspUse::Style | CspUse::Image | CspUse::Font);
        self.violate(policy, kind.directive(), stripped(asked), String::new(), once);
    }

    /// Source text in the document.
    pub(super) fn violated_by_text(&self, policy: &Policy, kind: CspUse, text: &str) {
        let sample = if policy.wants_sample(kind.directives()) { sample(text) } else { String::new() };
        self.violate(policy, kind.directive(), "inline".into(), sample, false);
    }

    /// Text that is to be compiled. `blocked` is `eval` or `wasm-eval`.
    pub(super) fn violated_by_code(&self, policy: &Policy, blocked: &str, text: &str) {
        let sample = if policy.wants_sample(&["script-src", "default-src"]) { sample(text) } else { String::new() };
        self.violate(policy, "script-src", blocked.to_owned(), sample, false);
    }

    /// `base-uri` and `form-action`; `to` is where a form goes.
    pub(super) fn violated_by_place(&self, policy: &Policy, directive: &'static str, to: Option<&Url>) {
        self.violate(policy, directive, to.map_or("inline".to_owned(), stripped), String::new(), false);
    }

    /// `blocked` is `trusted-types-policy` or `trusted-types-sink`.
    pub(super) fn violated_by_type(&self, policy: &Policy, directive: &'static str, blocked: &str, sample: String) {
        self.violate(policy, directive, blocked.to_owned(), sample, false);
    }

    pub(crate) fn has_violations(&self) -> bool {
        !self.violations().waiting.is_empty()
    }

    /// The events that are due. `referrer` is that of the document.
    pub(crate) fn take_violations(&self, referrer: Option<&str>) -> Vec<PolicyViolation> {
        let waiting = std::mem::take(&mut self.violations().waiting);
        if waiting.is_empty() {
            return Vec::new();
        }
        let document = stripped(self.shown().0);
        let referrer = referrer.and_then(|r| Url::parse(r).ok()).map(|r| stripped(&r)).unwrap_or_default();
        let status = self.status();
        let event = |v: Violation| PolicyViolation {
            enforced: v.enforced,
            document: document.clone(),
            referrer: referrer.clone(),
            blocked: v.blocked,
            directive: v.directive.to_owned(),
            policy: v.policy.to_string(),
            sample: v.sample,
            status,
            // Not known, so no script of another origin is named by mistake.
            source: String::new(),
            line: 0,
            column: 0,
        };
        waiting.into_iter().map(event).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_in_reports() {
        for (url, want) in [
            ("https://me:secret@a.test/x?y#z", "https://a.test/x?y"),
            ("data:text/html,secret", "data"),
            ("blob:https://a.test/123", "blob"),
            ("about:srcdoc", "about"),
            ("file:///home/me/x", "file"),
        ] {
            assert_eq!(stripped(&Url::parse(url).unwrap()), want);
        }
        assert_eq!(sample(&"\u{e4}".repeat(50)).chars().count(), 40);
    }
}
