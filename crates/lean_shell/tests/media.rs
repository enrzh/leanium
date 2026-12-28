//! `<audio>`, `<video>` and `new Audio()` against a server on 127.0.0.1. No sound is
//! made: a clock stands in for the output.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use lean_dom::atoms;
use lean_shell::{LoadOptions, PageLoader};

/// A fifth of a second of silence.
fn wav() -> Vec<u8> {
    let data = 3200u32;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(8000u32.to_le_bytes());
    out.extend(16000u32.to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.resize(out.len() + data as usize, 0);
    out
}

/// Serves `html` as `/` and the sound as `/beep.wav`. Returns what the page has
/// written into `#log` and how often the sound was asked for.
fn run(html: &'static str) -> (String, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/",
        listener.local_addr().unwrap().port()
    );
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut head = [0; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let sound = head[..n].starts_with(b"GET /beep.wav ");
            let film = head[..n].starts_with(b"GET /red.mp4 ");
            let pieces = head[..n].starts_with(b"GET /both-frag.mp4 ");
            let webm = head[..n].starts_with(b"GET /red.webm ");
            let old = head[..n].starts_with(b"GET /red-vp8.webm ");
            let ogg = head[..n].starts_with(b"GET /tone.ogg ");
            // The names of files only.
            let list = std::str::from_utf8(&head[..n])
                .ok()
                .and_then(|h| h.strip_prefix("GET /hls/")?.split(' ').next())
                .filter(|name| !name.contains('/'))
                .and_then(|name| std::fs::read(format!("{}/tests/data/hls/{name}", env!("CARGO_MANIFEST_DIR"))).ok());
            let is_list = list.is_some();
            let (kind, body) = if let Some(body) = list {
                ("application/octet-stream", body)
            } else if old {
                ("video/webm", include_bytes!("data/red-vp8.webm").to_vec())
            } else if ogg {
                ("audio/ogg", include_bytes!("data/tone-opus.ogg").to_vec())
            } else if webm {
                count.fetch_add(1, Ordering::SeqCst);
                ("video/webm", include_bytes!("data/red.webm").to_vec())
            } else if pieces {
                ("video/mp4", include_bytes!("data/both-frag.mp4").to_vec())
            } else if film {
                count.fetch_add(1, Ordering::SeqCst);
                ("video/mp4", include_bytes!("data/red.mp4").to_vec())
            } else if sound {
                count.fetch_add(1, Ordering::SeqCst);
                ("audio/wav", wav())
            } else {
                ("text/html", html.as_bytes().to_vec())
            };
            // The film comes in ranges, the rest in one piece.
            let head = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
            let range = head
                .split_once("\nrange: bytes=")
                .filter(|_| film || webm || old || ogg || is_list)
                .and_then(|(_, rest)| rest.lines().next()?.trim().split_once('-'))
                .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)));
            let (status, extra, part) = match range {
                Some((from, to)) if from < body.len() => {
                    let to = to.min(body.len() - 1);
                    let of = format!("Content-Range: bytes {from}-{to}/{}\r\n", body.len());
                    ("206 Partial Content", of, &body[from..=to])
                }
                _ => ("200 OK", String::new(), &body[..]),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                part.len()
            );
            let _ = stream.write_all(part);
        }
    });
    let page = PageLoader::new()
        .load(&url, &LoadOptions::default())
        .unwrap();
    let doc = &page.document;
    let log = doc
        .descendants(doc.root())
        .find(|&n| doc.attr(n, atoms::ID) == Some("log"))
        .unwrap();
    (doc.text_content(log), asked.load(Ordering::SeqCst))
}

#[test]
fn plays_to_the_end_and_needs_a_gesture_to_be_heard() {
    let (log, asked) = run(r#"<!doctype html><p id=log></p><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        new Audio('/beep.wav').play().catch((e) => note(e.name));
        const quiet = new Audio();
        quiet.muted = true;
        quiet.src = '/beep.wav';
        quiet.onloadedmetadata = () => note('length ' + quiet.duration.toFixed(1));
        quiet.onended = () => note('ended ' + quiet.paused);
        quiet.play();
        </script>"#);
    for part in ["NotAllowedError;", "length 0.2;", "ended true;"] {
        assert!(log.contains(part), "{log}");
    }
    assert!(asked >= 1);
}

#[test]
fn media_src_is_obeyed() {
    let (log, asked) = run(r#"<!doctype html>
        <meta http-equiv=content-security-policy content="media-src 'none'"><p id=log></p><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        const a = new Audio('/beep.wav');
        a.muted = true;
        a.play().catch((e) => note(e.name));
        </script>"#);
    assert!(log.contains("NotSupportedError;"), "{log}");
    assert_eq!(asked, 0);
}

#[test]
fn a_muted_film_plays_to_the_end() {
    let (log, asked) = run(
        r#"<!doctype html><p id=log></p><video id=v muted></video><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        const v = document.getElementById('v');
        v.muted = true;
        v.onloadedmetadata = () => note('size ' + v.videoWidth + 'x' + v.videoHeight);
        v.onended = () => note('ended');
        v.src = '/red.mp4';
        v.play().catch((e) => note(e.name));
        </script>"#,
    );
    for part in ["size 64x32;", "ended;"] {
        assert!(log.contains(part), "{log}");
    }
    assert!(asked >= 1);
}

#[test]
fn a_media_source_is_fed_plays_and_seeks() {
    let (log, _) = run(
        r#"<!doctype html><p id=log></p><video id=v muted></video><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        const v = document.getElementById('v');
        const ms = new MediaSource();
        v.muted = true;
        v.onerror = () => note('error ' + v.error.message);
        v.onloadedmetadata = () => note('size ' + v.videoWidth + 'x' + v.videoHeight);
        v.onseeked = () => note('seeked ' + v.currentTime.toFixed(1));
        let ends = 0;
        v.onended = () => {
          note('ended ' + ++ends);
          if (ends === 1) {
            v.currentTime = 0.5;
            v.play();
          }
        };
        ms.addEventListener('sourceopen', async () => {
          const b = ms.addSourceBuffer('video/mp4; codecs="avc1.4d400a,mp4a.40.2"');
          const all = new Uint8Array(await (await fetch('/both-frag.mp4')).arrayBuffer());
          for (let at = 0; at < all.length; at += 2000) {
            b.appendBuffer(all.subarray(at, at + 2000));
            await new Promise((yes) => b.addEventListener('updateend', yes, { once: true }));
          }
          ms.endOfStream();
          note('length ' + ms.duration.toFixed(2) + ' ' + v.buffered.length);
        }, { once: true });
        v.src = URL.createObjectURL(ms);
        v.play().catch((e) => note(e.name));
        </script>"#,
    );
    let wanted = [
        "size 64x32;",
        "length 0.88 1;",
        "ended 1;",
        "seeked 0.5;",
        "ended 2;",
    ];
    for part in wanted {
        assert!(log.contains(part), "{part} is not in {log}");
    }
    assert!(!log.contains("rror"), "{log}");
}

#[test]
fn media_src_is_obeyed_by_a_media_source() {
    let (log, _) = run(r#"<!doctype html>
        <meta http-equiv=content-security-policy content="media-src 'none'"><p id=log></p><video id=v></video><script>
        const v = document.getElementById('v');
        v.onerror = () => { document.getElementById('log').textContent += 'error ' + v.error.code };
        v.src = URL.createObjectURL(new MediaSource());
        </script>"#);
    assert_eq!(log, "error 4");
}

/// A machine without hardware for VP9 says so, and plays the sound of the file.
#[test]
fn webm_plays_where_the_machine_can() {
    let (log, asked) = run(
        r#"<!doctype html><p id=log></p><video id=v muted></video><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        const film = document.getElementById('v');
        const can = film.canPlayType('video/webm; codecs="vp9, opus"') === 'probably';
        note('same ' + (MediaSource.isTypeSupported('video/webm; codecs="vp9, opus"') === can));
        note('vp8 ' + MediaSource.isTypeSupported('video/webm; codecs="vp8"'));
        const video = { contentType: 'video/webm; codecs="vp9"', width: 1280, height: 720, bitrate: 1e6, framerate: 30 };
        navigator.mediaCapabilities.decodingInfo({ type: 'media-source', video }).then((i) => note('info ' + (i.supported === can)));
        const v = can ? film : new Audio();
        v.muted = true;
        v.onloadedmetadata = () => note('size ' + (can ? v.videoWidth + 'x' + v.videoHeight : '128x64'));
        v.onseeked = () => note('at ' + v.currentTime.toFixed(1));
        let once = true;
        v.onended = () => {
          note('ended');
          if (once) v.currentTime = 0.5;
          once = false;
        };
        v.src = '/red.webm';
        v.play().catch((e) => note(e.name));
        </script>"#,
    );
    for part in [
        "same true;",
        "vp8 true;",
        "info true;",
        "size 128x64;",
        "ended;",
    ] {
        assert!(log.contains(part), "{log}");
    }
    assert!(asked >= 1);
}

/// VP8 with Opus in WebM, and Opus in Ogg, on every machine.
#[test]
fn old_films_and_ogg() {
    let (log, _) = run(
        r#"<!doctype html><p id=log></p><video id=v muted></video><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        const v = document.getElementById('v'), a = new Audio();
        note('can ' + v.canPlayType('video/webm; codecs="vp8, opus"') + ' ' + a.canPlayType('audio/ogg; codecs=opus'));
        v.onloadedmetadata = () => note('film ' + v.videoWidth + 'x' + v.videoHeight);
        v.onerror = () => note('film ' + v.error.message);
        v.onended = () => {
          const c = document.createElement('canvas').getContext('2d');
          c.drawImage(v, 0, 0);
          const [r, g, b] = c.getImageData(8, 8, 1, 1).data;
          note('red ' + (r > 200 && g < 60 && b < 60));
        };
        v.src = '/red-vp8.webm';
        v.play();
        a.muted = true;
        a.onloadedmetadata = () => { note('sound ' + a.duration.toFixed(1)); a.currentTime = 2.7; };
        a.onended = () => note('sound over');
        a.onerror = () => note('sound ' + a.error.message);
        a.src = '/tone.ogg';
        a.play();
        const c = new OfflineAudioContext(1, 100, 48000);
        for (const name of ['/tone.ogg', '/red-vp8.webm'])
          fetch(name).then((r) => r.arrayBuffer()).then((b) => c.decodeAudioData(b))
            .then((b) => note(name + ' ' + b.duration.toFixed(1)), (e) => note(name + ' ' + e.name));
        </script>"#,
    );
    for part in [
        "can probably probably;",
        "film 64x32;",
        "red true;",
        "sound 3.0;",
        "sound over;",
        "/tone.ogg 3.0;",
        "/red-vp8.webm 1.0;",
    ] {
        assert!(log.contains(part), "{part}: {log}");
    }
}

/// Streams of HLS: locked pieces of TS, and pictures and sound apart in MP4.
#[test]
fn streams_in_pieces() {
    let (log, _) = run(
        r#"<!doctype html><p id=log></p><video id=a muted></video><video id=b muted></video><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        note('can ' + document.getElementById('a').canPlayType('application/vnd.apple.mpegurl'));
        for (const [id, list] of [['a', 'ts'], ['b', 'fmp4']]) {
          const v = document.getElementById(id);
          v.onloadedmetadata = () => {
            note(id + ' ' + v.videoWidth + 'x' + v.videoHeight + ' ' + Math.round(v.duration));
            v.currentTime = 5.5;
          };
          // It plays on at once.
          v.onseeked = () => note(id + ' at ' + (v.currentTime >= 5.5 && v.currentTime < 5.9 ? 5.5 : v.currentTime));
          v.onended = () => note(id + ' over');
          v.onerror = () => note(id + ' ' + v.error.message);
          v.src = '/hls/' + list + '.m3u8';
          v.play();
        }
        </script>"#,
    );
    for part in ["can maybe;", "a 160x90 6;", "a at 5.5;", "a over;", "b 160x90 6;", "b at 5.5;", "b over;"] {
        assert!(log.contains(part), "{part}: {log}");
    }
}

/// Web Audio, which computes and decodes, but is not heard here. The sound of a player
/// goes through a context, which nobody lets run before the user has done something.
#[test]
fn web_audio_decodes_and_computes() {
    let (log, asked) = run(r#"<!doctype html><p id=log></p><script>
        const note = (t) => { document.getElementById('log').textContent += t + ';' };
        let left = 3;
        const wait = setInterval(() => { if (left === 0) clearInterval(wait) }, 20);
        const c = new OfflineAudioContext(1, 4410, 44100);
        fetch('/beep.wav').then((r) => r.arrayBuffer()).then((b) => c.decodeAudioData(b)).then((b) => {
            note(b.duration.toFixed(2) + ' ' + b.sampleRate);
            const s = c.createOscillator();
            s.connect(c.destination); s.start();
            return c.startRendering();
        }).then((b) => { note(Math.max(...b.getChannelData(0)).toFixed(2)); left-- }, (e) => { note(e.name); left-- });
        c.decodeAudioData(new ArrayBuffer(100)).catch((e) => { note(e.name); left-- });
        const live = new AudioContext(), player = new Audio('/beep.wav');
        player.muted = true;
        live.createMediaElementSource(player).connect(live.destination);
        try { live.createMediaElementSource(player) } catch (e) { note(e.name) }
        player.onended = () => { note('ended ' + live.state); left-- };
        player.play();
        </script>"#);
    for part in ["0.20 44100;", "1.00;", "EncodingError;", "InvalidStateError;", "ended suspended;"] {
        assert!(log.contains(part), "{part}: {log}");
    }
    assert!(asked >= 1);
}

#[test]
fn worker_media_source_plays_on_the_page() {
    let (log, _) = run(
        r#"<!doctype html><p id=log></p><video id=v muted></video><script>
      const note = t => document.getElementById('log').textContent += t + ';';
      const v = document.getElementById('v');
      const w = new Worker(URL.createObjectURL(new Blob([`
        const ms = new MediaSource();
        ms.onsourceopen = async () => {
          const b = ms.addSourceBuffer('video/mp4; codecs="avc3.4d400a,mp4a.40.2"');
          const bytes = new Uint8Array(await (await fetch('${location.origin}/both-frag.mp4')).arrayBuffer());
          for (let i = 0; i < 3; ++i) {
            b.appendBuffer(bytes.subarray(i * bytes.length / 3, (i + 1) * bytes.length / 3));
            await new Promise(resolve => b.onupdateend = resolve);
          }
          ms.endOfStream();
          postMessage(ms.duration.toFixed(2));
        };
        postMessage(ms.handle, [ms.handle]);
      `], {type:'text/javascript'})));
      w.onmessage = ({data}) => {
        if (typeof data === 'string') return note(data);
        v.srcObject = data;
        v.muted = true;
        v.play().catch(e => note(e.name));
      };
      v.onended = () => note(v.videoWidth + 'x' + v.videoHeight);
      for (const codec of ['avc3.4d400a', 'avc1.6400ff', 'hvc1.1.6.L93.B0']) {
        const contentType = 'video/mp4; codecs=' + codec;
        const video = {contentType, width:1280, height:720, bitrate:1e6, framerate:30};
        const can = MediaSource.isTypeSupported(contentType);
        navigator.mediaCapabilities.decodingInfo({type:'media-source', video}).then(i => {
          if (can === i.supported && can === (v.canPlayType(contentType) === 'probably')) note(codec);
        });
      }
    </script>"#,
    );
    for part in [
        "0.88;",
        "64x32;",
        "avc3.4d400a;",
        "avc1.6400ff;",
        "hvc1.1.6.L93.B0;",
    ] {
        assert!(log.contains(part), "{log}");
    }
}
