//! The list of downloads in the profile: a line for each file, whose parts have tabs between
//! them. What a page wants to save and the user has not agreed to is not in it.

use std::path::PathBuf;

use lean_net::ResumePoint;
use lean_shell::download::Kept;

pub(super) const NAME: &str = "downloads";
pub(super) const MAX_FILE: usize = 2 << 20;
const HEAD: &str = "leanium-downloads 1";
const PARTS: usize = 12;

/// An entry as it is written down.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Line {
    /// It is there.
    Done(String, PathBuf),
    /// It is not, for this reason; and how it can go on.
    Stopped(String, String, Option<Kept>),
    /// It was still coming when this was written; and how it can go on after that.
    Running(String, Option<Kept>),
}

/// What is said of a file that did not come whole because the program ended.
pub(super) const INTERRUPTED: &str = "Interrupted";

pub(super) fn to_bytes(lines: &[(u64, Line)]) -> Vec<u8> {
    let mut out = HEAD.to_owned();
    for (time, line) in lines {
        let number = |n: Option<u64>| n.map_or_else(String::new, |n| n.to_string());
        let stopped;
        let (kind, line) = match line {
            Line::Running(name, kept) => {
                stopped = Line::Stopped(name.clone(), INTERRUPTED.into(), kept.clone());
                ("r", &stopped)
            }
            line => ("s", line),
        };
        let parts = match line {
            // It was made to one that has stopped.
            Line::Running(..) => continue,
            Line::Done(name, path) => {
                let Some(path) = path.to_str() else { continue };
                vec!["d".to_owned(), name.clone(), path.to_owned()]
            }
            Line::Stopped(name, why, None) => vec!["f".into(), name.clone(), why.clone()],
            Line::Stopped(name, why, Some(k)) => {
                let part = k.part.as_ref().map(|p| p.to_str());
                // One with an odd name begins again.
                let (part, resume) = match part {
                    Some(Some(part)) => (part, k.resume.as_ref()),
                    _ => ("", None),
                };
                vec![
                    kind.into(),
                    name.clone(),
                    why.clone(),
                    k.url.clone(),
                    k.referrer.clone().unwrap_or_default(),
                    number(k.space.map(u64::from)),
                    k.cookies.to_string(),
                    part.to_owned(),
                    number(resume.map(|r| r.received)),
                    resume.map(|r| r.validator.clone()).unwrap_or_default(),
                    number(resume.and_then(|r| r.total)),
                    k.identity.clone().unwrap_or_default(),
                ]
            }
        };
        if parts.iter().any(|p| p.contains(['\t', '\n', '\r'])) {
            continue;
        }
        let line = format!("{time}\t{}", parts.join("\t"));
        if out.len() + line.len() < MAX_FILE {
            out.push('\n');
            out.push_str(&line);
        }
    }
    out.into_bytes()
}

pub(super) fn parse(bytes: &[u8], most: usize) -> Vec<(u64, Line)> {
    let Ok(text) = std::str::from_utf8(bytes) else { return Vec::new() };
    let mut lines = text.split('\n');
    if lines.next() != Some(HEAD) {
        return Vec::new();
    }
    lines
        .map(crate::settings::dated)
        .filter_map(|(time, row)| Some((time, line(row)?)))
        .take(most)
        .collect()
}

fn line(line: &str) -> Option<Line> {
    let mut parts: Vec<&str> = line.splitn(PARTS + 1, '\t').collect();
    // A legacy entry can be requested again but cannot claim its old path.
    if parts.len() == PARTS - 1 {
        parts.push("");
    }
    let some = |text: &str| Some(text.to_owned()).filter(|t| !t.is_empty());
    let whole = |path: &str| Some(PathBuf::from(path)).filter(|p| p.is_absolute());
    match parts[..] {
        ["d", name, path] => Some(Line::Done(name.into(), whole(path)?)),
        ["f", name, why] => Some(Line::Stopped(name.into(), why.into(), None)),
        [kind @ ("s" | "r"), name, why, url, referrer, space, cookies, part, received, validator, total, id] => {
            let identity = some(id);
            let part = whole(part).filter(|_| identity.is_some());
            let resume = received.parse().ok().filter(|_| part.is_some() && !validator.is_empty());
            let resume = resume.map(|received| ResumePoint { received, validator: validator.into(), total: total.parse().ok() });
            let space = if space.is_empty() { None } else { Some(space.parse().ok()?) };
            let kept = Kept { name: name.into(), part, identity, url: url.into(), referrer: some(referrer), space, cookies: cookies.parse().ok()?, resume };
            Some(match kind {
                "r" => Line::Running(name.into(), Some(kept)),
                _ => Line::Stopped(name.into(), why.into(), Some(kept)),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_records_can_retry_but_do_not_own_a_path() {
        let old = "s\tb\tstop\thttp://a.test/\t\t\t0\t/a/b.part\t1\ttag\t2";
        let Some(Line::Stopped(_, _, Some(k))) = line(old) else { panic!() };
        assert!(k.part.is_none() && k.resume.is_none() && k.identity.is_none());
    }

    #[test]
    fn a_list_comes_back() {
        let kept = Kept {
            name: "b.bin".into(),
            part: Some("/a/b.bin.part".into()),
            identity: Some("1-2-0".into()),
            url: "https://a.test/b?c".into(),
            referrer: Some("https://a.test/".into()),
            space: Some(2),
            cookies: 1,
            resume: Some(ResumePoint { received: 7, validator: "\"v\"".into(), total: Some(9) }),
        };
        let bare = Kept { part: None, identity: None, referrer: None, space: None, cookies: 0, resume: None, ..kept.clone() };
        let lines = [
            Line::Done("a.txt".into(), "/a/a.txt".into()),
            Line::Stopped("b.bin".into(), "it is late".into(), Some(kept.clone())),
            Line::Running("b.bin".into(), Some(kept)),
            Line::Stopped("b.bin".into(), String::new(), Some(bare)),
            Line::Stopped("c".into(), "HTTP 404".into(), None),
        ];
        assert_eq!(
            parse(b"leanium-downloads 1\nd\ta.txt\t/a/a.txt", 1),
            [(0, lines[0].clone())]
        );
        let lines = lines.map(|line| (42, line));
        let bytes = to_bytes(&lines);
        assert_eq!(parse(&bytes, 50), lines);
        assert_eq!(parse(&bytes, 1), lines[..1]);
        // One that nobody could ask for again is only named.
        let bare = to_bytes(&[(1, Line::Running("c".into(), None))]);
        assert_eq!(
            parse(&bare, 50),
            [(1, Line::Stopped("c".into(), INTERRUPTED.into(), None))]
        );
        // Nothing gets a line of its own by its name.
        let odd = [Line::Stopped("a\nd\tx\t/etc/x".into(), String::new(), None)];
        assert!(parse(&to_bytes(&odd.map(|line| (1, line))), 50).is_empty());
        for bad in [&b""[..], b"\xff", b"other\nd\ta\t/b", b"leanium-downloads 1\nd\ta\tb/c\nd\ta\ns\t\t\t\t\t\t\t\t\t\t\t\t"] {
            assert!(parse(bad, 50).is_empty(), "{bad:?}");
        }
    }
}
