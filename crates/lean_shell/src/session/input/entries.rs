//! What the browser adds to text fields: dates and times may be typed as people write them, and
//! the entries of a `<datalist>` can be chosen.

use lean_dom::{atoms as a, Document, NodeId};

use super::super::*;
use super::*;

/// The entries of the `<datalist>` of a field that contain what is in it: label and value.
pub(super) fn suggestions(doc: &Document, field: NodeId) -> Vec<(String, String)> {
    if forms::text_kind(doc, field) != Some(TextKind::Line) || forms::is_disabled(doc, field) || doc.attr_by_name(field, "readonly").is_some() {
        return Vec::new();
    }
    let Some(id) = doc.attr_by_name(field, "list").and_then(|id| doc.atom(id)) else { return Vec::new() };
    let is_list = |n: &NodeId| doc.id(*n) == Some(id) && doc.is_html_element(*n) && doc.tag(*n) == Some(a::DATALIST);
    let Some(list) = doc.descendants(forms::tree_of(doc, field)).find(is_list) else { return Vec::new() };
    let typed = forms::value(doc, field).to_lowercase();
    let entry = |o: NodeId| {
        let (label, value) = (forms::option_label(doc, o), forms::option_value(doc, o));
        let label = if label.is_empty() || label == value { value.clone() } else { format!("{value}  {label}") };
        (label, value)
    };
    let all = forms::options(doc, list).into_iter().filter(|&o| !forms::is_disabled(doc, o)).map(entry);
    all.filter(|(label, value)| !value.is_empty() && label.to_lowercase().contains(&typed)).take(200).collect()
}

/// The numbers in a text and what is between the first two.
fn numbers(text: &str) -> (Vec<&str>, char) {
    let all = text.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).collect();
    (all, text.trim_start().chars().find(|c| !c.is_ascii_digit()).unwrap_or(' '))
}

fn year(text: &str) -> Option<u32> {
    let y: u32 = text.parse().ok()?;
    match text.len() {
        4 => (y > 0).then_some(y),
        2 => Some(if y < 50 { 2000 + y } else { 1900 + y }),
        _ => None,
    }
}

fn date_of(y: Option<u32>, m: &str, d: &str) -> Option<String> {
    let (y, m, d): (u32, u32, u32) = (y?, m.parse().ok()?, d.parse().ok()?);
    let last = match m {
        2 if y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    (1..=last).contains(&d).then(|| format!("{y:04}-{m:02}-{d:02}"))
}

/// 24.12.2026, 24.12.26, 12/24/2026, 24122026 and 2026-12-24.
fn date(text: &str) -> Option<String> {
    let (all, between) = numbers(text);
    match all[..] {
        [y, m, d] if y.len() == 4 => date_of(year(y), m, d),
        // Whoever writes this way begins with the month, if that can be.
        [m, d, y] if between == '/' => date_of(year(y), m, d).or_else(|| date_of(year(y), d, m)),
        [d, m, y] => date_of(year(y), m, d),
        [all] if all.len() == 8 => {
            date_of(year(&all[4..]), &all[2..4], &all[..2]).or_else(|| date_of(year(&all[..4]), &all[4..6], &all[6..]))
        }
        _ => None,
    }
}

/// 9:30, 9.30, 0930, 9 and 9:30 pm.
fn time(text: &str) -> Option<String> {
    let (all, _) = numbers(text);
    let (h, m, s) = match all[..] {
        [all] if all.len() == 4 => (&all[..2], &all[2..], None),
        [h] => (h, "0", None),
        [h, m] => (h, m, None),
        [h, m, s] => (h, m, Some(s)),
        _ => return None,
    };
    let (mut h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    let lower = text.to_ascii_lowercase();
    match h {
        1..=11 if lower.contains("pm") => h += 12,
        12 if lower.contains("am") => h = 0,
        _ => {}
    }
    let s: Option<u32> = s.map(str::parse).transpose().ok()?;
    (h < 24 && m < 60 && s.is_none_or(|s| s < 60)).then(|| match s {
        Some(s) => format!("{h:02}:{m:02}:{s:02}"),
        None => format!("{h:02}:{m:02}"),
    })
}

/// The value that HTML wants for what the user has typed into a field of this type, if the
/// type asks for a date or a time and it is one.
fn understood(kind: &str, text: &str) -> Option<String> {
    if text.len() > 40 || !text.is_ascii() {
        return None;
    }
    match kind {
        "date" => date(text),
        "time" => time(text),
        "month" => {
            let (all, _) = numbers(text);
            let whole = match all[..] {
                [y, m] if y.len() == 4 => date_of(year(y), m, "1"),
                [m, y] => date_of(year(y), m, "1"),
                _ => None,
            }?;
            whole.get(..7).map(str::to_owned)
        }
        "datetime-local" => {
            let text = text.trim();
            let (d, t) = text.split_once(['T', ' ', ','])?;
            Some(format!("{}T{}", date(d)?, time(t)?))
        }
        _ => None,
    }
}

impl PageSession<'_> {
    /// Writes a date or a time that was typed the way that HTML wants it.
    pub(super) fn settle_entry(&mut self) {
        let Some((node, typed)) = self.input.edit.as_ref().map(|e| (e.node, e.text.text().to_owned())) else { return };
        let kind = self.engine.doc(|d| forms::input_type(d, node)).unwrap_or_default();
        // Fractions of seconds and the like, which script has put in, stay.
        if let Some(value) = understood(&kind, &typed).filter(|v| !typed.starts_with(v.as_str())) {
            self.change_text("insertReplacementText", Some(&value), |t| t.set(&value));
        }
    }

    /// Shows what the page suggests for the field with the keyboard, if it does.
    pub(super) fn suggest(&mut self) -> bool {
        let Some(node) = self.input.edit.as_ref().map(|e| e.node) else { return false };
        let any = self.engine.doc(|d| !suggestions(d, node).is_empty());
        if any {
            self.open_popup(node);
        }
        any
    }

    pub(super) fn take_suggestion(&mut self, node: NodeId, index: usize) {
        if self.input.edit.as_ref().is_none_or(|e| e.node != node) {
            return;
        }
        let chosen = self.engine.doc(|d| suggestions(d, node).into_iter().nth(index));
        if let Some((_, value)) = chosen {
            self.change_text("insertReplacementText", Some(&value), |t| t.set(&value));
            self.report_change();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::understood;

    #[test]
    fn dates_and_times_as_people_write_them() {
        for (kind, typed, want) in [
            ("date", "24.12.2026", "2026-12-24"),
            ("date", "4.1.26", "2026-01-04"),
            ("date", "24122026", "2026-12-24"),
            ("date", "20261224", "2026-12-24"),
            ("date", "12/24/2026", "2026-12-24"),
            ("date", "24/12/2026", "2026-12-24"),
            ("date", "2026-12-24", "2026-12-24"),
            ("date", "29.2.2024", "2024-02-29"),
            ("date", "29.2.2026", ""),
            ("date", "31.4.2026", ""),
            ("date", "24.12.", ""),
            ("date", "morgen", ""),
            ("time", "9:30", "09:30"),
            ("time", "0930", "09:30"),
            ("time", "9:30 pm", "21:30"),
            ("time", "12:05 am", "00:05"),
            ("time", "25:00", ""),
            ("time", "23:59:58", "23:59:58"),
            ("month", "12.2026", "2026-12"),
            ("month", "2026-02", "2026-02"),
            ("month", "13.2026", ""),
            ("datetime-local", "24.12.2026 9:30", "2026-12-24T09:30"),
            ("text", "24.12.2026", ""),
        ] {
            assert_eq!(understood(kind, typed).unwrap_or_default(), want, "{kind} {typed}");
        }
        understood("date", &"9".repeat(40));
        understood("time", "99999999999999999999:1");
    }
}
