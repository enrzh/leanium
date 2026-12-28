//! Compact date and colour choices using the same popup as select.

use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

const COLORS: &[(&str, &str)] = &[
    ("Black", "#000000"),
    ("White", "#ffffff"),
    ("Red", "#ff0000"),
    ("Orange", "#ffa500"),
    ("Yellow", "#ffff00"),
    ("Green", "#008000"),
    ("Lime", "#00ff00"),
    ("Teal", "#008080"),
    ("Blue", "#0000ff"),
    ("Purple", "#800080"),
    ("Pink", "#ffc0cb"),
    ("Gray", "#808080"),
];

fn days(y: u32, m: u32) -> u32 {
    match m {
        2 if y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    }
}

fn date(s: &str) -> Option<(u32, u32, u32)> {
    if s.len() != 10 {
        return None;
    }
    let (year, rest) = s.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    if year.len() != 4
        || month.len() != 2
        || day.len() != 2
        || !s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let (y, m, d) = (year.parse().ok()?, month.parse().ok()?, day.parse().ok()?);
    (y > 0 && (1..=days(y, m)).contains(&d)).then_some((y, m, d))
}

fn today() -> (u32, u32, u32) {
    let mut n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86400;
    for y in 1970..=9999 {
        for m in 1..=12 {
            let count = u64::from(days(y, m));
            if n < count {
                return (y, m, n as u32 + 1);
            }
            n -= count;
        }
    }
    (9999, 12, 31)
}

fn allowed(doc: &Document, node: NodeId, day: (u32, u32, u32)) -> bool {
    let limit = |name| doc.attr(node, name).and_then(|s| date(s.trim()));
    let min = limit(a::MIN);
    if min.is_some_and(|m| day < m) || limit(a::MAX).is_some_and(|m| day > m) {
        return false;
    }
    let Some(step) = doc
        .attr_by_name(node, "step")
        .map(str::trim)
        .filter(|s| !s.starts_with('+') && !s.split(['e', 'E']).next().unwrap_or("").ends_with('.'))
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
    else {
        return true; // any or the default of one day
    };
    let ordinal = |(y, m, d): (u32, u32, u32)| {
        let n = y - 1;
        365 * n + n / 4 - n / 100 + n / 400 + (1..m).map(|month| days(y, month)).sum::<u32>() + d
    };
    let base = min
        .or_else(|| doc.attr(node, a::VALUE).and_then(date))
        .unwrap_or((1970, 1, 1));
    let count = f64::from(ordinal(day).abs_diff(ordinal(base))) / step;
    (count - count.round()).abs() < 1e-7
}

pub(super) fn available(doc: &Document, node: NodeId) -> bool {
    matches!(
        forms::input_type(doc, node).as_deref(),
        Some("date" | "color")
    ) && !forms::is_disabled(doc, node)
        && doc.attr(node, a::READONLY).is_none()
}

pub(super) struct Choices {
    color: bool,
    values: Vec<String>,
}

impl Choices {
    pub(super) fn for_field(doc: &Document, node: NodeId) -> Option<Self> {
        if !available(doc, node) {
            return None;
        }
        let color = forms::input_type(doc, node).as_deref() == Some("color");
        let values = if color {
            COLORS.iter().map(|(_, v)| v.to_string()).collect()
        } else {
            let mut day = doc.current_value(node).and_then(date).unwrap_or_else(today);
            if let Some(min) = doc.attr(node, a::MIN).and_then(|s| date(s.trim())) {
                day = day.max(min)
            }
            if let Some(max) = doc.attr(node, a::MAX).and_then(|s| date(s.trim())) {
                day = day.min(max)
            }
            let (y, m, _) = day;
            (1..=days(y, m))
                .filter(|&d| allowed(doc, node, (y, m, d)))
                .map(|d| format!("{y:04}-{m:02}-{d:02}"))
                .collect()
        };
        Some(Self { color, values })
    }

    pub(super) fn menu(&self, value: &str) -> (Vec<(String, bool)>, Option<usize>) {
        let options = self
            .values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let label = if self.color {
                    format!("{}  {v}", COLORS[i].0)
                } else {
                    v.clone()
                };
                (label, true)
            })
            .collect();
        (
            options,
            self.values
                .iter()
                .position(|v| v.eq_ignore_ascii_case(value)),
        )
    }
}

impl PageSession<'_> {
    pub(super) fn open_picker(&mut self, node: NodeId, x: Option<f32>) -> bool {
        if self.input.focus != Some(node) || !self.engine.doc(|d| available(d, node)) {
            return false;
        }
        let Some((rect, fixed)) = self.rect_of(node) else {
            return false;
        };
        if let Some(x) = x {
            let scroll = if fixed { 0.0 } else { self.scroll().0 };
            if x + scroll < rect.right() - 20.0 && self.input.edit.is_some() {
                return false;
            }
        }
        let Some(choices) = self.engine.doc(|d| Choices::for_field(d, node)) else {
            return false;
        };
        let (options, selected) = self
            .engine
            .doc(|d| choices.menu(d.current_value(node).unwrap_or("")));
        if options.is_empty() {
            return false;
        }
        self.input.picker = Some(choices);
        self.input.popup = Some(node);
        self.updates.push(Update::Popup(Some(Popup {
            rect,
            fixed,
            options,
            selected,
        })));
        true
    }

    pub(super) fn pick(&mut self, node: NodeId, choices: Choices, index: usize) {
        let Some(value) = choices.values.get(index) else {
            return;
        };
        let ok = self.engine.doc(|d| {
            connected(d, node)
                && available(d, node)
                && (forms::input_type(d, node).as_deref() == Some("color")) == choices.color
                && (choices.color || date(value).is_some_and(|day| allowed(d, node, day)))
                && d.current_value(node) != Some(value.as_str())
        });
        if !ok {
            return;
        }
        if choices.color {
            self.remember(node);
            self.set_value(node, Some(value));
            self.fire_plain(node, "input", true);
            self.fire_plain(node, "change", true);
            self.judge(&[node]);
        } else if self.input.edit.as_ref().is_some_and(|e| e.node == node) {
            self.change_text("insertReplacementText", Some(value), |t| t.set(value));
            self.report_change();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picker_filters_and_rechecks_date_steps() {
        let mut d = lean_dom::parse_html(
            b"<input type=date min=2024-02-01 max=2024-02-04 step=2 value=2024-02-01>",
            None,
        );
        let id = d
            .descendants(d.root())
            .find(|&n| d.tag(n) == Some(a::INPUT))
            .unwrap();
        let c = Choices::for_field(&d, id).unwrap();
        assert_eq!(c.values, ["2024-02-01", "2024-02-03"]);
        d.set_attr(id, "step", "3").unwrap();
        assert!(!allowed(&d, id, date(&c.values[1]).unwrap()));
    }

    #[test]
    fn month_choices_obey_limits_and_leap_years() {
        let d = lean_dom::parse_html(b"<input type=date min=2024-02-27 value=2024-02-28>", None);
        let id = d
            .descendants(d.root())
            .find(|&n| d.tag(n) == Some(a::INPUT))
            .unwrap();
        let c = Choices::for_field(&d, id).unwrap();
        assert_eq!(c.values, ["2024-02-27", "2024-02-28", "2024-02-29"]);
        assert_eq!(c.menu("2024-02-28").1, Some(1));
        assert_eq!(date("2100-02-29"), None);
    }
}
