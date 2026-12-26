//! `Accept-Language`: which languages of the user servers hear of.

/// Most that are told. Each one more makes the user easier to recognise.
const MOST: usize = 2;
/// Most letters of one, far more than any in use.
const LENGTH: usize = 35;

/// The first of `languages`, in the form of `en-US`; of a single one with a region also the
/// language alone. Something in another form is left out, and if nothing is left it is
/// `en-US`. An empty list stays one: nothing is told then.
pub(crate) fn pick(languages: &[String]) -> Vec<String> {
    if languages.is_empty() {
        return Vec::new();
    }
    let mut picked: Vec<String> = Vec::new();
    for tag in languages {
        if picked.len() < MOST && is_tag(tag) && !picked.iter().any(|p| p.eq_ignore_ascii_case(tag)) {
            picked.push(tag.clone());
        }
    }
    if picked.is_empty() {
        picked.push("en-US".into());
        return picked;
    }
    let base = picked.first().filter(|_| picked.len() == 1).and_then(|p| p.split_once('-')).map(|(base, _)| base.to_owned());
    picked.extend(base);
    picked
}

fn is_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let first = parts.next().unwrap_or_default();
    tag.len() <= LENGTH
        && (2..=8).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The value of the header, `None` without languages.
pub(crate) fn header(picked: &[String]) -> Option<String> {
    let mut out = picked.first()?.clone();
    for (n, tag) in picked.iter().enumerate().skip(1) {
        out.push_str(&format!(",{tag};q=0.{}", 10_usize.saturating_sub(n).max(1)));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn few_languages_are_told() {
        let told = |all: &[&str]| header(&pick(&all.iter().map(|&t| t.to_owned()).collect::<Vec<_>>()));
        assert_eq!(told(&[]), None);
        assert_eq!(told(&["de-DE", "en-US", "zh-Hans-CN"]).as_deref(), Some("de-DE,en-US;q=0.9"));
        assert_eq!(told(&["de-DE"]).as_deref(), Some("de-DE,de;q=0.9"));
        assert_eq!(told(&["de"]).as_deref(), Some("de"));
        assert_eq!(told(&["de", "DE", "a\r\nb: c", "fr;q=1", "", "x-", "en"]).as_deref(), Some("de,en;q=0.9"));
        assert_eq!(told(&["\r\n", &"a".repeat(99)]).as_deref(), Some("en-US"));
        // Page processes pick once more from what has been picked.
        let once = pick(&["de-DE".to_owned()]);
        assert_eq!(pick(&once), once);
    }
}
