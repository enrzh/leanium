//! Streaming containers. Only the first Blob has a header. Neither format
//! needs a seek back to the beginning when recording ends.
use lean_sys::encode::Coded;

fn element(id: u32, body: &[u8]) -> Vec<u8> {
    let mut out = id
        .to_be_bytes()
        .into_iter()
        .skip_while(|b| *b == 0)
        .collect::<Vec<_>>();
    out.extend((0x1000_0000 | body.len() as u32).to_be_bytes());
    out.extend(body);
    out
}

pub(super) fn webm(channels: u8) -> Vec<u8> {
    let mut out = element(
        0x1a45_dfa3,
        &[
            element(0x4282, b"webm"),
            element(0x4287, &[4]),
            element(0x4285, &[2]),
        ]
        .concat(),
    );
    out.extend([0x18, 0x53, 0x80, 0x67, 0xff]);
    out.extend(element(
        0x1549_a966,
        &[
            element(0x2ad7b1, &1_000_000u32.to_be_bytes()),
            element(0x4d80, b"Leanium"),
            element(0x5741, b"Leanium"),
        ]
        .concat(),
    ));
    let mut head = *b"OpusHead\x01\x01\x38\x01\x80\xbb\0\0\0\0\0";
    head[9] = channels;
    let track = [
        element(0xd7, &[1]),
        element(0x73c5, &[1]),
        element(0x83, &[2]),
        element(0x86, b"A_OPUS"),
        element(0x63a2, &head),
        element(0x56aa, &6_500_000u32.to_be_bytes()),
        element(0x56bb, &80_000_000u32.to_be_bytes()),
        element(
            0xe1,
            &[
                element(0xb5, &48000f32.to_be_bytes()),
                element(0x9f, &[channels]),
            ]
            .concat(),
        ),
    ];
    out.extend(element(0x1654_ae6b, &element(0xae, &track.concat())));
    out
}

pub(super) fn opus(out: &mut Vec<u8>, at: u64, packet: &[u8]) {
    let block = element(0xa3, &[&[0x81, 0, 0, 0x80][..], packet].concat());
    out.extend(element(
        0x1f43_b675,
        &[element(0xe7, &(at / 48).to_be_bytes()), block].concat(),
    ));
}

fn bx(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (8 + data.len() as u32).to_be_bytes().to_vec();
    out.extend(name);
    out.extend(data);
    out
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

const MATRIX: [u32; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30];

fn track(video: Option<(u32, u32, &[u8])>, channels: u8) -> Vec<u8> {
    let (w, h, _) = video.unwrap_or_default();
    let (id, rate, volume) = if video.is_some() {
        (1, 90000, 0)
    } else {
        (2, 48000, 0x01000000)
    };
    let mut head = words(&[7, 0, 0, id, 0, 0, 0, 0, 0, volume]);
    head.extend(words(&MATRIX));
    head.extend(words(&[w << 16, h << 16]));
    let mut media = bx(b"mdhd", &words(&[0, 0, 0, rate, 0, 0x55c40000]));
    let mut handler = words(&[0, 0]);
    handler.extend(if video.is_some() { b"vide" } else { b"soun" });
    handler.extend([0; 13]);
    media.extend(bx(b"hdlr", &handler));
    let mut info = if video.is_some() {
        bx(b"vmhd", &words(&[1, 0, 0]))
    } else {
        bx(b"smhd", &words(&[0, 0]))
    };
    info.extend(bx(
        b"dinf",
        &bx(
            b"dref",
            &[words(&[0, 1]), bx(b"url ", &words(&[1]))].concat(),
        ),
    ));
    let entry = if let Some((_, _, config)) = video {
        let mut data = words(&[0, 1, 0, 0, 0, 0, w << 16 | h, 0x00480000, 0x00480000, 0]);
        data.extend([0, 1]);
        data.extend([0; 32]);
        data.extend([0, 24, 255, 255]);
        data.extend(bx(b"avcC", config));
        bx(b"avc1", &data)
    } else {
        let mut data = words(&[0, 1, 0, 0, u32::from(channels) << 16 | 16, 0, 48000 << 16]);
        // ES descriptor, MPEG-4 audio decoder, AAC-LC at 48 kHz, SL.
        let mut desc = vec![0, 0, 0, 0, 3, 25, 0, 2, 0, 4, 17, 0x40, 0x15, 0, 0x10, 0];
        desc.extend(words(&[256000, 96000]));
        desc.extend([5, 2, 0x11, 0x80 | (channels << 3), 6, 1, 2]);
        data.extend(bx(b"esds", &desc));
        bx(b"mp4a", &data)
    };
    let mut table = bx(b"stsd", &[words(&[0, 1]), entry].concat());
    for name in [b"stts", b"stsc", b"stsz", b"stco"] {
        table.extend(bx(name, &vec![0; if name == b"stsz" { 12 } else { 8 }]));
    }
    info.extend(bx(b"stbl", &table));
    media.extend(bx(b"minf", &info));
    bx(b"trak", &[bx(b"tkhd", &head), bx(b"mdia", &media)].concat())
}

pub(super) fn mp4(video: Option<(u32, u32, &[u8])>, channels: u8) -> Vec<u8> {
    let mut out = bx(b"ftyp", b"iso6\0\0\0\x01iso6isommp41");
    let mut head = words(&[0, 0, 0, 1000, 0, 65536, 0x01000000, 0, 0]);
    head.extend(words(&MATRIX));
    head.extend(words(&[0, 0, 0, 0, 0, 0, 3]));
    let mut movie = bx(b"mvhd", &head);
    let mut extends = Vec::new();
    if video.is_some() {
        movie.extend(track(video, 0));
        extends.extend(bx(b"trex", &words(&[0, 1, 1, 0, 0, 0])));
    }
    if channels != 0 {
        movie.extend(track(None, channels));
        extends.extend(bx(b"trex", &words(&[0, 2, 1, 0, 0, 0])));
    }
    movie.extend(bx(b"mvex", &extends));
    out.extend(bx(b"moov", &movie));
    out
}

/// One sample per fragment, with an explicit decode time and a moof-relative offset.
pub(super) fn fragment(
    out: &mut Vec<u8>,
    seq: &mut u32,
    id: u32,
    time: u64,
    duration: u32,
    key: bool,
    data: &[u8],
) {
    *seq = seq.saturating_add(1);
    let mut moof = bx(b"mfhd", &words(&[0, *seq]));
    let mut traf = bx(b"tfhd", &words(&[0x020000, id]));
    traf.extend(bx(
        b"tfdt",
        &words(&[1 << 24, (time >> 32) as u32, time as u32]),
    ));
    let flags = if key { 0x02000000 } else { 0x01010000 };
    // moof, traf and mdat headers plus a 32-byte trun.
    let offset = (moof.len() + traf.len() + 24 + 32) as u32;
    traf.extend(bx(
        b"trun",
        &words(&[0x701, 1, offset, duration, data.len() as u32, flags]),
    ));
    moof.extend(bx(b"traf", &traf));
    out.extend(bx(b"moof", &moof));
    out.extend(bx(b"mdat", data));
}

/// VideoToolbox gives the call encoder four-byte start codes and puts
/// the two parameter sets before every IDR. MP4 keeps them in avcC.
pub(super) fn avc(frame: &mut Coded) -> Option<Vec<u8>> {
    let mut rest = frame.bytes.as_slice();
    let mut sample = Vec::new();
    let mut config = Vec::new();
    while !rest.is_empty() {
        let units = rest.strip_prefix(&[0, 0, 0, 1])?;
        let n = units
            .windows(4)
            .position(|w| w == [0, 0, 0, 1])
            .unwrap_or(units.len());
        let unit = units.get(..n)?;
        rest = units.get(n..)?;
        match unit.first()? & 31 {
            7 | 8 => {
                if unit.first()? & 31 == 7 {
                    config.push(1);
                    config.extend(unit.get(1..4)?);
                    config.extend([255, 225]);
                } else {
                    config.push(1);
                }
                config.extend(u16::try_from(n).ok()?.to_be_bytes());
                config.extend(unit);
            }
            _ => {
                sample.extend((n as u32).to_be_bytes());
                sample.extend(unit);
            }
        }
    }
    frame.bytes = sample;
    (!frame.bytes.is_empty()).then_some(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{matroska, segments};
    use segments::Event;

    #[test]
    fn stereo_is_declared_in_both_containers() {
        let opus = webm(2);
        assert!(opus.windows(10).any(|s| s == b"OpusHead\x01\x02"));
        let aac = mp4(None, 2);
        assert!(aac.windows(4).any(|s| s == [5, 2, 0x11, 0x90]));
        let at = aac.windows(4).position(|s| s == b"mp4a").unwrap();
        assert_eq!(&aac[at + 20..at + 22], &[0, 2]);
    }

    #[test]
    fn recorder_chunks_share_one_webm_header() {
        let mut parser = matroska::Parser::new(matroska::Use::Sound);
        let mut times = Vec::new();
        let mut take = |event| {
            if let Event::Sample(s) = event {
                times.push(s.shown);
            }
            true
        };
        let mut chunk = webm(1);
        for at in [0, 960, 1920] {
            opus(&mut chunk, at, &[0xfc, 1]);
            assert!(parser.push(std::mem::take(&mut chunk), &mut take));
        }
        assert!(parser.finish(&mut take));
        assert_eq!(times.len(), 3);
        assert_eq!(times[2] - times[0], 40000);
    }

    #[test]
    fn recorder_fragments_reach_both_tracks() {
        let mut frame = Coded {
            time: 0,
            is_key: true,
            bytes: vec![
                0, 0, 0, 1, 103, 66, 0, 31, 0, 0, 0, 1, 104, 1, 0, 0, 0, 1, 101, 2,
            ],
        };
        let config = avc(&mut frame).unwrap();
        let mut data = mp4(Some((640, 480, &config)), 1);
        let mut seq = 0;
        fragment(&mut data, &mut seq, 1, 0, 3000, true, &frame.bytes);
        fragment(&mut data, &mut seq, 2, 1024, 1024, true, &[1, 2, 3]);
        let mut parser = segments::Parser::default();
        let mut samples = Vec::new();
        for chunk in data.chunks(17) {
            assert!(parser.push(chunk.to_vec(), &mut |e| {
                if let Event::Sample(s) = e {
                    samples.push((s.kind, s.data));
                }
                true
            }));
        }
        assert_eq!(
            samples,
            [
                (segments::VIDEO, vec![0, 0, 0, 2, 101, 2]),
                (segments::AUDIO, vec![1, 2, 3])
            ]
        );
    }
}
