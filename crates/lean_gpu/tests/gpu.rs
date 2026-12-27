//! `leanium-gpu` itself. Where there is no graphics processor nothing is tested. One test, as the process is one for all.

use std::process::Command;
use std::time::{Duration, Instant};

use lean_gpu::{Context, Look};
use lean_paint::webgl::{Answer, Call, Data};

const LOOK: Look = Look { alpha: true, depth: true, stencil: false, premultiplied: true, preserve: false, smooth: false, is_two: false };
const VERTEX: &str = "attribute vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }";
const FRAGMENT: &str = "precision mediump float; uniform vec4 color; void main() { gl_FragColor = color; }";

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < Duration::from_secs(40), "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn number(c: &mut Context, call: Call, numbers: &[f64]) -> f64 {
    match c.call(call, numbers, Data::None) {
        Answer::Number(v) => v,
        other => panic!("{call:?}: {other:?}"),
    }
}

/// Clears to red and draws a green triangle in the lower left half.
fn draw(c: &mut Context) {
    let text = |t: &str| Data::Text(t.into());
    for (id, kind, source) in [(1.0, 35633.0, VERTEX), (2.0, 35632.0, FRAGMENT)] {
        c.call(Call::create, &[4.0, id, kind], Data::None);
        c.call(Call::shaderSource, &[id], text(source));
        c.call(Call::compileShader, &[id, 0.0], Data::None);
    }
    c.call(Call::create, &[5.0, 3.0], Data::None);
    c.call(Call::attachShader, &[3.0, 1.0], Data::None);
    c.call(Call::attachShader, &[3.0, 2.0], Data::None);
    c.call(Call::bindAttribLocation, &[3.0, 0.0], text("at"));
    c.call(Call::linkProgram, &[3.0], Data::None);
    assert_eq!(c.call(Call::getProgramParameter, &[3.0, 35714.0], Data::None), Answer::Bool(true));
    c.call(Call::useProgram, &[3.0], Data::None);
    let Answer::Numbers(place) = c.call(Call::getUniformLocation, &[3.0], text("color")) else { panic!("no place") };
    let floats = |v: &[f32]| Data::Bytes(v.iter().flat_map(|v| v.to_le_bytes()).collect());
    c.call(Call::uniform, &[place[0], place[1], 0.0, 1.0, 4.0], floats(&[0.0, 1.0, 0.0, 1.0]));
    c.call(Call::create, &[0.0, 4.0], Data::None);
    c.call(Call::bindBuffer, &[34962.0, 4.0], Data::None);
    c.call(Call::bufferData, &[34962.0, 35044.0], floats(&[-1.0, -1.0, 1.0, -1.0, -1.0, 1.0]));
    c.call(Call::vertexAttribArray, &[0.0, 1.0], Data::None);
    c.call(Call::vertexAttribPointer, &[0.0, 2.0, 5126.0, 0.0, 0.0, 0.0], Data::None);
    c.call(Call::clearColor, &[1.0, 0.0, 0.0, 1.0], Data::None);
    c.call(Call::clear, &[16384.0], Data::None);
    c.call(Call::drawArrays, &[4.0, 0.0, 3.0], Data::None);
}

#[test]
fn it_draws_and_dies_alone() {
    assert!(Context::open(64, 32, LOOK, "a").is_none() && lean_gpu::process().is_none(), "nobody has allowed it");
    lean_gpu::allow();
    let Some(mut c) = Context::open(64, 32, LOOK, "a") else {
        assert!(!cfg!(all(target_os = "macos", target_arch = "aarch64")), "a context was expected");
        return;
    };
    assert_eq!(c.size(), (64, 32));
    draw(&mut c);
    assert_eq!(number(&mut c, Call::getError, &[]), 0.0);
    // The lowest line first, as GL has it.
    let read = c.call(Call::readPixels, &[0.0, 0.0, 64.0, 32.0, 6408.0, 5121.0], Data::Bytes(vec![9; 64 * 32 * 4]));
    let Answer::Bytes(pixels) = read else { panic!("no pixels") };
    assert_eq!((&pixels[..4], &pixels[pixels.len() - 4..]), (&[0, 255, 0, 255][..], &[255, 0, 0, 255][..]));
    {
        let frame = c.show().expect("a picture");
        assert!(frame.width == 64 && frame.height == 32 && frame.premultiplied);
        let mut row = [0; 64 * 4];
        assert!(frame.row(0, &mut row));
        assert_eq!(row[row.len() - 4..], [255, 0, 0, 255]);
        assert!(frame.row(31, &mut row));
        assert_eq!(row[..4], [0, 255, 0, 255]);
    }
    assert!(c.show().is_none() && !c.is_lost(), "there is nothing new");
    // Data that comes in pieces.
    c.call(Call::bufferData, &[34962.0, 35044.0], Data::Bytes(vec![1; 5 << 20]));
    assert_eq!(number(&mut c, Call::getBufferParameter, &[34962.0, 34660.0]), f64::from(5 << 20));

    // It is killed: this process goes on, and the next context gets another one.
    let first = lean_gpu::process().unwrap();
    let mut idle = Context::open(8, 8, LOOK, "b").unwrap();
    assert_eq!(lean_gpu::process(), Some(first));
    assert!(Command::new("/bin/kill").args(["-KILL", &first.to_string()]).status().unwrap().success());
    until("both are lost", || {
        c.call(Call::sync, &[], Data::None);
        idle.call(Call::sync, &[], Data::None);
        c.is_lost() && idle.is_lost()
    });
    assert_eq!(number(&mut c, Call::getError, &[]), 37442.0);

    // It hangs, with work of one site.
    let mut hangs = Context::open(8, 8, LOOK, "c").unwrap();
    let second = lean_gpu::process().unwrap();
    assert_ne!(first, second);
    assert!(Command::new("/bin/kill").args(["-STOP", &second.to_string()]).status().unwrap().success());
    let start = Instant::now();
    assert_eq!(number(&mut hangs, Call::getError, &[]), 37442.0);
    assert!(start.elapsed() >= lean_gpu::SILENCE - Duration::from_secs(1) && start.elapsed() < lean_gpu::SILENCE * 2);
    assert!(hangs.had_trouble() && Context::open(8, 8, LOOK, "c").is_none(), "its site has the blame");

    // It ends some time after the last context.
    let last = Context::open(8, 8, LOOK, "d").unwrap();
    assert!(lean_gpu::process().is_some());
    drop((c, idle, hangs, last));
    until("it ends", || lean_gpu::process().is_none());
}
