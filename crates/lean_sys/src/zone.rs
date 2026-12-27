//! The time zone of the user.

/// Longest name.
const MOST: usize = 64;

/// The time zone of the user by its name, like `Europe/Berlin`: what `TZ` says, else what the
/// system is set to. `None` if neither is such a name. For a process that cannot look
/// itself, see [`confine_page`](crate::confine_page): without `TZ` it has that of Greenwich.
pub fn time_zone() -> Option<String> {
    if let Some(set) = std::env::var_os("TZ") {
        return set.to_str().and_then(name);
    }
    let link = std::fs::read_link("/etc/localtime").ok()?;
    name(link.to_str()?.split_once("zoneinfo/")?.1)
}

/// The name, if it looks like one.
fn name(text: &str) -> Option<String> {
    let text = text.strip_prefix(':').unwrap_or(text);
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b',' | b'.');
    let good = text.len() <= MOST && text.starts_with(|c: char| c.is_ascii_alphabetic()) && text.bytes().all(is_plain);
    (good && !text.contains("..")).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_zones() {
        for good in ["Europe/Berlin", "UTC", "America/Argentina/Buenos_Aires", "Etc/GMT+5", "CET-1CEST,M3.5.0,M10.5.0/3"] {
            assert_eq!(name(good).as_deref(), Some(good));
        }
        assert_eq!(name(":Asia/Tokyo").as_deref(), Some("Asia/Tokyo"));
        for bad in ["", ":", "/etc/passwd", "../x", "Europe/../x", "a b", "a=b", "a\nb", "Zürich", &"a".repeat(65)] {
            assert_eq!(name(bad), None, "{bad:?}");
        }
    }
}
