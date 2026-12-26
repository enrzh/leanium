//! The clipboard, through the tools that macOS ships. Elsewhere it is only
//! shared inside the process; a system clipboard there needs a dependency.

#[cfg(target_os = "macos")]
mod imp {
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn write(text: &str) {
        let child = Command::new("/usr/bin/pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(Stdio::piped())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut pipe) = child.stdin.take() {
                let _ = pipe.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }

    pub fn read() -> String {
        let out = Command::new("/usr/bin/pbpaste")
            .env("LC_CTYPE", "UTF-8")
            .output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::Mutex;
    static TEXT: Mutex<String> = Mutex::new(String::new());

    pub fn write(text: &str) {
        *TEXT.lock().unwrap_or_else(|e| e.into_inner()) = text.to_owned();
    }

    pub fn read() -> String {
        TEXT.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Puts text on the clipboard; an empty selection leaves it alone.
pub fn write(text: &str) {
    if !text.is_empty() {
        imp::write(text);
    }
}

/// Leaves nothing on it.
pub fn clear() {
    imp::write("");
}

/// The text on the clipboard.
pub fn read() -> String {
    imp::read()
}
