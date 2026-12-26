//! Makes passwords, of random numbers of the system, that a page is likely to take: as
//! `passwordrules`, `minlength`, `maxlength` and `pattern` have it. The page only says what
//! it wants; if no strong password is like that, there is none.

use lean_ipc::fresh::FieldRules;
use lean_ipc::secret::{Secret, Zeroize, Zeroizing};

use pattern::{has, of_range, of_text, Budget, Pattern, Set};

mod pattern;

/// The length that one has if nothing speaks against it.
const LENGTH: usize = 20;
/// The longest that is made.
const MOST: usize = 64;
/// The least strength, in bits.
const LEAST_BITS: f32 = 45.0;
/// Attempts for a pattern, for each kind of password.
const TRIES: usize = 4;
/// Attempts for all else that is asked for.
const MANY_TRIES: usize = 200;
/// How much the pattern of a page may cost.
const STEPS: usize = 1_000_000;

/// What a password is made of.
#[derive(Clone, Debug, PartialEq)]
struct Kind {
    /// One of each of these at least.
    required: Vec<Set>,
    allowed: Set,
    least: usize,
    most: usize,
    /// So many of the same in a row at most.
    in_a_row: usize,
}

/// Random numbers of the system.
struct Random {
    left: Zeroizing<[u8; 32]>,
    used: usize,
}

impl Random {
    fn new() -> Random {
        Random { left: Zeroizing::new([0; 32]), used: 32 }
    }

    fn byte(&mut self) -> Option<u8> {
        if self.used >= self.left.len() {
            let mut new = lean_shell::new_key()?;
            self.left.copy_from_slice(&new);
            new.zeroize();
            self.used = 0;
        }
        let byte = self.left.get(self.used).copied();
        self.used += 1;
        byte
    }

    /// One of `0..count`, all as likely.
    fn below(&mut self, count: usize) -> Option<usize> {
        let count = u8::try_from(count).ok().filter(|c| *c > 0)?;
        // What is left over at the end would make the first ones more likely.
        let end = 256 / u16::from(count) * u16::from(count);
        loop {
            let byte = self.byte()?;
            if u16::from(byte) < end {
                return Some(usize::from(byte % count));
            }
        }
    }

    fn of(&mut self, set: Set) -> Option<u8> {
        let nth = self.below(set.count_ones() as usize)?;
        (0..128u8).filter(|c| has(set, *c)).nth(nth)
    }
}

fn lower() -> Set {
    of_range(b'a', b'z')
}

fn upper() -> Set {
    of_range(b'A', b'Z')
}

fn digit() -> Set {
    of_range(b'0', b'9')
}

/// The marks that `special` stands for.
fn special() -> Set {
    of_text("-~!@#$%^&*_+=`|(){}[:;\"'<>,.?] ")
}

/// What can be typed, without a space.
fn printable() -> Set {
    of_range(b'!', b'~')
}

/// Letters and digits that look like others are left out where that does no harm.
fn plain(set: Set) -> Set {
    let clear = set & !of_text("0O1lI ");
    if clear == 0 { set } else { clear }
}

/// One item of a list of characters in `passwordrules`, and what is left.
fn class(text: &str) -> Option<(Set, &str)> {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix('[') {
        // A bracket that closes can be the last one in it.
        let end = rest.find(']')?;
        let end = if rest.get(end + 1..).is_some_and(|r| r.starts_with(']')) { end + 1 } else { end };
        return Some((of_text(rest.get(..end)?) & printable(), rest.get(end + 1..)?));
    }
    let end = text.find(|c: char| !c.is_ascii_alphabetic() && c != '-').unwrap_or(text.len());
    let (name, rest) = text.split_at(end);
    let set = match name.to_ascii_lowercase().as_str() {
        "lower" => lower(),
        "upper" => upper(),
        "digit" => digit(),
        "special" => special() & printable(),
        "ascii-printable" | "unicode" => printable(),
        _ => return None,
    };
    Some((set, rest))
}

/// All characters of a list with commas in between.
fn classes(mut text: &str) -> Option<Set> {
    let mut all = 0;
    loop {
        let (set, rest) = class(text)?;
        all |= set;
        let rest = rest.trim_start();
        match rest.strip_prefix(',') {
            Some(more) => text = more,
            None => return rest.is_empty().then_some(all),
        }
    }
}

/// The rules in their pieces: a semicolon in brackets does not end one.
fn pieces(text: &str) -> Vec<&str> {
    let (mut out, mut from, mut inside) = (Vec::new(), 0, false);
    for (i, c) in text.char_indices() {
        match c {
            '[' => inside = true,
            ']' => inside = false,
            ';' if !inside => {
                out.extend(text.get(from..i));
                from = i + 1;
            }
            _ => {}
        }
    }
    out.extend(text.get(from..));
    out
}

/// What `passwordrules` says. What it says wrong is left out.
fn said(rules: &str) -> Option<Kind> {
    let mut kind = Kind { required: Vec::new(), allowed: 0, least: 0, most: MOST, in_a_row: MOST };
    let mut any = false;
    for piece in pieces(rules) {
        let Some((name, value)) = piece.split_once(':') else { continue };
        let number = || value.trim().parse::<usize>().ok();
        match name.trim().to_ascii_lowercase().as_str() {
            "required" => {
                let Some(set) = classes(value).filter(|s| *s != 0) else { continue };
                if kind.required.len() < 16 && !kind.required.contains(&set) {
                    kind.required.push(set);
                }
            }
            "allowed" => kind.allowed |= classes(value).unwrap_or(0),
            "minlength" => kind.least = number().unwrap_or(0).max(kind.least),
            "maxlength" => kind.most = number().unwrap_or(MOST).min(kind.most),
            "max-consecutive" => kind.in_a_row = number().unwrap_or(MOST).clamp(1, kind.in_a_row),
            _ => continue,
        }
        any = true;
    }
    if !any {
        return None;
    }
    let all = kind.required.iter().fold(kind.allowed, |all, set| all | set);
    if all == 0 {
        // Only something of the length.
        kind.required = vec![lower(), upper(), digit()];
    }
    kind.allowed = if all == 0 { lower() | upper() | digit() | of_text("-") } else { all };
    Some(kind)
}

/// Kinds that sites are known to want, the best one first.
fn usual() -> Vec<Kind> {
    let of = |required: &[Set]| Kind {
        required: required.to_vec(),
        allowed: required.iter().fold(0, |all, set| all | set),
        least: 0,
        most: MOST,
        in_a_row: 2,
    };
    let letters = [lower(), upper(), digit()];
    let mut all = vec![of(&[letters[0], letters[1], letters[2], of_text("-")])];
    all.extend(["!@#$%&*", "!", "@", "#", "$", "_", ".", "?"].map(|marks| of(&[letters[0], letters[1], letters[2], of_text(marks)])));
    all.push(of(&letters));
    all.extend([of(&[lower(), digit()]), of(&[upper(), digit()]), of(&[lower(), upper()]), of(&[lower()])]);
    all
}

fn bits(set: Set, length: usize) -> f32 {
    (set.count_ones().max(1) as f32).log2() * length as f32
}

/// Whether nothing comes more often in a row than it may.
fn varies(text: &[u8], in_a_row: usize) -> bool {
    let (mut last, mut count) = (0, 0);
    text.iter().all(|c| {
        count = if *c == last { count + 1 } else { 1 };
        last = *c;
        count <= in_a_row
    })
}

/// One password of this length.
fn make(kind: &Kind, length: usize, random: &mut Random) -> Option<Zeroizing<Vec<u8>>> {
    // Never longer than this, so that no part of it stays behind in other memory.
    let mut out = Zeroizing::new(Vec::with_capacity(length.max(kind.required.len())));
    for set in &kind.required {
        out.push(random.of(plain(*set))?);
    }
    while out.len() < length {
        out.push(random.of(plain(kind.allowed))?);
    }
    for i in (1..out.len()).rev() {
        out.swap(i, random.below(i + 1)?);
    }
    Some(out)
}

/// The lengths to try, the best one first.
fn lengths(least: usize, most: usize) -> Vec<usize> {
    let best = LENGTH.clamp(least, most);
    (least..=best).rev().chain(best + 1..=most).collect()
}

/// A new password for a field, or `None` if a strong one would not be taken, or there are no
/// random numbers.
pub(crate) fn password(field: &FieldRules) -> Option<Secret> {
    let size = |v: Option<u32>| v.and_then(|v| usize::try_from(v).ok());
    let (least, most) = (size(field.least).unwrap_or(0), size(field.most).unwrap_or(MOST).min(MOST));
    let pattern = Pattern::parse(&field.pattern).filter(|_| !field.pattern.is_empty());
    let mut kinds: Vec<Kind> = said(&field.rules).into_iter().chain(usual()).collect();
    for kind in &mut kinds {
        kind.least = kind.least.max(least);
        kind.most = kind.most.min(most);
    }
    kinds.retain(|k| k.least <= k.most && k.required.len() <= k.most);
    let (mut random, mut budget) = (Random::new(), Budget::new(STEPS));
    let strong = |kind: &Kind, length: usize| length >= kind.required.len() && bits(plain(kind.allowed), length) >= LEAST_BITS;
    // `None` in the inner one if none was like that.
    let mut attempt = |kind: &Kind, length: usize, tries: usize, fits: &mut dyn FnMut(&str) -> bool| -> Option<Option<Secret>> {
        for _ in 0..tries {
            let made = make(kind, length, &mut random)?;
            let text = std::str::from_utf8(&made).ok()?;
            if varies(&made, kind.in_a_row) && fits(text) {
                return Some(Some(Secret::new(text)));
            }
        }
        Some(None)
    };
    if let Some(pattern) = &pattern {
        'kinds: for kind in &kinds {
            for length in lengths(kind.least, kind.most).into_iter().filter(|l| strong(kind, *l)) {
                if let Some(found) = attempt(kind, length, TRIES, &mut |text| pattern.fits(text, &mut budget))? {
                    return Some(found);
                }
                if budget.is_over() {
                    break 'kinds;
                }
            }
        }
        // It wants something that is not strong. If it only took too long, the page may still
        // take a usual one.
        if !budget.is_over() {
            return None;
        }
    }
    let kind = kinds.iter().find(|k| lengths(k.least, k.most).first().is_some_and(|l| strong(k, *l)))?;
    let length = lengths(kind.least, kind.most).first().copied()?;
    attempt(kind, length, MANY_TRIES, &mut |_| true)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(least: Option<u32>, most: Option<u32>, rules: &str, pattern: &str) -> FieldRules {
        FieldRules { least, most, rules: rules.into(), pattern: pattern.into() }
    }

    fn made(r: &FieldRules) -> String {
        password(r).unwrap_or_else(|| panic!("one for {r:?}")).expose().to_owned()
    }

    fn any(text: &str, set: Set) -> bool {
        text.bytes().any(|c| has(set, c))
    }

    #[test]
    fn a_usual_one_is_long_and_another_each_time() {
        let all: std::collections::HashSet<String> = (0..50).map(|_| made(&FieldRules::default())).collect();
        assert_eq!(all.len(), 50);
        for p in all {
            assert!(p.len() == LENGTH && any(&p, lower()) && any(&p, upper()) && any(&p, digit()) && any(&p, of_text("-")), "a wrong one");
        }
    }

    #[test]
    fn it_is_as_the_field_wants_it() {
        for _ in 0..20 {
            assert_eq!(made(&rules(Some(8), Some(12), "", "")).len(), 12);
            assert_eq!(made(&rules(Some(30), None, "", "")).len(), 30);
            let p = made(&rules(None, None, "minlength: 10; maxlength: 14; required: lower; required: [%;]; allowed: digit; max-consecutive: 1", ""));
            let set = lower() | digit() | of_text("%;");
            assert!(p.len() == 14 && any(&p, lower()) && any(&p, of_text("%;")) && p.bytes().all(|c| has(set, c)) && varies(p.as_bytes(), 1));
            let p = made(&rules(None, Some(16), "", r"(?=.*\d)(?=.*[a-z])(?=.*[A-Z])[A-Za-z\d]{8,16}"));
            assert!(p.len() == 16 && any(&p, digit()) && !any(&p, special()));
            let p = made(&rules(None, None, "", r"(?=.*[!@#$%^&*])[A-Za-z0-9!@#$%^&*]{8,15}"));
            assert!(p.len() == 15 && any(&p, of_text("!@#$%&*")));
        }
    }

    #[test]
    fn weak_ones_are_not_made() {
        for (most, said, pattern) in [(Some(4), "", ""), (Some(6), "allowed: digit; required: digit", ""), (Some(0), "", "")] {
            assert!(password(&rules(None, most, said, pattern)).is_none(), "{most:?} {said}");
        }
        assert!(password(&rules(None, None, "", r"\d{6}")).is_none());
        assert!(password(&rules(Some(100), None, "", "")).is_none());
        assert!(password(&rules(Some(20), Some(10), "", "")).is_none());
        // Nonsense, and what cannot be had, is as good as nothing.
        for (said, pattern) in [("minlength; required: ; allowed: [", ""), ("x: y", "("), ("", "((a|b|[^c])*)*[^!-~]")] {
            assert_eq!(made(&rules(None, None, said, pattern)).len(), LENGTH, "{said} {pattern}");
        }
    }

    #[test]
    fn all_are_as_likely() {
        let (mut random, mut seen) = (Random::new(), [0usize; 7]);
        for _ in 0..7000 {
            let at = random.below(7).unwrap();
            seen[at] += 1;
        }
        assert!(seen.iter().all(|n| (800..1200).contains(n)), "{seen:?}");
        assert_eq!((random.below(0), random.below(1)), (None, Some(0)));
    }
}
