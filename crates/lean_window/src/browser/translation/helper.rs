//! Single-use pipe. Neither the source text nor its translation is an argument or file.
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

fn program() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let contents = exe.parent()?.parent()?;
        if !contents.ends_with("Contents") {
            return None;
        }
        let path = contents.join("Helpers/leanium-translate");
        path.is_file().then_some(path)
    })
    .as_ref()
}

pub(super) fn available() -> bool {
    program().is_some()
}

pub(super) const PACKS: &str =
    "Language pack missing. Download both in System Settings → Language & Region.";
const FAILED: &str = "On-device translation failed";
fn decode(code: Option<i32>, data: Vec<u8>, count: usize) -> Result<Vec<String>, &'static str> {
    match code {
        Some(0) => {}
        Some(10) => return Err("Translation needs macOS 26 or later"),
        Some(12) => return Err("Could not recognize the language"),
        Some(13) => return Err(PACKS),
        Some(14) => return Err("Mac cannot translate this language pair"),
        _ => return Err(FAILED),
    }
    let text = String::from_utf8(data).map_err(|_| FAILED)?;
    let words: Vec<_> = text
        .split('\0')
        .take(count + 1)
        .map(str::to_owned)
        .collect();
    if words.len() != count || words.iter().any(|w| w.trim().is_empty() || w.len() > 32768) {
        return Err(FAILED);
    }
    Ok(words)
}

pub(super) fn run(from: &str, to: &str, words: &[&str]) -> Result<Vec<String>, &'static str> {
    let mut input = vec![from, to];
    input.extend_from_slice(words);
    if words.is_empty() || words.len() > 64 || input.iter().any(|w| w.contains('\0')) {
        return Err(FAILED);
    }
    let input = input.join("\0");
    if input.len() > 65536 {
        return Err("Select less text");
    }
    let mut child = Command::new(program().ok_or(FAILED)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAILED)?;
    let (code, data) = exchange(&mut child, input, Duration::from_secs(45))?;
    decode(code, data, if to.is_empty() { 1 } else { words.len() })
}

fn exchange(
    child: &mut Child,
    input: String,
    limit: Duration,
) -> Result<(Option<i32>, Vec<u8>), &'static str> {
    let end = Instant::now() + limit;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let (send, receive) = std::sync::mpsc::channel();
    // Keep ownership of the child here even while either pipe is blocked.
    let io = std::thread::Builder::new()
        .name("translation pipes".into())
        .spawn(lean_sys::same_job(move || {
            let mut data = Vec::new();
            if let (Some(mut write), Some(read)) = (stdin, stdout) {
                let wrote = write.write_all(input.as_bytes());
                drop(write);
                if wrote.is_ok()
                    && read.take(262145).read_to_end(&mut data).is_ok()
                    && data.len() <= 262144
                {
                    let _ = send.send(data);
                }
            }
        }));
    if io.is_ok() {
        if let Ok(data) = receive.recv_timeout(end.saturating_duration_since(Instant::now())) {
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => return Ok((status.code(), data)),
                    Ok(None) if Instant::now() < end => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    _ => break,
                }
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(FAILED)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(unix)]
    fn stalled_translation_is_killed_and_reaped() {
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let start = Instant::now();
        assert!(exchange(&mut child, "a".repeat(65536), Duration::from_millis(100)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!child.try_wait().unwrap().unwrap().success());
    }

    #[test]
    fn translation_pipe_checks_the_whole_batch() {
        assert_eq!(
            decode(Some(0), b"one\0two\nlines".to_vec(), 2).unwrap(),
            ["one", "two\nlines"]
        );
        assert!(decode(Some(0), b"one".to_vec(), 2).is_err());
        assert!(decode(Some(13), vec![], 1)
            .unwrap_err()
            .contains("Download"));
    }
}
