//! What works behind the fence of the graphics processor, and what does not. It is the only test here, as the fence stays
//! around this process.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use lean_sys::metal::{Gpu, Kind, Spot, Target};
use lean_sys::shader::{link, translate, Stage, Wanted};
use lean_sys::{Sheet, Trouble};

#[test]
fn the_fence_lets_the_graphics_processor_through_and_nothing_else() {
    if lean_sys::confine_gpu().is_err() {
        // It says so only where there is none.
        lean_sys::metal::allow();
        assert!(Gpu::open(&[]).is_none(), "the fence does not go up");
        return;
    }
    assert!(std::fs::File::open("/System/Library/CoreServices/SystemVersion.plist").is_err());
    assert!(std::fs::read_dir("/").is_err() && std::process::Command::new("/usr/bin/true").status().is_err());
    assert!(std::net::TcpStream::connect("127.0.0.1:9").is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied));
    assert!(std::thread::available_parallelism().is_ok());

    // On a thread, as contexts are, with room for the translator.
    let work = || {
        let mut gpu = Gpu::open(&[Trouble::default()]).unwrap();
        let vertex = translate(Stage::Vertex, "attribute vec4 at; void main() { gl_Position = at; }", &[], 100).unwrap();
        let fragment = translate(Stage::Fragment, "void main() { gl_FragColor = vec4(1.0); }", &[], 100).unwrap();
        gpu.program(&link(&vertex, &fragment, &|_| None, Wanted::default()).unwrap()).map(drop).unwrap();
        let texture = gpu.texture(Kind::Flat, 64, 64, 7).unwrap();
        gpu.clear(&Target { color: Some((&texture, Spot::default())), depth: None }, Some([1.0, 0.0, 0.0, 1.0]), None, None).unwrap();
        gpu.shrink(&texture).unwrap();
        // This process makes it here; in ours the browser does.
        texture.size()
    };
    let size = std::thread::Builder::new().stack_size(16 << 20).spawn(work).unwrap().join().unwrap();
    assert_eq!(size, (64, 64));
    assert!(Sheet::new(1).is_err(), "it cannot make shared memory itself");
}
