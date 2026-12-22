//! Counting the CSS that has no effect because it was not understood.

use std::collections::HashMap;

/// Different reasons kept per sheet; the rest is counted together.
const MAX_REASONS: usize = 200;
/// Longest piece of source text in a reason.
const MAX_TEXT: usize = 48;

/// CSS that was dropped while parsing, by reason. See
/// [`StyleMap::dropped_css`](crate::StyleMap::dropped_css).
///
/// Invalid CSS counts as well, as do hacks for old browsers, so the numbers
/// are for comparing pages and finding missing features. They are not a
/// measure of quality.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DroppedCss {
    /// Style rules without effect because of their selectors.
    pub rules: usize,
    /// At-rules that are not known or not valid, with everything in them.
    pub at_rules: usize,
    /// Declarations with a name or a value that is not understood.
    pub declarations: usize,
    /// Why, and how often, most frequent first: `selector ::foo`,
    /// `at-rule @scope`, `property zoom` or `value display: ruby`.
    pub reasons: Vec<(Box<str>, usize)>,
}

/// Counts while a sheet is parsed and afterwards.
#[derive(Clone, Debug, Default)]
pub(crate) struct Counter {
    rules: usize,
    at_rules: usize,
    declarations: usize,
    reasons: HashMap<Box<str>, usize>,
}

/// The beginning of a piece of CSS on one line.
fn cut(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(word.chars().take(MAX_TEXT + 1));
        if out.len() > MAX_TEXT {
            let end = out
                .char_indices()
                .map(|c| c.0)
                .take_while(|i| *i <= MAX_TEXT);
            out.truncate(end.last().unwrap_or(0));
            out.push_str("...");
            break;
        }
    }
    out
}

impl Counter {
    fn add(&mut self, reason: String, n: usize) {
        if let Some(count) = self.reasons.get_mut(reason.as_str()) {
            *count += n;
        } else {
            let known = self.reasons.len() < MAX_REASONS;
            let reason = if known { reason } else { "other".into() };
            *self.reasons.entry(reason.into()).or_default() += n;
        }
    }

    /// A style rule; `name` is the pseudo-class or pseudo-element at fault.
    pub fn rule(&mut self, selectors: &str, name: Option<&str>) {
        self.rules += 1;
        self.add(format!("selector {}", cut(name.unwrap_or(selectors))), 1);
    }

    pub fn at_rule(&mut self, name: &str) {
        self.at_rules += 1;
        self.add(format!("at-rule @{}", cut(&name.to_ascii_lowercase())), 1);
    }

    pub fn declaration(&mut self, known: bool, name: &str, value: &str) {
        self.declarations += 1;
        let name = name.to_ascii_lowercase();
        let reason = match known {
            true => format!("value {name}: {value}"),
            false => format!("property {name}"),
        };
        self.add(cut(&reason), 1);
    }

    pub fn merge(&mut self, other: &Counter) {
        self.rules += other.rules;
        self.at_rules += other.at_rules;
        self.declarations += other.declarations;
        // In a fixed order, so that the same ones fall under the limit.
        let mut all: Vec<_> = other.reasons.iter().collect();
        all.sort();
        for (reason, n) in all {
            self.add(reason.to_string(), *n);
        }
    }

    pub fn list(&self) -> DroppedCss {
        let mut reasons: Vec<_> = self.reasons.iter().map(|(r, n)| (r.clone(), *n)).collect();
        reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        DroppedCss {
            rules: self.rules,
            at_rules: self.at_rules,
            declarations: self.declarations,
            reasons,
        }
    }

    pub fn bytes(&self) -> usize {
        self.reasons.capacity() * 25 + self.reasons.keys().map(|k| k.len()).sum::<usize>()
    }
}
