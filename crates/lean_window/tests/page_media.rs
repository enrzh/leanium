//! Films in a page in a process of its own (`--page-processes`), from a server
//! on this machine that sends parts of files. The decoders are started by the
//! browser. Needs `leanium-page` and `leanium-decode` next to `leanium-driver`.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

const FILM: &str = "<title>waits</title><video id=v src=/red.mp4 muted></video><script>
    v.onended = () => document.body.append('ended ' + v.videoWidth + 'x' + v.videoHeight);
    v.onerror = () => document.body.append('error ' + v.error.message);
    v.play().catch(e => document.title = e.name)</script>";

/// Script gives the film to the player in one piece.
const FED: &str = "<title>waits</title><video id=v></video><script>
    const ms = new MediaSource();
    v.src = URL.createObjectURL(ms);
    v.onerror = () => document.body.append('error ' + v.error.message);
    v.onended = () => document.body.append('ended ' + v.videoWidth + 'x' + v.videoHeight);
    ms.onsourceopen = async () => {
        const b = ms.addSourceBuffer('video/mp4; codecs=\"avc1.4d400a,mp4a.40.2\"');
        b.appendBuffer(await (await fetch('/both-frag.mp4')).arrayBuffer());
        b.onupdateend = () => { b.onupdateend = null; ms.endOfStream(); v.muted = true; v.play() };
    }</script>";

/// More pictures than one decoder gets.
const PICTURES: &str = "<title>waits</title><script>
    let seen = 0;
    const next = () => {
        const i = new Image();
        i.onload = () => { seen += i.naturalWidth === 33 && i.naturalHeight === 17; seen < 24 ? next() : document.body.append('seen ' + seen) };
        i.onerror = () => document.body.append('error');
        i.src = '/red-blue.avif?' + seen;
        document.body.append(i);
    };
    onload = next</script>";

/// The user works the controls: the page itself never does anything. The film has
/// no end, and the button is at the left, the line from 44 to 192, the volume from 236
/// to 292.
const CONTROLS: &str = "<title>waits</title><style>body { margin: 0 }</style>
    <video id=v controls loop src=/red.mp4 style='position:absolute;left:0;top:0;width:300px;height:150px'></video>
    <div id=d style='position:absolute;top:200px'></div><script>
    const say = (what) => d.append(what + '; ');
    v.onerror = () => say('error ' + v.error.message);
    v.onplaying = () => say('did play');
    v.onpause = () => say('did pause');
    v.onseeked = () => { if (v.paused) say('did seek ' + (v.currentTime > 0)) };
    v.onvolumechange = () => say('volume ' + v.volume)</script>";

/// Returns the address, and the ranges that were asked for.
fn serve(page: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let ranges = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            let lines: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
            let path = lines.first().and_then(|l| l.split(' ').nth(1)).unwrap_or("/");
            let (kind, body): (_, &[u8]) = match path {
                p if p.starts_with("/red-blue.avif") => ("image/avif", include_bytes!("../../lean_paint/tests/data/red-blue.avif")),
                "/red.mp4" => ("video/mp4", include_bytes!("../../lean_shell/tests/data/red.mp4")),
                "/both-frag.mp4" => ("video/mp4", include_bytes!("../../lean_shell/tests/data/both-frag.mp4")),
                _ => ("text/html", page.as_bytes()),
            };
            let range = lines.iter().find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_owned));
            let part = range.as_deref().and_then(|r| r.split_once('-')).and_then(|(from, to)| {
                let (from, to) = (from.parse::<usize>().ok()?, to.parse::<usize>().ok()?);
                Some((from, to.min(body.len() - 1)))
            });
            ranges.lock().unwrap().extend(range.clone());
            let (status, extra, body) = match part {
                Some((from, to)) => ("206 X", format!("content-range: bytes {from}-{to}/{}\r\n", body.len()), &body[from..=to]),
                None => ("200 OK", String::new(), body),
            };
            let head = format!("HTTP/1.1 {status}\r\ncontent-type: {kind}\r\nconnection: close\r\n{extra}");
            let _ = write!(stream, "{head}content-length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    (url, asked)
}

fn shows(name: &str, page: &'static str, text: &str) {
    does(name, page, &format!("wait-for {text}"));
}

/// Opens the page and does what the lines say.
fn does(name: &str, page: &'static str, lines: &str) {
    let file = std::env::temp_dir().join(format!("lean_window-page-media-{name}-{}.txt", std::process::id()));
    for mode in ["--page-processes", "--one-process"] {
        let (url, asked) = serve(page);
        std::fs::write(&file, format!("open {url}\nwait-loaded\n{lines}\nquit\n")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-driver"))
            .args(["--offscreen", mode, "--local-only", "--size", "640x480", "--script"])
            .arg(&file)
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{mode} {:?}: {errors}", out.status);
        assert!(!errors.contains("leanium-page:") && !errors.contains("is given up") && !errors.contains("not heard"), "{mode} {errors}");
        if page == FILM {
            let ranges = asked.lock().unwrap();
            assert!(ranges.iter().any(|r| r.starts_with("0-")), "{mode} {ranges:?}");
        }
    }
    let _ = std::fs::remove_file(&file);
}

#[test]
fn a_film_plays_in_a_page_process() {
    shows("film", FILM, "ended 64x32");
}

#[test]
fn the_controls_of_a_film_work_in_a_page_process() {
    // Points are those of the window: the page begins 74 px below its top.
    let steps = [(18, "did play"), (18, "did pause"), (114, "did seek true"), (264, "volume 0.5")];
    let lines: Vec<String> = steps.iter().map(|(x, text)| format!("click {x} 206\nwait-for {text}\nwait 200")).collect();
    does("controls", CONTROLS, &lines.join("\n"));
}

#[test]
fn a_source_is_fed_in_a_page_process() {
    shows("fed", FED, "ended 64x32");
}

#[test]
fn many_pictures_are_decoded_for_a_page_process() {
    shows("pictures", PICTURES, "seen 24");
}
