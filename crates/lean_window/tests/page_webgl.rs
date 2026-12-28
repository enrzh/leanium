//! WebGL in a page in a process of its own (`--page-processes`) and in one without, from a server on this machine. `leanium-gpu`
//! draws, and the browser stands between. Needs `leanium-page` and `leanium-gpu` next to `leanium-window`.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

/// Draws, reads it back, and looks at what the canvas shows afterwards.
const PAGE: &str = "<title>waits</title><canvas id=c width=40 height=40></canvas><div id=d></div><script>
    const g = c.getContext('webgl');
    if (g === null) d.append('no context');
    else {
        const shader = (type, text) => { const s = g.createShader(type); g.shaderSource(s, text); g.compileShader(s); return s; };
        const p = g.createProgram();
        g.attachShader(p, shader(g.VERTEX_SHADER, 'attribute vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }'));
        g.attachShader(p, shader(g.FRAGMENT_SHADER, 'void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }'));
        g.linkProgram(p); g.useProgram(p);
        g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer());
        g.bufferData(g.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1]), g.STATIC_DRAW);
        g.enableVertexAttribArray(0); g.vertexAttribPointer(0, 2, g.FLOAT, false, 0, 0);
        g.drawArrays(g.TRIANGLES, 0, 3);
        const at = new Uint8Array(4); g.readPixels(5, 5, 1, 1, g.RGBA, g.UNSIGNED_BYTE, at);
        const two = document.createElement('canvas').getContext('2d'); two.drawImage(c, 0, 0);
        d.append(`read ${at} seen ${two.getImageData(5, 34, 1, 1).data} and ${two.getImageData(35, 5, 1, 1).data} error ${g.getError()} end`);
    }</script>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            lines.take_while(|l| !l.is_empty()).for_each(drop);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{PAGE}", PAGE.len());
        }
    });
    url
}

fn shows(name: &str, more: &[&str], text: &str) {
    let file = std::env::temp_dir().join(format!("lean_window-page-webgl-{name}-{}.txt", std::process::id()));
    std::fs::write(&file, format!("open {}\nwait-loaded\nwait-for {text}\nquit\n", serve())).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--local-only", "--size", "640x480"])
        .args(more)
        .arg("--script")
        .arg(&file)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?}: {errors}", out.status);
    assert!(!errors.contains("leanium-page:") && !errors.contains("leanium-gpu") && !errors.contains("not heard"), "{errors}");
    let _ = std::fs::remove_file(&file);
}

const DRAWN: &str = "read 255,0,0,255 seen 255,0,0,255 and 0,0,0,0 error 0 end";

#[test]
fn a_page_process_draws_through_the_browser() {
    shows("apart", &["--page-processes"], DRAWN);
}

#[test]
fn a_page_of_the_browser_draws() {
    shows("one", &["--one-process"], DRAWN);
}

#[test]
fn webgl_switches_override_the_profile_for_one_run_in_both_modes() {
    let dir = std::env::temp_dir().join(format!("lean_window-webgl-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let save = |line: &str| {
        let profile = lean_net::Profile::open(&dir).unwrap();
        profile
            .write_own(
                "settings",
                format!("leanium-settings 1\n{line}\n").as_bytes(),
            )
            .unwrap();
    };
    let path = dir.to_str().unwrap();
    for mode in ["--page-processes", "--one-process"] {
        save("webgl off");
        shows("override", &[mode, "--profile", path, "--webgl"], DRAWN);
        shows("saved", &[mode, "--profile", path], "no context");
        save("webgl on");
        shows(
            "off",
            &[mode, "--profile", path, "--no-webgl"],
            "no context",
        );
        shows("on", &[mode, "--profile", path], DRAWN);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
