//! Which of the saved passwords are easy to guess, and which are used more than once. That is
//! worked out here, from the passwords alone; nobody is asked.

use lean_ipc::secret::{Secret, Zeroizing};

/// Below so many bits a password is weak.
const LEAST_BITS: f32 = 45.0;
/// Shorter ones are weak whatever is in them.
const LEAST_LENGTH: usize = 8;

/// What many people take, in lower case and without what is put before or after it.
const COMMON: &[&str] = &[
    "password", "passwort", "passw0rd", "qwerty", "qwertz", "azerty", "letmein", "welcome", "willkommen", "admin", "administrator",
    "iloveyou", "monkey", "dragon", "football", "fussball", "baseball", "sunshine", "princess", "master", "hallo", "hello", "secret",
    "geheim", "login", "summer", "sommer", "winter", "test", "schatz", "motdepasse", "contrase\u{f1}a", "starwars", "superman", "batman",
];

/// What there is to say of one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Marks {
    /// It is easy to guess.
    pub weak: bool,
    /// Another login has the same.
    pub reused: bool,
}

/// About how many bits there are to guess: what goes on from the last character, as in `aaa`,
/// `abc` and `321`, counts little.
fn bits(text: &str) -> f32 {
    let has = |f: fn(char) -> bool| text.chars().any(f);
    let kinds = [
        (has(|c| c.is_ascii_lowercase()), 26.0),
        (has(|c| c.is_ascii_uppercase()), 26.0),
        (has(|c| c.is_ascii_digit()), 10.0),
        (has(|c| c.is_ascii() && !c.is_ascii_alphanumeric()), 33.0),
        (has(|c| !c.is_ascii()), 100.0),
    ];
    let of: f32 = kinds.iter().filter(|k| k.0).map(|k| k.1).sum();
    let (mut last, mut count) = (None, 0.0f32);
    for c in text.chars().map(|c| i64::from(u32::from(c))) {
        count += if last.is_some_and(|l: i64| (c - l).abs() <= 1) { 0.25 } else { 1.0 };
        last = Some(c);
    }
    of.max(1.0).log2() * count
}

/// Whether a password is easy to guess for somebody who knows the name that goes with it.
pub(crate) fn is_weak(name: &str, password: &Secret) -> bool {
    let text = password.expose();
    if text.chars().count() < LEAST_LENGTH || bits(text) < LEAST_BITS {
        return true;
    }
    // Room for all, so that no other memory gets it: a letter becomes three at most.
    let mut lower = Zeroizing::new(String::with_capacity(text.len().saturating_mul(3).saturating_add(8)));
    text.chars().for_each(|c| lower.extend(c.to_lowercase()));
    let name = name.split('@').next().unwrap_or("").to_lowercase();
    // What is left beside the word has to be enough by itself.
    let is_most = |word: &str| word.len() >= 4 && lower.contains(word) && lower.len() - word.len() < LEAST_LENGTH;
    COMMON.iter().any(|w| is_most(w)) || is_most(&name)
}

/// The marks of all, each given with its name; `None` for one that cannot be opened.
pub(crate) fn marks(all: &[(&str, Option<Secret>)]) -> Vec<Marks> {
    let mut out: Vec<Marks> = all.iter().map(|(n, p)| Marks { weak: p.as_ref().is_some_and(|p| is_weak(n, p)), reused: false }).collect();
    let mut order: Vec<(&str, usize)> = all.iter().enumerate().filter_map(|(i, a)| Some((a.1.as_ref()?.expose(), i))).collect();
    order.sort_unstable();
    for pair in order.windows(2) {
        if let [a, b] = pair {
            if a.0 == b.0 {
                for i in [a.1, b.1] {
                    if let Some(m) = out.get_mut(i) {
                        m.reused = true;
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easy_ones_are_weak() {
        for weak in ["", "abc", "12345678901234", "aaaaaaaaaaaaaaaa", "Password123!", "Sommer2026!!", "abcdefghijklmnop", "maximilian1!", "aB3$x"] {
            assert!(is_weak("Maximilian@a.test", &Secret::new(weak)), "{weak}");
        }
        for good in ["k7Gq-w2Rv-p9Xt-b4Nz", "correct horse battery staple", "vR8mQz2LpX", "password-k7Gqw2Rvp9Xt"] {
            assert!(!is_weak("me", &Secret::new(good)), "{good}");
        }
        assert!(!is_weak("", &Secret::new("vR8mQz2LpX")));
    }

    #[test]
    fn the_same_twice_is_told_of_both() {
        let of = |p: &str| Some(Secret::new(p));
        let all = [("a", of("vR8mQz2LpX")), ("b", of("other-k7Gqw2Rv")), ("c", None), ("d", of("vR8mQz2LpX")), ("e", None)];
        let reused: Vec<bool> = marks(&all).iter().map(|m| m.reused).collect();
        assert_eq!(reused, [true, false, false, true, false]);
        assert!(marks(&[]).is_empty());
    }
}
