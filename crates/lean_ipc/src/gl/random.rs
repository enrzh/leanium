//! Reproducible mutations of the real command encoding, including the frame header.
use super::*;
use crate::frame::{encode, Frames};

#[test]
fn fragmented_orders_and_damaged_lengths() {
    let mut state = 0x72a1_f315_954d_078bu64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut stream = Frames::default();
    for i in 0..8192u64 {
        let n = next() as usize % (MAX_NUMBERS + 1);
        let step = Step {
            call: next() as u16,
            numbers: (0..n).map(|_| f64::from_bits(next())).collect(),
            extra: match next() % 4 {
                0 => Extra::Bytes(next().to_le_bytes().to_vec()),
                1 => Extra::Text("é\0🦀".into()),
                2 => Extra::Sent,
                _ => Extra::None,
            },
        };
        let order = match next() % 8 {
            0 => Order::Long(next() as u32),
            1 => Order::Data(next().to_le_bytes().to_vec()),
            2 => Order::Open {
                size: [next() as u32, next() as u32],
                look: Look::default(),
                site: next(),
            },
            3 => Order::Show,
            4 | 5 => Order::Ask(step),
            _ => Order::Steps(vec![step; next() as usize % 9]),
        };
        let (mut bytes, _) = encode(i, &order, 0).unwrap();
        let split = next() as usize % bytes.len();
        stream.push(&bytes[..split], &mut vec![]);
        assert!(stream.next::<Order>().unwrap().is_none());
        stream.push(&bytes[split..], &mut vec![]);
        let decoded = stream.next::<Order>().unwrap().unwrap();
        // Compare bits, even for NaNs.
        assert_eq!(encode(decoded.about, &decoded.message, 0).unwrap().0, bytes);
        assert!(stream.is_empty());

        let at = next() as usize % bytes.len();
        match next() % 3 {
            0 => bytes.truncate(at),
            1 => bytes[at] ^= 1 << (next() % 8),
            _ => bytes[at..].iter_mut().take(4).for_each(|b| *b = 255),
        }
        let mut damaged = Frames::default();
        damaged.push(&bytes, &mut vec![]);
        match damaged.next::<Order>() {
            Ok(Some(e)) => {
                let (encoded, _) = encode(e.about, &e.message, 0).unwrap();
                assert!(bytes.starts_with(&encoded), "case {i}");
                assert!(e.message.size() <= FULL + MAX_INLINE + MAX_STEPS * 16 + 256);
            }
            Ok(None) => {}
            Err(fault) => {
                assert!(damaged.is_empty());
                assert_eq!(damaged.next::<Order>().unwrap_err(), fault);
            }
        }
    }
}

#[test]
fn over_limit_orders_are_rejected() {
    let step = Step {
        call: 1,
        numbers: vec![],
        extra: Extra::None,
    };
    for order in [
        Order::Steps(vec![step.clone(); MAX_STEPS + 1]),
        Order::Ask(Step {
            numbers: vec![f64::NAN; MAX_NUMBERS + 1],
            ..step.clone()
        }),
        Order::Ask(Step {
            extra: Extra::Bytes(vec![0; MAX_INLINE + 1]),
            ..step.clone()
        }),
        Order::Ask(Step {
            extra: Extra::Text("x".repeat(MAX_INLINE + 1)),
            ..step
        }),
        Order::Data(vec![0; MAX_PIECE + 1]),
    ] {
        let mut writer = Writer::default();
        order.write(&mut writer);
        let bytes = writer.finish();
        assert!(matches!(
            Order::read(order.kind(), &mut Reader::new(&bytes)),
            Err(Fault::Long(_))
        ));
    }
    for count in [MAX_STEPS as u32 + 1, u32::MAX] {
        assert!(Order::read(STEPS, &mut Reader::new(&count.to_le_bytes())).is_err());
    }
}

#[test]
fn full_pieces_do_not_accumulate_in_the_decoder() {
    let (bytes, _) = encode(1, &Order::Data(vec![42; MAX_PIECE]), 0).unwrap();
    let mut stream = Frames::default();
    for _ in 0..8 {
        for chunk in bytes.chunks(8191) {
            stream.push(chunk, &mut vec![]);
            if let Some(frame) = stream.next::<Order>().unwrap() {
                assert!(matches!(frame.message, Order::Data(b) if b.len() == MAX_PIECE));
            }
        }
        assert!(stream.is_empty());
        assert!(stream.next::<Order>().unwrap().is_none());
        assert!(!stream.is_large());
    }
    // The header alone must be enough to reject an oversized piece.
    let mut header = bytes[..crate::frame::HEAD].to_vec();
    header[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    stream.push(&header, &mut vec![]);
    assert!(matches!(stream.next::<Order>(), Err(Fault::Long(_))));
    assert!(stream.is_empty() && !stream.is_large());
}
