use super::*;

fn check(record: &mut Record, call: Call, numbers: &[f64]) -> Result<(), u32> {
    record.check(
        call,
        &Step {
            call: call as u16,
            numbers: numbers.to_vec(),
            extra: Extra::None,
        },
    )
}

#[test]
fn names_follow_their_context_and_kind() {
    let mut records = [Record::default(), Record::default()];
    // 0 absent, 1 live, 2 deleted but potentially still attached.
    let mut model = [[[0u8; 64]; KINDS]; 2];
    let mut seed = 0xd5ab_7b39u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize
    };
    for turn in 0..50000 {
        let c = next() % 2;
        let kind = next() % KINDS;
        let slot = next() % 64;
        let id = (slot + 1) as f64;
        let retained = matches!(kind as u32, SHADER | PROGRAM);
        let state = &mut model[c][kind][slot];
        let r = &mut records[c];
        let (call, expected) = match next() % 3 {
            0 if *state == 0 => {
                *state = 1;
                (Call::create, Ok(()))
            }
            0 => (Call::create, Err(INVALID_VALUE)),
            1 if *state == 1 => {
                *state = if retained { 2 } else { 0 };
                (Call::remove, Ok(()))
            }
            1 => (Call::remove, Err(INVALID_OPERATION)),
            _ => {
                let (call, at) = [
                    (Call::bindBuffer, 1),
                    (Call::bindTexture, 1),
                    (Call::bindRenderbuffer, 1),
                    (Call::bindFramebuffer, 1),
                    (Call::compileShader, 0),
                    (Call::linkProgram, 0),
                    (Call::bindVertexArray, 0),
                    (Call::bindSampler, 1),
                    (Call::beginQuery, 1),
                    (Call::clientWaitSync, 0),
                    (Call::bindTransformFeedback, 1),
                ][kind];
                let mut args = [0.0; 2];
                args[at] = id;
                let expected = if *state != 0 {
                    Ok(())
                } else if retained {
                    Err(INVALID_VALUE)
                } else {
                    Err(INVALID_OPERATION)
                };
                assert_eq!(check(r, call, &args), expected, "turn {turn}");
                continue;
            }
        };
        assert_eq!(check(r, call, &[kind as f64, id]), expected, "turn {turn}");
        let names = &model[c][kind];
        assert_eq!(
            r.known[kind].len(),
            names.iter().filter(|&&v| v != 0).count()
        );
        if retained {
            assert_eq!(
                r.live[kind - SHADER as usize].len(),
                names.iter().filter(|&&v| v == 1).count()
            );
        }
    }
}

#[test]
fn repeated_removal_cannot_buy_another_live_name() {
    for kind in [SHADER, PROGRAM] {
        let mut r = Record::default();
        let args = |id: usize| [f64::from(kind), id as f64];
        for id in 1..=MOST_SHADERS {
            check(&mut r, Call::create, &args(id)).unwrap();
        }
        check(&mut r, Call::remove, &args(1)).unwrap();
        check(&mut r, Call::create, &args(MOST_SHADERS + 1)).unwrap();
        assert_eq!(
            check(&mut r, Call::remove, &args(1)),
            Err(INVALID_OPERATION)
        );
        assert_eq!(
            check(&mut r, Call::create, &args(MOST_SHADERS + 2)),
            Err(OUT_OF_MEMORY)
        );
    }
}

#[test]
fn extreme_numbers_do_not_escape_the_gate() {
    let mut r = Record::default();
    let odd = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -0.5,
        1e300,
        2.5,
        0.0,
        1.0,
    ];
    for code in 0..=u16::MAX {
        let Some(call) = Call::new(code.into()) else {
            continue;
        };
        for start in 0..odd.len() {
            let mut numbers = odd;
            numbers.rotate_left(start);
            let _ = check(&mut r, call, &numbers);
            if let Some(Shape::Bytes(len)) = shape(call, &numbers, &Extra::Sent, MAX_DATA) {
                assert!(len <= MAX_DATA);
            }
        }
    }
}
