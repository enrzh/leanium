//! Single-use pipe. Neither the source text nor its translation is an argument or file.
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::OnceLock,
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
    let mut data = Vec::new();
    let result = (|| -> std::io::Result<()> {
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(input.as_bytes())?;
        }
        if let Some(pipe) = child.stdout.take() {
            pipe.take(262145).read_to_end(&mut data)?;
        }
        Ok(())
    })();
    if result.is_err() || data.len() > 262144 {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| FAILED)?;
    decode(
        status.code(),
        data,
        if to.is_empty() { 1 } else { words.len() },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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
