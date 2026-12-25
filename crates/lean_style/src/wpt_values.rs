//! Runs the values in the interpolation tests of the Web Platform Tests, if a
//! checkout is there (`LEANIUM_WPT`, or where this project keeps it). The
//! files are only read. `WPT_SHOW=text` prints what is wrong in the files with
//! that in their name.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use lean_dom::NodeId;

use crate::properties::Value;
use crate::shorthands::{Flow, Property};
use crate::space::matrix;
use crate::values::TransformOp;
use crate::*;

/// What the scripts are made of, as far as it is needed.
#[derive(Clone, Debug)]
enum Js {
    Text(String),
    Number(f64),
    List(Vec<Js>),
    Object(Vec<(String, Js)>),
    Neutral,
    Other,
}

impl Js {
    fn text(&self) -> String {
        match self {
            Js::Text(s) => s.clone(),
            Js::Number(n) => n.to_string(),
            _ => String::new(),
        }
    }
    fn get(&self, name: &str) -> Option<&Js> {
        match self {
            Js::Object(all) => all.iter().find(|(k, _)| k == name).map(|(_, v)| v),
            _ => None,
        }
    }
}

struct Script<'s> {
    s: &'s [u8],
    i: usize,
    vars: HashMap<String, Js>,
}

impl Script<'_> {
    fn blank(&mut self) {
        loop {
            match self.s.get(self.i..).unwrap_or(&[]) {
                [c, ..] if c.is_ascii_whitespace() => self.i += 1,
                [b'/', b'/', ..] => {
                    while self.s.get(self.i).is_some_and(|c| *c != b'\n') {
                        self.i += 1;
                    }
                }
                [b'/', b'*', ..] => {
                    self.i += 2;
                    while !self.s[self.i..].starts_with(b"*/") && self.i < self.s.len() {
                        self.i += 1;
                    }
                    self.i += 2;
                }
                _ => return,
            }
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        self.blank();
        let yes = self.s.get(self.i) == Some(&c);
        self.i += yes as usize;
        yes
    }
    fn word(&mut self) -> String {
        self.blank();
        let from = self.i;
        let is = |c: &u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'.');
        while self.s.get(self.i).is_some_and(is) {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[from..self.i]).into()
    }
    fn string(&mut self) -> Option<String> {
        let end = self.s[self.i];
        self.i += 1;
        let mut out = Vec::new();
        loop {
            match *self.s.get(self.i)? {
                c if c == end => break,
                b'\\' => {
                    self.i += 1;
                    out.push(*self.s.get(self.i)?);
                }
                b'$' if end == b'`' && self.s.get(self.i + 1) == Some(&b'{') => {
                    self.i += 2;
                    out.extend(self.sum()?.text().bytes());
                    if !self.eat(b'}') {
                        return None;
                    }
                    continue;
                }
                c => out.push(c),
            }
            self.i += 1;
        }
        self.i += 1;
        String::from_utf8(out).ok()
    }
    fn sum(&mut self) -> Option<Js> {
        let mut a = self.product()?;
        loop {
            let plus = self.eat(b'+');
            if !plus && !self.eat(b'-') {
                return Some(a);
            }
            let b = self.product()?;
            a = match (&a, &b) {
                (Js::Number(a), Js::Number(b)) if plus => Js::Number(a + b),
                (Js::Number(a), Js::Number(b)) => Js::Number(a - b),
                _ if plus => Js::Text(a.text() + &b.text()),
                _ => return None,
            };
        }
    }
    fn product(&mut self) -> Option<Js> {
        let mut a = self.one()?;
        loop {
            let times = self.eat(b'*');
            if !times && !self.eat(b'/') {
                return Some(a);
            }
            let (Js::Number(x), Js::Number(y)) = (&a, self.one()?) else {
                return None;
            };
            a = Js::Number(if times { x * y } else { x / y });
        }
    }
    fn one(&mut self) -> Option<Js> {
        self.blank();
        match *self.s.get(self.i)? {
            b'\'' | b'"' | b'`' => self.string().map(Js::Text),
            b'-' => {
                self.i += 1;
                match self.one()? {
                    Js::Number(n) => Some(Js::Number(-n)),
                    _ => None,
                }
            }
            b'(' => {
                self.i += 1;
                let v = self.sum()?;
                self.eat(b')').then_some(v)
            }
            b'[' => {
                self.i += 1;
                let mut all = Vec::new();
                while !self.eat(b']') {
                    all.push(self.sum()?);
                    self.eat(b',');
                }
                Some(Js::List(all))
            }
            b'{' => {
                self.i += 1;
                let mut all = Vec::new();
                while !self.eat(b'}') {
                    self.blank();
                    let name = match *self.s.get(self.i)? {
                        b'\'' | b'"' => self.string()?,
                        b'[' => {
                            self.i += 1;
                            let v = self.sum()?.text();
                            self.eat(b']');
                            v
                        }
                        _ => self.word(),
                    };
                    if self.eat(b':') {
                        let v = self.sum()?;
                        all.push((name, v));
                    } else {
                        all.push((name.clone(), self.vars.get(&name)?.clone()));
                    }
                    self.eat(b',');
                }
                Some(Js::Object(all))
            }
            c if c.is_ascii_digit() || c == b'.' => self.word().parse().ok().map(Js::Number),
            _ => {
                let name = self.word();
                if let Some(f) = name.strip_prefix("Math.") {
                    if f == "PI" {
                        return Some(Js::Number(std::f64::consts::PI));
                    }
                    self.eat(b'(');
                    let Js::Number(v) = self.sum()? else {
                        return None;
                    };
                    self.eat(b')');
                    return Some(Js::Number(match f {
                        "cos" => v.cos(),
                        "sin" => v.sin(),
                        "tan" => v.tan(),
                        "sqrt" => v.sqrt(),
                        "exp" => v.exp(),
                        "log" => v.ln(),
                        _ => return None,
                    }));
                }
                if name == "neutralKeyframe" {
                    return Some(Js::Neutral);
                }
                if let Some(v) = self.vars.get(&name) {
                    return Some(v.clone());
                }
                let known = !name.is_empty() && self.s.get(self.i) != Some(&b'(');
                (known && !name.starts_with("function")).then_some(Js::Other)
            }
        }
    }
}

/// A call of one of the test functions, with its arguments.
type Call = (&'static str, Js, Js, Js);

const CALLS: [&str; 9] = [
    "fuzzy_test_computed_color",
    "fuzzy_test_valid_color",
    "test_valid_value",
    "test_invalid_value",
    "test_computed_value",
    "test_interpolation",
    "test_no_interpolation",
    "test_not_animatable",
    "test_composition",
];

/// Also returns how many calls could not be read.
fn calls(page: &str) -> (Vec<Call>, usize) {
    let mut out = Vec::new();
    let mut lost = 0;
    let mut s = Script {
        s: page.as_bytes(),
        i: 0,
        vars: HashMap::new(),
    };
    let mut at_word = true;
    while s.i < s.s.len() {
        let here = &s.s[s.i..];
        if here.starts_with(b"//") || here.starts_with(b"/*") {
            s.blank();
            continue;
        }
        let word_before = !at_word;
        at_word = !here[0].is_ascii_alphanumeric() && here[0] != b'_';
        if word_before {
            s.i += 1;
            continue;
        }
        let from = s.i;
        if [&b"const "[..], b"let ", b"var "]
            .iter()
            .any(|k| here.starts_with(k))
        {
            s.word();
            let name = s.word();
            if s.eat(b'=') {
                let at = s.i;
                match s.sum() {
                    Some(v) => drop(s.vars.insert(name, v)),
                    None => s.i = at,
                }
            }
            s.i = s.i.max(from + 1);
            continue;
        }
        let call = CALLS.into_iter().find(|c| {
            here.starts_with(c.as_bytes()) && here.get(c.len()).is_some_and(|c| *c == b'(')
        });
        let Some(call) = call else {
            s.i += 1;
            continue;
        };
        s.i += call.len() + 1;
        let first = s.sum();
        s.eat(b',');
        let second = match s.eat(b')') {
            true => Some(Js::Other),
            false => s.sum(),
        };
        s.eat(b',');
        let third = match s.eat(b')') || matches!(second, Some(Js::Other)) {
            true => Js::Other,
            false => s.sum().unwrap_or(Js::Other),
        };
        // About `color`, with room for small differences.
        let fuzzy = match call {
            "fuzzy_test_computed_color" => Some("test_computed_value"),
            "fuzzy_test_valid_color" => Some("test_valid_value"),
            _ => None,
        };
        let (call, first, second, third) = match fuzzy {
            None => (call, first, second, third),
            Some(call) => {
                let text = second.unwrap_or(Js::Other);
                (call, Some(Js::Text("color".into())), first, text)
            }
        };
        match (first, second) {
            (Some(a), Some(b)) => out.push((call, a, b, third)),
            _ => {
                lost += 1;
                s.i = from + 5;
            }
        }
    }
    (out, lost)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    Transition,
    All,
    TransitionDiscrete,
    AllDiscrete,
    Animation,
    Script,
}

impl Way {
    fn name(self) -> &'static str {
        match self {
            Way::Transition => "CSS Transitions",
            Way::All => "CSS Transitions with transition: all",
            Way::TransitionDiscrete => "CSS Transitions with transition-behavior:allow-discrete",
            Way::AllDiscrete => {
                "CSS Transitions with transition-property:all and transition-behavor:allow-discrete"
            }
            Way::Animation => "CSS Animations",
            Way::Script => "Web Animations",
        }
    }
}

fn easing(y: f64) -> String {
    let b = (8.0 * y - 1.0) / 6.0;
    match y {
        0.0 => "steps(1, end)".into(),
        1.0 => "steps(1, start)".into(),
        0.5 => "linear".into(),
        _ => format!("cubic-bezier(0, {b}, 1, {b})"),
    }
}

/// The parts of a page between two marks.
fn parts(page: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    let mut rest = page;
    while let Some(i) = rest.find(open) {
        rest = &rest[i..];
        let Some(start) = rest.find('>') else { break };
        let Some(end) = rest.find(close) else { break };
        out += rest.get(start + 1..end).unwrap_or("");
        out.push('\n');
        rest = &rest[end..];
    }
    out
}

/// A value as text, with the box for transforms.
fn show(style: &ComputedStyle, property: &str) -> String {
    let current = style.text.color;
    if property.starts_with("--") {
        let set = style.custom.as_ref();
        return set
            .and_then(|c| c.get(property))
            .map_or("nothing".into(), |v| v.to_string());
    }
    let Some((p, logical)) = Property::look_up(property) else {
        return String::new();
    };
    let flow = Flow {
        mode: style.text.writing_mode,
        direction: style.text.direction,
    };
    let mut out = String::new();
    p.for_each_longhand(|id| {
        let id = if logical { flow.physical(id) } else { id };
        if id.name().starts_with("animation") || id.name().starts_with("transition") {
            return;
        }
        let v = style.value(id);
        let v = match &v {
            Value::Transform(l) if !l.is_empty() => {
                let px = |s: &Size| s.resolve(0.0).unwrap_or(100.0);
                let size = (px(&style.layout.width), px(&style.layout.height));
                format!("{:?}", matrix(std::iter::once(l), size.0, size.1))
            }
            Value::Rotate(l) if !l.space().is_empty() => {
                let m = matrix(std::iter::once(l), 0.0, 0.0);
                match m[0] + m[5] + m[10] > 2.99999 {
                    true => "no turn".into(),
                    false => format!("{m:?}"),
                }
            }
            Value::Rotate(l) if matches!(l[..], [TransformOp::Rotate(0.0)]) => "no turn".into(),
            v => format!("{v:?}"),
        };
        let current = format!("Rgba({current:?})");
        let px = |s: &Size| s.resolve(0.0).map(f64::from);
        let one = match id.name() {
            "transform-origin" => px(&style.layout.width),
            _ => None,
        };
        let v = match id.name() {
            "column-gap" if style.rare.column_gap_normal => "normal".into(),
            "row-gap" if style.rare.row_gap_normal => "normal".into(),
            _ => resolved(&v.replace("Current", &current), one),
        };
        out += &v;
        out.push(' ');
    });
    out
}

/// Writes every length in a debug text as what it is for two sizes of the box.
fn resolved(text: &str, one: Option<f64>) -> String {
    /// A calculation with its result.
    fn calc<'t>(s: &'t str, of: f64) -> Option<(f64, &'t str)> {
        let number = |s: &'t str| {
            let is = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
            let end = s.find(|c| !is(c)).unwrap_or(s.len());
            Some((s[..end].parse::<f64>().ok()?, &s[end..]))
        };
        if let Some(s) = s.strip_prefix("Calc(") {
            let (v, s) = calc(s, of)?;
            return Some((v, s.strip_prefix(')')?));
        }
        if let Some(s) = s.strip_prefix("Px(") {
            let (v, s) = number(s)?;
            return Some((v, s.strip_prefix(')')?));
        }
        if let Some(s) = s.strip_prefix("Percent(") {
            let (v, s) = number(s)?;
            return Some((v * of, s.strip_prefix(')')?));
        }
        if let Some(s) = s.strip_prefix("Linear { px: ") {
            let (px, s) = number(s)?;
            let (percent, s) = number(s.strip_prefix(", percent: ")?)?;
            return Some((px + percent * of, s.strip_prefix(" }")?));
        }
        if let Some(s) = s.strip_prefix("Scale(") {
            let (by, s) = number(s)?;
            let (v, s) = calc(s.strip_prefix(", ")?, of)?;
            return Some((by * v, s.strip_prefix(')')?));
        }
        for (name, start) in [("Sum([", 0.0), ("Min([", f64::MAX), ("Max([", f64::MIN)] {
            let Some(mut s) = s.strip_prefix(name) else {
                continue;
            };
            let mut all = start;
            loop {
                let (v, rest) = calc(s, of)?;
                all = match name {
                    "Sum([" => all + v,
                    "Min([" => all.min(v),
                    _ => all.max(v),
                };
                s = match rest.strip_prefix(", ") {
                    Some(s) => s,
                    None => return Some((all, rest.strip_prefix("])")?)),
                };
            }
        }
        None
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let starts = ["Calc(", "Px(", "Percent("]
            .iter()
            .any(|s| rest.starts_with(s));
        let (a, b) = match one {
            Some(v) => (v, v),
            None => (100.0, 1000.0),
        };
        match starts
            .then(|| Some((calc(rest, a)?, calc(rest, b)?)))
            .flatten()
        {
            Some(((x, _), (y, end))) => {
                out += &format!("<{x:.6} {y:.6}>");
                rest = end;
            }
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// Equal up to rounding.
fn same(a: &str, b: &str) -> bool {
    /// Numbers alone, everything else by the character.
    fn split(s: &str) -> Vec<Result<f64, char>> {
        let mut out = Vec::new();
        let mut rest = s;
        let mut in_word = false;
        while let Some(c) = rest.chars().next() {
            let digit = |i: usize| rest.as_bytes().get(i).is_some_and(u8::is_ascii_digit);
            if !in_word && (digit(0) || c == '-' && digit(1)) {
                let is = |c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | 'e');
                let end = rest.find(|c| !is(c)).unwrap_or(rest.len());
                if let Ok(n) = rest[..end].parse() {
                    out.push(Ok(n));
                    rest = &rest[end..];
                    continue;
                }
            }
            in_word = c.is_alphanumeric() || c == '_';
            if !c.is_whitespace() {
                out.push(Err(c));
            }
            rest = &rest[c.len_utf8()..];
        }
        out
    }
    let text = a;
    let (a, b) = (split(a), split(b));
    // Channels are whole numbers.
    let least: f64 = if text.contains("Rgba") { 1.0 } else { 0.011 };
    a.len() == b.len()
        && a.iter().zip(&b).all(|(x, y)| match (x, y) {
            (Ok(x), Ok(y)) => (x - y).abs() <= least.max(x.abs().max(y.abs()) * 1e-4),
            _ => x == y,
        })
}

#[derive(Default, Clone, Copy)]
struct Score {
    right: usize,
    wrong: usize,
    /// Needs a property or value that the engine does not know.
    unknown: usize,
    /// Has 3D transforms; those are counted above, too.
    deep: usize,
}

struct Runner {
    css: String,
    template: String,
    shown: bool,
    name: String,
    score: Score,
}

fn is_3d(property: &str, v: &str) -> bool {
    let has = |s: &str| v.contains(s);
    let words = v.split_whitespace().count();
    has("3d")
        || ["rotateX", "rotateY", "translateZ", "scaleZ", "perspective"]
            .iter()
            .any(|s| has(s))
        || matches!(property, "scale" | "translate") && words > 2 && !has("(")
        || property == "rotate" && words > 1
        || property == "perspective"
}

impl Runner {
    /// The width or height that layout finds in the pages about sizes, which
    /// have a parent with a size and an element in the target; everything else
    /// as it is.
    fn laid_out(&self, st: &ComputedStyle, p: &str) -> String {
        let l = &st.layout;
        let (size, side) = match p {
            "width" | "inline-size" => (&l.width, "width:"),
            "height" | "block-size" => (&l.height, "height:"),
            _ => return show(st, p),
        };
        let css = self.css.replace("html.no-parent-height .parent", "");
        let px = |rule: &str| -> Option<f32> {
            let block = css.split_once(&format!("{rule} {{"))?.1.split_once('}')?.0;
            let mut all = block.split(';').map(str::trim);
            let value = all.find_map(|d| d.strip_prefix(side))?;
            value.trim().strip_suffix("px")?.parse().ok()
        };
        let around = px(".parent");
        let content = px(".target::before").unwrap_or(0.0);
        let known = |s: &Size| match s {
            Size::Stretch => around.unwrap_or(content),
            Size::Auto if side == "width:" => around.unwrap_or(content),
            Size::Length(l) => l.resolve(around.unwrap_or(0.0)).max(0.0),
            _ => content,
        };
        let out = match size.calc_size().map(|c| (c, c.basis())) {
            Some((c, SizeBasis::Size(s))) => c.resolve(known(s), around.unwrap_or(0.0)),
            Some((c, _)) => c.resolve(0.0, around.unwrap_or(0.0)),
            None => known(size),
        };
        format!("{out:.3}")
    }

    fn run(&mut self, call: &Call) {
        let (kind, options, expectations, _) = call;
        let property = options.get("property").map(Js::text).unwrap_or_default();
        let composition = *kind == "test_composition";
        let mut ways = vec![Way::Animation, Way::Script];
        if !composition {
            ways.extend([Way::Transition, Way::All]);
            if *kind != "test_interpolation" {
                ways.extend([Way::TransitionDiscrete, Way::AllDiscrete]);
            }
        }
        for way in ways {
            let only = options.get("method").map(Js::text);
            if only.is_some_and(|m| m != way.name()) {
                continue;
            }
            if let Some(Js::List(names)) = options.get("target_names") {
                if !names.iter().any(|n| n.text() == way.name()) {
                    continue;
                }
            }
            let is_all = matches!(way, Way::All | Way::AllDiscrete);
            if is_all && property.starts_with("--") {
                continue;
            }
            self.way(kind, options, expectations, &property, way);
        }
    }

    fn way(&mut self, kind: &str, options: &Js, expectations: &Js, property: &str, way: Way) {
        let composition = kind == "test_composition";
        let find = |names: [&str; 3]| {
            let words = ["replace", "add", "accumulate"];
            let mut all = names.iter().zip(words);
            all.find_map(|(n, w)| Some((options.get(n)?.clone(), w)))
        };
        let (from, to) = match composition {
            true => (
                find(["replaceFrom", "addFrom", "accumulateFrom"]),
                find(["replaceTo", "addTo", "accumulateTo"]),
            ),
            false => (
                options.get("from").map(|v| (v.clone(), "replace")),
                options.get("to").map(|v| (v.clone(), "replace")),
            ),
        };
        let (Some((from, from_op)), Some((to, to_op))) = (from, to) else {
            return;
        };
        if way == Way::Script
            && [&from, &to]
                .iter()
                .any(|v| v.text().is_empty() && matches!(v, Js::Text(_)))
        {
            return;
        }
        let underlying = options.get("underlying").map(Js::text);
        let flip = |a: &Js, b: &Js, at: f64| {
            let points = [-0.3, 0.0, 0.3, 0.5, 0.6, 1.0, 1.5];
            let one = |p: f64| (p, if p < at { a.clone() } else { b.clone() });
            points.map(one).to_vec()
        };
        let transition = !matches!(way, Way::Animation | Way::Script);
        let below = Js::Text(underlying.clone().unwrap_or_default());
        let points: Vec<(f64, Js)> = match kind {
            "test_no_interpolation" => match way {
                Way::Transition | Way::All => flip(&from, &to, f64::NEG_INFINITY),
                _ => flip(&from, &to, 0.5),
            },
            "test_not_animatable" => match transition {
                true => flip(&from, &to, f64::NEG_INFINITY),
                false => flip(&below, &below, 0.0),
            },
            _ => {
                let own = options.get(way.name()).unwrap_or(expectations);
                let Js::List(all) = own else { return };
                let one = |e: &Js| {
                    let at = match e.get("at")? {
                        Js::Number(n) => *n,
                        _ => return None,
                    };
                    let v = e.get("option").or(e.get("expect"))?;
                    Some((at, v.clone()))
                };
                all.iter().filter_map(one).collect()
            }
        };

        let all_values = |v: &Js| match v {
            Js::Object(all) => all.clone(),
            v => vec![(property.to_owned(), v.clone())],
        };
        let used = [
            (property.to_owned(), from.clone()),
            (property.to_owned(), to.clone()),
        ];
        let used = used
            .into_iter()
            .chain([(property.to_owned(), below.clone())])
            .chain(points.iter().flat_map(|p| all_values(&p.1)));
        let used: Vec<(String, String)> = used.map(|(p, v)| (p, v.text())).collect();
        let n: usize = points.iter().map(|p| all_values(&p.1).len()).sum();
        self.score.deep += n * usize::from(used.iter().any(|(p, v)| is_3d(p, v)));
        let fits = |(p, v): &(String, String)| {
            v.is_empty()
                || p.starts_with("--")
                || crate::parse::is_css_wide(v) && Property::look_up(p).is_some()
                || takes(p, v)
        };
        if !used.iter().all(fits) {
            self.score.unknown += n;
            if let Some((p, v)) = used.iter().find(|u| !fits(u)) {
                let new = Property::look_up(p).is_none();
                println!("lacks {n} {p}{}", if new { "" } else { v });
            }
            return;
        }

        // Two containers per point, as in the script of the tests.
        let mut html = format!("<!DOCTYPE html><style>{}</style>", self.css);
        html += "<div class=parent>";
        for _ in 0..points.len() * 2 {
            html += &format!("<div class=container>{}</div>", self.template);
        }
        let mut doc = lean_dom::parse_html(html.as_bytes(), None);
        let class = |doc: &lean_dom::Document, n: NodeId, name: &str| {
            let c = doc.attr_by_name(n, "class").unwrap_or("");
            c.split_whitespace().any(|c| c == name)
        };
        let boxes: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|n| class(&doc, *n, "container"))
            .collect();
        let mut targets = Vec::new();
        for (i, b) in boxes.into_iter().enumerate() {
            let inner = doc.descendants(b).find(|n| class(&doc, *n, "target"));
            let target = inner.unwrap_or(b);
            let kind = if i % 2 == 0 { "actual" } else { "expected" };
            let mut add = |n: NodeId, name: &str| {
                let c = doc.attr_by_name(n, "class").unwrap_or("").to_owned();
                doc.set_attr(n, "class", &format!("{c} {name}")).unwrap();
            };
            add(target, &format!("target {kind}"));
            if let Some(p) = inner.and_then(|n| doc.parent(n)) {
                let c = doc.attr_by_name(p, "class").unwrap_or("").to_owned();
                doc.set_attr(p, "class", &format!("{c} parent")).unwrap();
            }
            targets.push(target);
        }
        let decl = |v: &Js| match v {
            Js::Neutral => String::new(),
            v if v.text().is_empty() => String::new(),
            v => format!("{property}: {};", v.text()),
        };
        let mut start = String::new();
        if underlying.is_some() && (composition || kind == "test_not_animatable") {
            start = decl(&below);
        }
        if transition {
            start += &decl(&from);
        }
        for (i, (_, expect)) in points.iter().enumerate() {
            doc.set_attr(targets[i * 2], "style", &start).unwrap();
            let own: Vec<String> = all_values(expect)
                .iter()
                .filter(|(_, v)| !matches!(v, Js::Neutral))
                .map(|(p, v)| format!("{p}: {};", v.text()))
                .collect();
            doc.set_attr(targets[i * 2 + 1], "style", &own.concat())
                .unwrap();
        }
        let keyframes = {
            let frame = |v: &Js, op: &str| match v {
                Js::Neutral => String::new(),
                v => format!("{} animation-composition: {op}", decl(v)),
            };
            format!(
                "@keyframes test {{ {} {} }}",
                if matches!(from, Js::Neutral) {
                    String::new()
                } else {
                    format!("from {{ {} }}", frame(&from, from_op))
                },
                if matches!(to, Js::Neutral) {
                    String::new()
                } else {
                    format!("to {{ {} }}", frame(&to, to_op))
                },
            )
        };
        let mut cx = StyleContext::new(1000.0, 800.0).with_now(0.0);
        let mut sheet = doc
            .descendants(doc.root())
            .find(|n| doc.tag_name(*n) == Some("style"));
        if let (Way::Animation, Some(s)) = (way, sheet.take()) {
            let text = doc.create_text(&keyframes);
            doc.append_child(s, text).unwrap();
        }
        let sheets = collect_sheets(&doc, &cx);
        let mut map = compute_styles_with(&doc, &cx, &sheets);
        let mut changes = Vec::new();
        for (i, (at, _)) in points.iter().enumerate() {
            let target = targets[i * 2];
            let ease = easing(*at);
            if way == Way::Script {
                let op = |s| crate::Composite::from_keyword(s);
                let frame = |v: &Js, o, at| {
                    (!matches!(v, Js::Neutral)).then(|| AnimationFrame {
                        offset: Some(at),
                        composite: op(o),
                        css: decl(v),
                        ..Default::default()
                    })
                };
                let frames = [frame(&from, from_op, 0.0), frame(&to, to_op, 1.0)];
                let frames: Vec<AnimationFrame> = frames.into_iter().flatten().collect();
                let timing = EffectTiming {
                    duration: 100_000.0,
                    fill: AnimationFill::Forwards,
                    easing: parse_easing(&ease),
                    ..Default::default()
                };
                let part = AnimatedPart::Element;
                let id = map
                    .animate(&cx, target, part, &frames, timing, Composite::Replace)
                    .unwrap();
                map.pause_animation(&cx, id).unwrap();
                map.seek_animation(&cx, id, 50_000.0).unwrap();
                continue;
            }
            let style = match way {
                Way::Animation => {
                    format!("{start} animation: test 100s {ease} -50s")
                }
                _ => {
                    let what = match way {
                        Way::Transition | Way::TransitionDiscrete => property,
                        _ => "all",
                    };
                    let mut behavior = options.get("behavior").map(Js::text).unwrap_or_default();
                    if matches!(way, Way::TransitionDiscrete | Way::AllDiscrete) {
                        behavior = "allow-discrete".into();
                    }
                    format!(
                        "transition: {what} 100s {ease} -50s {behavior}; {}",
                        decl(&to)
                    )
                }
            };
            changes.push(StyleChange::attribute(&doc, target, "style"));
            doc.set_attr(target, "style", &style).unwrap();
        }
        cx.now = Some(1.0);
        map.restyle(&doc, &cx, &sheets, &changes);

        for (i, (at, expect)) in points.iter().enumerate() {
            let own = map.get(targets[i * 2]).unwrap();
            let want = map.get(targets[i * 2 + 1]).unwrap();
            for (p, v) in all_values(expect) {
                let (a, b) = match self.name.contains("calc-size/") {
                    true => (self.laid_out(own, &p), self.laid_out(want, &p)),
                    false => (show(own, &p), show(want, &p)),
                };
                if same(&a, &b) {
                    self.score.right += 1;
                    continue;
                }
                self.score.wrong += 1;
                if self.shown {
                    println!(
                        "{}: {way:?} {p}: {} ({from_op}) to {} ({to_op}) on {:?} at {at} should be {}\n   is {a}\n want {b}",
                        self.name,
                        from.text(),
                        to.text(),
                        underlying,
                        v.text()
                    );
                }
            }
        }
    }
}

fn parse_easing(s: &str) -> Easing {
    Easing::parse(s).unwrap()
}

fn files(dir: &Path, words: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(all) = std::fs::read_dir(dir) else {
        return;
    };
    for e in all.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, words, out);
        } else if p.extension().is_some_and(|e| e == "html") {
            // The others need not be read at all.
            let name = p.to_string_lossy();
            if words.iter().any(|w| name.contains(w)) {
                out.push(p);
            }
        }
    }
}

/// How many of the values have to be right, in percent of those that only need
/// what the engine knows.
const AT_LEAST: f64 = 98.0;

#[test]
fn values_of_the_web_platform_tests() {
    let root = std::env::var("LEANIUM_WPT").unwrap_or("/Volumes/Predator/Caches/wpt".into());
    let mut all = Vec::new();
    let words = ["animation", "interpolat", "composition"];
    files(&Path::new(&root).join("css"), &words, &mut all);
    all.sort();
    let show = std::env::var("WPT_SHOW").ok();
    let mut total = Score::default();
    let (mut lost, mut read) = (0, 0);
    let mut by_area: BTreeMap<String, Score> = BTreeMap::new();
    for path in all {
        let Ok(page) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !page.contains("interpolation-testcommon.js") {
            continue;
        }
        let name = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        if show.as_ref().is_some_and(|s| !name.contains(&**s)) {
            continue;
        }
        read += 1;
        let (calls, bad) = calls(&page);
        lost += bad;
        let mut r = Runner {
            css: parts(&page, "<style", "</style>"),
            template: parts(&page, "<template", "</template>"),
            shown: show.is_some(),
            name: name.clone(),
            score: Score::default(),
        };
        calls.iter().for_each(|c| r.run(c));
        let s = r.score;
        for t in [&mut total, by_area.entry(name).or_default()] {
            t.right += s.right;
            t.wrong += s.wrong;
            t.unknown += s.unknown;
            t.deep += s.deep;
        }
    }
    if read == 0 {
        return;
    }
    for (name, s) in &by_area {
        if s.wrong + s.unknown > 0 || s.right == 0 {
            println!(
                "{:6} right {:6} wrong {:6} unknown {:5} 3d  {name}",
                s.right, s.wrong, s.unknown, s.deep
            );
        }
    }
    println!(
        "{read} files: {} right, {} wrong, {} of unknown values, {} with 3D, {lost} calls not read",
        total.right, total.wrong, total.unknown, total.deep
    );
    let part = 100.0 * total.right as f64 / (total.right + total.wrong).max(1) as f64;
    assert!(show.is_some() || part >= AT_LEAST, "{part}%");
}

/// What `element.style` takes, and how it shows it. Only values that the
/// engine takes count for the second part.
#[test]
fn declarations_of_the_web_platform_tests() {
    let root = std::env::var("LEANIUM_WPT").unwrap_or("/Volumes/Predator/Caches/wpt".into());
    let mut all = Vec::new();
    files(&Path::new(&root).join("css"), &["valid"], &mut all);
    all.sort();
    let show = std::env::var("WPT_SHOW").ok();
    let (mut right, mut wrong, mut refused, mut kept, mut unknown) = (0, 0, 0, 0, 0);
    let mut by_property: BTreeMap<String, usize> = BTreeMap::new();
    for path in all {
        let Ok(page) = std::fs::read_to_string(&path) else {
            continue;
        };
        let name = path.display().to_string();
        let shown = show.as_ref().is_some_and(|s| name.contains(&**s));
        for (kind, property, value, text) in calls(&page).0 {
            let (property, value) = (property.text(), value.text());
            let answer = check_declaration(&property, &value);
            let want: Vec<String> = match &text {
                Js::List(all) => all.iter().map(Js::text).collect(),
                Js::Other => vec![value.clone()],
                t => vec![t.text()],
            };
            let bad = match (kind, &answer) {
                (_, DeclarationCheck::Unchecked) => {
                    unknown += 1;
                    *by_property.entry(property.clone()).or_default() += 1;
                    false
                }
                ("test_invalid_value", DeclarationCheck::Invalid) => {
                    right += 1;
                    false
                }
                ("test_invalid_value", _) => {
                    kept += 1;
                    true
                }
                ("test_valid_value", DeclarationCheck::Invalid) => {
                    refused += 1;
                    true
                }
                ("test_valid_value", DeclarationCheck::Valid(s)) if is_one_of(s, &want) => {
                    right += 1;
                    false
                }
                ("test_valid_value", _) => {
                    wrong += 1;
                    true
                }
                _ => false,
            };
            if bad && shown {
                println!("{name}: {kind} {property}: {value} is {answer:?} not {want:?}");
            }
        }
    }
    for (p, n) in by_property {
        println!("unknown-by {n} {p}");
    }
    println!(
        "declarations: {right} right, {wrong} shown differently, {refused} refused, \
         {kept} taken that are invalid, {unknown} of unknown properties"
    );
    assert!(right == 0 || right > 4 * wrong);
}

/// What scripts see as the computed value, where that does not need a layout.
#[test]
fn computed_values_of_the_web_platform_tests() {
    let root = std::env::var("LEANIUM_WPT").unwrap_or("/Volumes/Predator/Caches/wpt".into());
    let mut all = Vec::new();
    files(&Path::new(&root).join("css"), &["computed"], &mut all);
    all.sort();
    let show = std::env::var("WPT_SHOW").ok();
    let mut sums = [0; 4];
    let mut by_property: BTreeMap<String, [usize; 4]> = BTreeMap::new();
    for path in all {
        let Ok(page) = std::fs::read_to_string(&path) else {
            continue;
        };
        let name = path.display().to_string();
        let shown = show.as_ref().is_some_and(|s| name.contains(&**s));
        let mut calls = calls(&page).0;
        calls.retain(|c| c.0 == "test_computed_value");
        if calls.is_empty() {
            continue;
        }
        let mut doc = lean_dom::parse_html(page.as_bytes(), None);
        let Some(target) = doc
            .descendants(doc.root())
            .find(|n| doc.attr_by_name(*n, "id") == Some("target"))
        else {
            continue;
        };
        let cx = StyleContext::new(800.0, 600.0);
        for (_, property, value, text) in calls {
            let (property, value) = (property.text(), value.text());
            let want: Vec<String> = match &text {
                Js::List(all) => all.iter().map(Js::text).collect(),
                Js::Other => vec![value.clone()],
                t => vec![t.text()],
            };
            let mut got = None;
            let known = matches!(
                check_declaration(&property, &value),
                DeclarationCheck::Valid(_)
            );
            if known {
                let text = format!("{property}: {value}");
                doc.set_attr(target, "style", &text).unwrap();
                let map = crate::compute_styles(&doc, &cx);
                got = map
                    .get(target)
                    .and_then(|s| crate::property_value(s, &property));
            }
            let kind = match &got {
                Some(v) if is_one_of(v, &want) => 0,
                Some(_) => 1,
                None if known => 2,
                None => 3,
            };
            sums[kind] += 1;
            by_property.entry(property.clone()).or_default()[kind] += 1;
            if shown && kind != 0 {
                println!("{name}: computed {property}: {value} is {got:?} not {want:?} ({kind})");
            }
        }
    }
    for (p, n) in &by_property {
        if n[1] + n[2] + n[3] > 0 {
            println!("computed-by {} {} {} {} {p}", n[0], n[1], n[2], n[3]);
        }
    }
    let [right, wrong, hidden, refused] = sums;
    println!("computed: {right} right, {wrong} wrong, {hidden} not shown, {refused} not taken");
    assert!(right == 0 || right > 3 * wrong, "{right} {wrong}");
}

/// Colours may differ a little, as in the tests themselves.
fn is_one_of(got: &str, want: &[String]) -> bool {
    let words = |s: &str| s.replace(|c: char| c.is_ascii_digit() || c == '.', "");
    let numbers = |s: &str| -> Vec<f64> {
        let all = s.split([' ', '(', ',', ')', '%']);
        all.filter_map(|n| n.parse().ok()).collect()
    };
    let is_color = |s: &str| {
        let known = ["color", "rgb", "hsl", "hwb", "lab", "lch", "oklab", "oklch"];
        known.iter().any(|k| s.starts_with(k)) && s.contains('(')
    };
    want.iter().any(|w| {
        let near = || {
            let (a, b) = (numbers(got), numbers(w));
            a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| (a - b).abs() <= 0.01)
        };
        w == got || is_color(w) && words(got) == words(w) && near()
    })
}

/// Whether a value is known, even if nobody shows it yet.
fn takes(property: &str, value: &str) -> bool {
    matches!(
        check_declaration(property, value),
        DeclarationCheck::Valid(_)
    )
}
