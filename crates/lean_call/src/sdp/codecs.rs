//! Order generated local SDP by codec without changing payload numbers.
use crate::words::Codec;
use std::collections::HashMap;

/// Take the media header out of the section and remove attributes belonging
/// to omitted payloads. Keep each retransmission format with its primary.
pub(super) fn arrange(part: &mut Vec<&str>, codecs: &[Codec]) -> Option<String> {
    let &first = part.first()?;
    let mut fields = first.split_ascii_whitespace();
    let mut header = fields.by_ref().take(3).collect::<Vec<_>>();
    let mut payloads = fields.collect::<Vec<_>>();
    part.remove(0);
    if header.get(1) == Some(&"0") {
        header.extend(payloads);
        return Some(header.join(" "));
    }
    let mut ranks = HashMap::new();
    let mut repairs = Vec::new();
    for &line in part.iter() {
        if let Some((pt, spec)) = line
            .strip_prefix("a=rtpmap:")
            .and_then(|s| s.split_once(' '))
        {
            let name = spec.split('/').next()?;
            if let Some(rank) = codecs.iter().position(|c| match c {
                Codec::Vp8 => name.eq_ignore_ascii_case("vp8"),
                Codec::H264 => name.eq_ignore_ascii_case("h264"),
                _ => false,
            }) {
                ranks.insert(pt, rank);
            }
        }
        if let Some((pt, params)) = line.strip_prefix("a=fmtp:").and_then(|s| s.split_once(' ')) {
            if let Some(base) = params
                .split(';')
                .find_map(|p| p.trim().strip_prefix("apt="))
            {
                repairs.push((pt, base));
            }
        }
    }
    for (pt, base) in repairs {
        if let Some(&rank) = ranks.get(base) {
            ranks.insert(pt, rank);
        }
    }
    payloads.retain(|pt| ranks.contains_key(pt));
    if payloads.is_empty() {
        return None;
    }
    payloads.sort_by_key(|pt| ranks.get(pt).copied());
    header.extend(payloads);
    part.retain(|line| {
        let pt = ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"]
            .iter()
            .find_map(|prefix| line.strip_prefix(*prefix)?.split_ascii_whitespace().next());
        pt.is_none_or(|p| p == "*" || ranks.contains_key(p))
    });
    Some(header.join(" "))
}

#[test]
fn video_order_and_retransmissions() {
    let part = vec![
        "m=video 9 X 96 97 98",
        "a=rtpmap:96 VP8/90000",
        "a=rtpmap:97 rtx/90000",
        "a=fmtp:97 apt=96",
        "a=rtpmap:98 H264/90000",
        "a=rtcp-fb:96 nack",
    ];
    let mut all = part.clone();
    assert_eq!(
        arrange(&mut all, &[Codec::H264, Codec::Vp8]).unwrap(),
        "m=video 9 X 98 96 97"
    );
    let mut only = part;
    assert_eq!(
        arrange(&mut only, &[Codec::H264]).unwrap(),
        "m=video 9 X 98"
    );
    assert_eq!(only, ["a=rtpmap:98 H264/90000"]);
}
