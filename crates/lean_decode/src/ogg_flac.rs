//! Ogg FLAC mapping version 1. Strip page headers inside the sound fence.
//! One logical stream. Keep only a bounded index, even for long recordings.
use lean_sys::audio::Source;
use std::sync::Arc;

struct Pages {
    file: Arc<dyn Source>,
    spans: Vec<(u64, u64, u64)>,
    length: u64,
}

impl Source for Pages {
    fn len(&self) -> u64 {
        self.length
    }
    fn read_at(&self, mut at: u64, into: &mut [u8]) -> usize {
        let start = self.spans.partition_point(|&(_, end, _)| end <= at);
        let mut done = 0;
        for &(from, end, offset) in &self.spans[start..] {
            if done == into.len() {
                break;
            }
            let count = ((end - at) as usize).min(into.len() - done);
            let n = self
                .file
                .read_at(offset + (at - from), &mut into[done..done + count])
                .min(count);
            done += n;
            if n < count {
                break;
            }
            at += n as u64;
        }
        done
    }
}

pub(super) fn unwrap_file(file: Arc<dyn Source>) -> Option<Arc<dyn Source>> {
    let mut magic = [0; 4];
    if file.read_at(0, &mut magic) != 4 || &magic != b"OggS" {
        return Some(file);
    }
    let mut pages = Pages {
        file,
        spans: Vec::new(),
        length: 0,
    };
    let mut at = 0u64;
    let mut serial = [0; 4];
    let mut continued = false;
    for sequence in 0..65536u32 {
        let mut h = [0; 27];
        if pages.file.read_at(at, &mut h) != 27
            || &h[..5] != b"OggS\0"
            || h[18..22] != sequence.to_le_bytes()
        {
            return None;
        }
        let mut lace = [0; 255];
        let lace = &mut lace[..h[26] as usize];
        if pages.file.read_at(at + 27, lace) != lace.len() {
            return None;
        }
        let data = at + 27 + lace.len() as u64;
        let size = lace.iter().map(|&b| u64::from(b)).sum::<u64>();
        at = data + size;
        if at > pages.file.len() {
            return None;
        }
        let skip = if sequence == 0 {
            let mut first = [0; 17];
            if h[5] != 2
                || lace.len() != 1
                || lace.first() != Some(&51)
                || pages.file.read_at(data, &mut first) != 17
                || &first[..7] != b"\x7fFLAC\x01\0"
                || &first[9..] != b"fLaC\0\0\0\x22"
            {
                return None;
            }
            serial.copy_from_slice(&h[14..18]);
            9
        } else {
            if serial != h[14..18] || h[5] & !4 != u8::from(continued) {
                return None;
            }
            0
        };
        if let Some(&last) = lace.last() {
            continued = last == 255
        }
        if size > skip {
            let end = pages.length + size - skip;
            pages.spans.push((pages.length, end, data + skip));
            pages.length = end;
        }
        if h[5] & 4 != 0 && !continued && at == pages.file.len() {
            return Some(Arc::new(pages));
        }
    }
    None
}

#[test]
fn mapping_and_reads_across_pages() {
    fn page(flags: u8, sequence: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 28];
        bytes[..4].copy_from_slice(b"OggS");
        bytes[5] = flags;
        bytes[18] = sequence;
        bytes[26] = 1;
        bytes[27] = payload.len() as u8;
        bytes.extend(payload);
        bytes
    }
    let mut first = b"\x7fFLAC\x01\0\0\x01fLaC\0\0\0\x22".to_vec();
    first.resize(51, 0);
    let mut file = page(2, 0, &first);
    file.extend(page(0, 1, &[132, 0, 0, 0]));
    file.extend(page(4, 2, &[255, 248]));
    let source = unwrap_file(Arc::new(file.clone())).unwrap();
    let mut data = [0; 48];
    assert_eq!(source.read_at(0, &mut data), 48);
    assert_eq!(&data[..4], b"fLaC");
    assert_eq!(&data[42..], &[132, 0, 0, 0, 255, 248]);
    file.pop();
    assert!(unwrap_file(Arc::new(file)).is_none());
}
