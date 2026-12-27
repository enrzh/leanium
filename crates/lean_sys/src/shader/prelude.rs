//! The functions that translated shaders call. Metal compiles all of a text, needed or not, and for all of them that takes longer
//! than for most shaders. So a program gets those that it needs.

use std::collections::HashSet;
use std::sync::OnceLock;

/// A function of the prelude, or something that is always there.
struct Item {
    /// Its name. Several can have the same.
    name: Option<&'static str>,
    text: &'static str,
    /// If it is in a macro: its first line, and the line that calls it.
    family: Option<(&'static str, &'static str)>,
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|w| w.starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// The word before the first bracket after `static inline`.
fn name_of(text: &'static str) -> Option<&'static str> {
    let (_, rest) = text.split_once("static inline ")?;
    let (head, _) = rest.split_once('(')?;
    head.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_').next()
}

/// Where the lines of `text` begin that something new starts with, and its end.
fn starts(text: &'static str, is_new: impl Fn(&str) -> bool) -> Vec<&'static str> {
    let mut from = 0;
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if at > from && is_new(line) {
            out.push(&text[from..at]);
            from = at;
        }
        at += line.len();
    }
    out.push(&text[from..]);
    out
}

fn items(text: &'static str) -> Vec<Item> {
    let mut out = Vec::new();
    // What a line begins that has no space or bracket at its start. A macro and its functions are one.
    let mut open: Option<&'static str> = None;
    for part in starts(text, |line| {
        ["#", "template", "static", "struct", "typedef", "using"].iter().any(|w| line.starts_with(w)) || line.split_once('(').is_some_and(|(w, _)| w.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
    }) {
        if part.starts_with("#define") {
            open = Some(part);
        } else if let Some(head) = open {
            if part.starts_with("static") {
                out.push(Item { name: name_of(part), text: part, family: Some((head, "")) });
            } else {
                // The line that calls the macro.
                out.iter_mut().rev().map_while(|i| i.family.as_mut()).take_while(|f| f.1.is_empty()).for_each(|f| f.1 = part);
                open = None;
            }
        } else {
            out.push(Item { name: name_of(part), text: part, family: None });
        }
    }
    out
}

/// The parts of the prelude that this code needs, with those of the newer version if it has it.
pub(super) fn needed(code: &str, is_new: bool) -> String {
    static ITEMS: OnceLock<[Vec<Item>; 2]> = OnceLock::new();
    let [old, new] = ITEMS.get_or_init(|| [items(super::builtins::PRELUDE), items(super::builtins3::PRELUDE)]);
    let all: Vec<&Item> = old.iter().chain(new.iter().filter(|_| is_new)).collect();
    let mut wanted: HashSet<&str> = words(code).collect();
    let mut taken = vec![false; all.len()];
    // Most are called by what comes later, so this rarely goes around more than twice.
    while {
        let mut is_more = false;
        for (item, taken) in all.iter().zip(&mut taken).rev() {
            if !*taken && item.name.is_none_or(|n| wanted.contains(n)) {
                *taken = true;
                is_more = true;
                wanted.extend(words(item.text));
            }
        }
        is_more
    } {}
    let mut out = String::new();
    let mut open: Option<(&str, &str)> = None;
    let close = |out: &mut String, open: Option<(&str, &str)>| {
        if let Some((_, call)) = open {
            // The last function ends the macro.
            let end = out.trim_end_matches(['\\', '\n', ' ']).len();
            out.truncate(end);
            out.push('\n');
            out.push_str(call);
        }
    };
    for (item, _) in all.iter().zip(taken).filter(|i| i.1) {
        if item.family != open {
            close(&mut out, open);
            open = item.family;
            if let Some((head, _)) = open {
                out.push_str(head);
            }
        }
        out.push_str(item.text);
        // One that was the last in its macro has nothing that goes on.
        if item.family.is_some() && !item.text.ends_with("\\\n") {
            out.truncate(out.trim_end().len());
            out.push_str(" \\\n");
        }
    }
    close(&mut out, open);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_gets_what_it_calls() {
        let little = needed("v2 = look(s1[0], v1);", true);
        assert!(little.contains(" look(FlatOf<T> s") && little.contains("typedef FlatOf<float> Flat;") && !little.contains("INTS") && !little.contains("inverse"));
        // `look` for layers needs `layer`, and that `whole`.
        assert!(little.contains("inline uint layer(") && little.contains("WHOLE(float, int, uint) WHOLE(float2"));
        let rem = needed("rem(a, b)", true);
        assert!(["quot", "mul", "sub"].iter().all(|n| rem.contains(&format!("static inline I {n}(I a, I b)"))) && !rem.contains("static inline I add("), "{rem}");
        assert!(!needed("look(a, b)", false).contains("LayersOf"));
        // With all names nothing is left out.
        let whole = [super::super::builtins::PRELUDE, super::super::builtins3::PRELUDE];
        let all = needed(&whole.concat(), true);
        let bare = |t: &str| t.replace(['\\', '\n', ' '], "");
        assert_eq!(bare(&all), bare(&whole.concat()));
    }
}
