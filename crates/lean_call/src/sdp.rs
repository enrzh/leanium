//! Session descriptions between script and `str0m`, which writes and reads them properly.
//!
//! What it does not do: it calls its media by names of 16 letters and digits at most, it
//! answers with the direction that the other side would like and not with the one that
//! script wants, and it writes addresses of this machine down. Here lines are changed, one by one;
//! what is not known stays as it is.

mod codecs;

use crate::words::{Line, Told, MAX_LINES, MAX_NAME};

/// The lines of a description without their ends.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|l| l.trim_end_matches('\r')).filter(|l| !l.is_empty())
}

fn joined<'a>(lines: impl Iterator<Item = std::borrow::Cow<'a, str>>) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(&line);
        out.push_str("\r\n");
    }
    out
}

/// What the media are called outside, and by `str0m`.
#[derive(Clone, Debug, Default)]
pub struct Mids {
    pairs: Vec<(String, String)>,
    made: u32,
}

impl Mids {
    /// The name that `str0m` knows.
    pub fn inner(&self, outer: &str) -> Option<&str> {
        self.pairs.iter().find(|p| p.0 == outer).map(|p| p.1.as_str())
    }

    /// The name that script and the other side know.
    pub fn outer(&self, inner: &str) -> Option<&str> {
        self.pairs.iter().find(|p| p.1 == inner).map(|p| p.0.as_str())
    }

    fn inward(&mut self, outer: &str) -> String {
        if let Some(known) = self.inner(outer) {
            return known.to_owned();
        }
        // The name is in front of packets too, so it stays the same if it can.
        let fits = (1..=16).contains(&outer.len()) && outer.bytes().all(|b| b.is_ascii_graphic()) && self.outer(outer).is_none();
        let mut inner = outer.to_owned();
        while !fits && (inner == outer || self.outer(&inner).is_some()) {
            self.made += 1;
            inner = format!("r{}", self.made);
        }
        self.pairs.push((outer.to_owned(), inner.clone()));
        inner
    }

    fn outward(&mut self, inner: &str) -> String {
        if let Some(known) = self.outer(inner) {
            return known.to_owned();
        }
        // They are random, so that no other one has the same.
        let outer = inner.to_owned();
        self.pairs.push((outer.clone(), inner.to_owned()));
        outer
    }

    fn change(text: &str, mut name: impl FnMut(&str) -> String) -> String {
        joined(lines(text).map(|line| {
            if let Some(mid) = line.strip_prefix("a=mid:") {
                format!("a=mid:{}", name(mid.trim())).into()
            } else if let Some(group) = line.strip_prefix("a=group:BUNDLE") {
                let all: Vec<String> = group.split_ascii_whitespace().take(MAX_LINES + 1).map(&mut name).collect();
                format!("a=group:BUNDLE {}", all.join(" ")).into()
            } else {
                line.into()
            }
        }))
    }

    /// A description of the other side, for `str0m`. `None` if there are too many media, or
    /// names that are too long.
    pub fn read(&mut self, text: &str) -> Option<String> {
        let mids = || lines(text).filter_map(|l| l.strip_prefix("a=mid:"));
        if mids().count() > MAX_LINES || mids().any(|m| m.len() > 256) {
            return None;
        }
        Some(Mids::change(text, |mid| self.inward(mid)))
    }

    /// One of `str0m`, for script.
    pub fn write(&mut self, text: &str) -> String {
        Mids::change(text, |mid| self.outward(mid))
    }
}

/// Takes the ways to the other side out: the description without them, and them.
pub fn without_candidates(text: &str) -> (String, Vec<String>) {
    let mut found = Vec::new();
    let rest = joined(
        lines(text)
            .filter(|line| {
                let way = line.strip_prefix("a=").filter(|l| l.starts_with("candidate:"));
                if let Some(way) = way.filter(|w| found.len() < 100 && w.len() <= MAX_NAME) {
                    found.push(way.to_owned());
                }
                way.is_none() && *line != "a=end-of-candidates"
            })
            .map(Into::into)
            .collect::<Vec<_>>()
            .into_iter(),
    );
    (rest, found)
}

/// The two parts of a direction, if the line is one.
fn direction(line: &str) -> Option<(bool, bool)> {
    match line {
        "a=sendrecv" => Some((true, true)),
        "a=sendonly" => Some((true, false)),
        "a=recvonly" => Some((false, true)),
        "a=inactive" => Some((false, false)),
        _ => None,
    }
}

fn token(text: &str) -> &str {
    let word = text.split_ascii_whitespace().next().unwrap_or("");
    if word.len() <= 256 && word.bytes().all(|b| b.is_ascii_graphic()) { word } else { "" }
}

/// What the other side says about its media, in their order.
pub fn told(text: &str) -> Vec<Told> {
    let mut all: Vec<Told> = Vec::new();
    let mut whole = (true, true);
    let mut bundled: Vec<&str> = Vec::new();
    let mut zero: Vec<bool> = Vec::new();
    for line in lines(text) {
        if let Some(rest) = line.strip_prefix("m=") {
            if all.len() > MAX_LINES {
                break;
            }
            let mut words = rest.split_ascii_whitespace();
            let kind = token(words.next().unwrap_or("")).to_owned();
            zero.push(words.next() == Some("0"));
            all.push(Told { kind, sends: whole.0, receives: whole.1, ..Told::default() });
            continue;
        }
        let Some(medium) = all.last_mut() else {
            if let Some(group) = line.strip_prefix("a=group:BUNDLE") {
                bundled = group.split_ascii_whitespace().collect();
            }
            whole = direction(line).unwrap_or(whole);
            continue;
        };
        if let Some((sends, receives)) = direction(line) {
            (medium.sends, medium.receives) = (sends, receives);
        } else if let Some(mid) = line.strip_prefix("a=mid:") {
            medium.mid = token(mid).to_owned();
        } else if let Some(msid) = line.strip_prefix("a=msid:") {
            stream(medium, msid);
        } else if let Some(msid) = line.strip_prefix("a=ssrc:").and_then(|l| l.split_once(" msid:")) {
            // Older ones say it only here.
            stream(medium, msid.1);
        }
    }
    for (medium, zero) in all.iter_mut().zip(zero) {
        medium.is_off = zero && !bundled.contains(&medium.mid.as_str());
        if medium.is_off {
            (medium.sends, medium.receives) = (false, false);
        }
    }
    all
}

fn stream(medium: &mut Told, msid: &str) {
    let mut words = msid.split_ascii_whitespace();
    let (stream, track) = (token(words.next().unwrap_or("")), token(words.next().unwrap_or("")));
    let known = medium.streams.split(' ').any(|s| s == stream);
    if !stream.is_empty() && stream != "-" && !known && medium.streams.len() + stream.len() < MAX_NAME {
        if !medium.streams.is_empty() {
            medium.streams.push(' ');
        }
        medium.streams.push_str(stream);
    }
    if medium.track.is_empty() {
        medium.track = track.to_owned();
    }
}

/// Keep the offered order of negotiated video payloads until script asks for
/// another order. Answers have the same media slots as the offer.
pub(crate) fn offer_order(offer: &str, answer: &str) -> String {
    let mut offered = lines(offer).filter(|l| l.starts_with("m="));
    joined(lines(answer).map(|line| {
        if !line.starts_with("m=") {
            return line.into();
        }
        let Some(source) = offered.next() else {
            return line.into();
        };
        if !line.starts_with("m=video ") {
            return line.into();
        }
        let mut fields = line.split_ascii_whitespace().collect::<Vec<_>>();
        if let Some(pts) = fields.get_mut(3..) {
            let order = source
                .split_ascii_whitespace()
                .skip(3)
                .take(128)
                .collect::<Vec<_>>();
            pts.sort_by_key(|pt| order.iter().position(|p| p == pt).unwrap_or(usize::MAX));
        }
        fields.join(" ").into()
    }))
}

#[test]
fn default_answer_preserves_video_order_without_adding_payloads() {
    assert_eq!(
        offer_order("m=video 9 X 96 97 98", "m=video 9 X 98 96"),
        "m=video 9 X 96 98\r\n"
    );
}

/// Puts in what script wants of each medium: whether it sends and receives, as far as the other
/// side does its part, and what it sends. `wanted` are pairs of the name in the text and the line.
pub fn as_wanted(text: &str, wanted: &[(String, &Line)]) -> Option<String> {
    // Which medium a line belongs to is said somewhere in the middle of it.
    let mut parts: Vec<Vec<&str>> = vec![Vec::new()];
    for line in lines(text) {
        if line.starts_with("m=") {
            parts.push(Vec::new());
        }
        if let Some(part) = parts.last_mut() {
            part.push(line);
        }
    }
    let mut out: Vec<std::borrow::Cow<'_, str>> = Vec::new();
    let mut rejected = Vec::new();
    for part in parts {
        let mid = part.iter().find_map(|l| l.strip_prefix("a=mid:"));
        let Some((_, want)) = mid.and_then(|mid| wanted.iter().find(|w| w.0 == mid)) else {
            out.extend(part.into_iter().map(Into::into));
            continue;
        };
        let mut part = part;
        if !want.codecs.is_empty() && part.first().is_some_and(|s| s.starts_with("m=video ")) {
            let original = *part.first()?;
            if let Some(header) = codecs::arrange(&mut part, &want.codecs) {
                out.push(header.into());
            } else {
                // Keep the m-line slot and its formats, outside BUNDLE.
                let mut fields = original.split_ascii_whitespace().collect::<Vec<_>>();
                *fields.get_mut(1)? = "0";
                out.push(fields.join(" ").into());
                rejected.push(mid?);
                out.extend(
                    part.into_iter()
                        .filter(|l| {
                            l.starts_with("c=")
                                || l.starts_with("a=mid:")
                                || l.starts_with("a=rtpmap:")
                                || l.starts_with("a=fmtp:")
                        })
                        .map(Into::into),
                );
                out.push("a=inactive".into());
                continue;
            }
        }
        for line in part {
            if line.starts_with("a=msid:") || line.starts_with("a=ssrc:") && line.contains(" msid:") {
                continue;
            }
            let Some((sends, receives)) = direction(line) else {
                out.push(line.into());
                continue;
            };
            let sends = sends && want.sends;
            out.push(
                match (sends, receives && want.receives) {
                    (true, true) => "a=sendrecv",
                    (true, false) => "a=sendonly",
                    (false, true) => "a=recvonly",
                    (false, false) => "a=inactive",
                }
                .into(),
            );
            if sends && !want.track.is_empty() {
                let stream = if want.stream.is_empty() { "-" } else { &want.stream };
                out.push(format!("a=msid:{stream} {}", want.track).into());
            }
        }
    }
    if !rejected.is_empty() {
        out.retain_mut(|line| {
            let Some(group) = line.strip_prefix("a=group:BUNDLE ") else {
                return true;
            };
            let kept = group
                .split_ascii_whitespace()
                .filter(|m| !rejected.contains(m))
                .collect::<Vec<_>>();
            if kept.is_empty() {
                return false;
            }
            *line = format!("a=group:BUNDLE {}", kept.join(" ")).into();
            true
        });
    }
    Some(joined(out.into_iter()))
}

/// A way to this side as script may see it: with this name in the place of the address, and without
/// the address behind it.
pub fn hidden(candidate: &str, name: Option<&str>) -> String {
    let mut words: Vec<&str> = candidate.split_ascii_whitespace().collect();
    if let (Some(name), Some(at)) = (name, words.get_mut(4)) {
        *at = name;
    }
    for (key, value) in [("raddr", "0.0.0.0"), ("rport", "0")] {
        if let Some(at) = words.iter().position(|w| *w == key).and_then(|at| words.get_mut(at + 1)) {
            *at = value;
        }
    }
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::words::Kind;

    const OFFER: &str = "v=0\r\na=group:BUNDLE audio-1 data\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:audio-1\r\na=sendonly\r\na=msid:s1 t1\r\na=msid:s2 t1\r\na=candidate:1 1 udp 1 192.0.2.1 9 typ host\r\na=end-of-candidates\r\nm=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:data\r\nm=video 0 UDP/TLS/RTP/SAVPF 96\r\na=mid:v\r\n";

    #[test]
    fn names_of_media_go_in_and_come_out_again() {
        let mut mids = Mids::default();
        let inner = mids.read(OFFER).unwrap();
        assert!(inner.contains("a=group:BUNDLE audio-1 data\r\n") && inner.contains("a=mid:audio-1\r\n"));
        assert_eq!(mids.write(&inner), OFFER);
        assert_eq!((mids.inner("data"), mids.outer("data"), mids.inner("7")), (Some("data"), Some("data"), None));
        // What `str0m` cannot name gets another name there.
        let long = "a=mid:a-name-of-more-than-16-letters\r\n";
        assert_eq!(mids.read(long).unwrap(), "a=mid:r1\r\n");
        assert_eq!(mids.write("a=mid:r1\r\n"), long);
        assert!(Mids::default().read(&"a=mid:1\n".repeat(MAX_LINES + 1)).is_none());
    }

    #[test]
    fn it_is_known_what_the_other_side_sends() {
        let all = told(OFFER);
        assert_eq!(all.len(), 3);
        assert_eq!((all[0].streams.as_str(), all[0].track.as_str(), all[0].sends, all[0].receives), ("s1 s2", "t1", true, false));
        assert!(!all[1].is_off && all[2].is_off && !all[2].sends);
        assert!(told("a=mid:1").is_empty());
    }

    #[test]
    fn ways_are_taken_out_and_hidden() {
        let (rest, ways) = without_candidates(OFFER);
        assert!(!rest.contains("candidate"));
        assert_eq!(ways, ["candidate:1 1 udp 1 192.0.2.1 9 typ host"]);
        let way = "candidate:2 1 udp 1 198.51.100.1 9 typ srflx raddr 192.168.1.2 rport 77";
        assert_eq!(hidden(way, None), "candidate:2 1 udp 1 198.51.100.1 9 typ srflx raddr 0.0.0.0 rport 0");
        assert_eq!(hidden(&ways[0], Some("x.local")), "candidate:1 1 udp 1 x.local 9 typ host");
        assert_eq!(hidden("raddr", Some("x")), "raddr");
    }

    #[test]
    fn incompatible_video_leaves_audio_bundled() {
        let text = "v=0\na=group:BUNDLE a v\nm=audio 9 X 1\na=mid:a\na=sendrecv\nm=video 9 X 96\na=mid:v\na=rtpmap:96 VP8/90000\na=sendrecv\n";
        let video = Line {
            codecs: vec![crate::words::Codec::H264],
            mid: "v".into(),
            kind: Kind::Video,
            sends: true,
            receives: true,
            stream: String::new(),
            track: String::new(),
            layers: vec![],
        };
        let answer = as_wanted(text, &[("v".into(), &video)]).unwrap();
        assert!(answer.contains("a=group:BUNDLE a\r\n"));
        assert!(answer.contains("m=video 0 X 96"));
        let media = told(&answer);
        assert!(media[0].sends && media[0].receives && media[1].is_off);
    }

    #[test]
    fn an_answer_says_what_script_wants() {
        let line = |sends, receives| Line { codecs: vec![], mid: "0".into(), kind: Kind::Audio, sends, receives, stream: "s".into(), track: "t".into(), layers: vec![] };
        let text = "v=0\r\nm=audio 9 X 1\r\na=mid:0\r\na=sendrecv\r\na=msid:other one\r\na=ssrc:5 cname:c\r\n";
        let made = |l: &Line| as_wanted(text, &[("0".into(), l)]).unwrap();
        assert_eq!(made(&line(true, false)), "v=0\r\nm=audio 9 X 1\r\na=mid:0\r\na=sendonly\r\na=msid:s t\r\na=ssrc:5 cname:c\r\n");
        assert_eq!(made(&line(false, true)), "v=0\r\nm=audio 9 X 1\r\na=mid:0\r\na=recvonly\r\na=ssrc:5 cname:c\r\n");
        // The other side does not want to receive.
        assert!(as_wanted(&text.replace("sendrecv", "recvonly"), &[("0".into(), &line(true, true))]).unwrap().contains("a=recvonly"));
    }
}
