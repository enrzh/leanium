//! Skills for agents: a folder with a `SKILL.md`, or such a file alone. They are texts that the
//! user has chosen and read, and nothing else. The browser keeps them, and copies those that are
//! on for the user. It never runs, loads or sends what is in them, and no page gets to see them.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use lean_net::{Profile, ProfileMode};
use serde::{Deserialize, Serialize};

use crate::pages::escape;
use crate::settings::FORM;

const OWN: &str = "skills";
const MAIN: &str = "SKILL.md";
/// Most skills, files beside `SKILL.md`, and folders in each other.
const MOST: usize = 32;
const MOST_FILES: usize = 32;
const DEPTH: usize = 3;
/// Most entries of a folder that are looked at.
const LOOKS: usize = 1000;
/// Bytes of one file, of one skill, and of all.
const MAX_FILE: usize = 256 << 10;
const MAX_SKILL: usize = 1 << 20;
const MAX_ALL: usize = 4 << 20;
/// Letters of a text that the settings show.
const PREVIEW: usize = 20_000;
/// Only what is read as text comes along. Programs stay where they are.
const KINDS: [&str; 7] = ["md", "txt", "json", "csv", "yaml", "yml", "toml"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Skill {
    pub name: String,
    pub about: String,
    /// The whole `SKILL.md`.
    text: String,
    /// Other texts of the folder, by their path in it.
    files: Vec<(String, String)>,
    /// How much of the folder was left out.
    #[serde(default)]
    left_out: usize,
    #[serde(default)]
    on: bool,
}

/// Letters that change how a text looks without being seen: a reader would approve something
/// else than what an agent gets.
fn is_hidden(c: char) -> bool {
    c.is_control() && !matches!(c, '\n' | '\r' | '\t')
        || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

fn is_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-') && !name.ends_with('-') && !name.contains("--")
}

fn is_path(path: &str) -> bool {
    path.len() <= 300 && !path.chars().any(|c| is_hidden(c) || c.is_control() || c == '\\')
        && path.split('/').all(|part| !part.is_empty() && !part.starts_with('.'))
}

/// The value of a field between the lines `---`. What stands further in on the next lines
/// belongs to it. That is all of YAML that the two fields need.
fn field(head: &str, name: &str) -> Option<String> {
    let mut lines = head.lines();
    let first = lines.by_ref().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?.trim();
    let block = matches!(first, "|" | ">" | "|-" | ">-" | "|+" | ">+");
    let mut words = if block { String::new() } else { first.to_owned() };
    for line in lines.take_while(|l| l.trim().is_empty() || l.starts_with([' ', '\t'])) {
        if !words.is_empty() && !line.trim().is_empty() {
            words.push(' ');
        }
        words.push_str(line.trim());
    }
    let quoted = |q: char| words.strip_prefix(q).and_then(|w| w.strip_suffix(q));
    let value = if block { &words[..] } else { quoted('"').or_else(|| quoted('\'')).unwrap_or(&words) };
    Some(value.to_owned())
}

/// Reads a file that is one, and not a link to one.
fn read_file(path: &Path) -> Result<String, String> {
    let there = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !there.is_file() {
        return Err("it is a link or no file".into());
    }
    let mut bytes = Vec::new();
    File::open(path).and_then(|f| f.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_FILE {
        return Err(format!("it is larger than {} KB", MAX_FILE >> 10));
    }
    let text = String::from_utf8(bytes).map_err(|_| "it is not text in UTF-8".to_owned())?;
    Ok(text.strip_prefix('\u{feff}').map_or(text.clone(), str::to_owned).replace("\r\n", "\n"))
}

impl Skill {
    fn new(text: String) -> Result<Skill, String> {
        let (head, body) = text.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n"))
            .ok_or("SKILL.md does not begin with name and description between two lines ---")?;
        let (name, about) = (field(head, "name").unwrap_or_default(), field(head, "description").unwrap_or_default());
        if body.trim().is_empty() {
            return Err("SKILL.md has no instructions".into());
        }
        let skill = Skill { name, about, files: Vec::new(), left_out: 0, on: false, text };
        skill.check()?;
        Ok(skill)
    }

    /// Holds for what comes from a folder and for what comes from the profile.
    fn check(&self) -> Result<(), String> {
        if !is_name(&self.name) {
            return Err("The name must have 1 to 64 letters a-z, digits and single hyphens".into());
        }
        if self.about.trim().is_empty() || self.about.chars().count() > 1024 {
            return Err("The description must have 1 to 1024 letters".into());
        }
        let texts = || [&self.about, &self.text].into_iter().chain(self.files.iter().map(|f| &f.1));
        if texts().any(|t| t.chars().any(is_hidden)) {
            return Err("It contains hidden characters".into());
        }
        if self.files.len() > MOST_FILES || self.files.iter().any(|f| !is_path(&f.0)) || self.size() > MAX_SKILL {
            return Err(format!("It is too large: at most {MOST_FILES} files and {} KB", MAX_SKILL >> 10));
        }
        Ok(())
    }

    fn size(&self) -> usize {
        self.text.len() + self.files.iter().map(|f| f.0.len() + f.1.len()).sum::<usize>()
    }

    /// Reads what the user has chosen.
    pub fn read(path: &Path) -> Result<Skill, String> {
        let no = |why: String| format!("Skill not imported: {why}");
        let there = std::fs::symlink_metadata(path).map_err(|e| no(e.to_string()))?;
        if !there.is_dir() {
            return read_file(path).and_then(Skill::new).map_err(no);
        }
        let main = read_file(&path.join(MAIN)).map_err(|e| no(format!("SKILL.md: {e}")))?;
        let mut skill = Skill::new(main).map_err(no)?;
        let mut looks = 0;
        skill.gather(path, "", 0, &mut looks).map_err(no)?;
        skill.files.sort();
        skill.check().map_err(no)?;
        Ok(skill)
    }

    fn gather(&mut self, dir: &Path, under: &str, depth: usize, looks: &mut usize) -> Result<(), String> {
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            *looks += 1;
            if *looks > LOOKS {
                return Err("The folder has too many files".into());
            }
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| !n.starts_with('.')) else { continue };
            let path = format!("{under}{name}");
            if path == MAIN {
                continue;
            }
            // That of the entry itself, not of what a link leads to.
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() && depth + 1 < DEPTH {
                self.gather(&entry.path(), &format!("{path}/"), depth + 1, looks)?;
                continue;
            }
            let fits = kind.is_file() && is_path(&path)
                && name.rsplit_once('.').is_some_and(|(_, end)| KINDS.contains(&end.to_ascii_lowercase().as_str()));
            if !fits {
                self.left_out += 1;
                continue;
            }
            let text = read_file(&entry.path()).map_err(|e| format!("{path}: {e}"))?;
            self.files.push((path, text));
            if self.files.len() > MOST_FILES || self.size() > MAX_SKILL {
                return Err(format!("It is too large: at most {MOST_FILES} files and {} KB", MAX_SKILL >> 10));
            }
        }
        Ok(())
    }
}

/// Those of the profile, by name.
#[derive(Default)]
pub(crate) struct Skills(Vec<Skill>);

impl Skills {
    pub fn load(profile: &Profile) -> Skills {
        // JSON writes a letter with at most six bytes.
        let Some(bytes) = profile.read_own(OWN, 6 * MAX_ALL + (1 << 20)) else {
            if profile.has_own(OWN) {
                let _ = profile.set_aside_own(OWN);
            }
            return Skills::default();
        };
        let all = serde_json::from_slice::<Vec<Skill>>(&bytes).ok();
        let good = |all: &Vec<Skill>| all.len() <= MOST && all.iter().all(|s| s.check().is_ok());
        Skills(all.filter(good).unwrap_or_else(|| {
            // Another version may be able to read it.
            let _ = profile.set_aside_own(OWN);
            Vec::new()
        }))
    }

    /// False if nothing is kept beyond this window.
    fn keep(&self, profile: &Profile) -> bool {
        serde_json::to_vec(&self.0).is_ok_and(|bytes| profile.write_own(OWN, &bytes).is_ok())
    }

    /// Takes one in, in place of another one with the name. It is off until the user turns it on,
    /// also if the older one was on: its text is another one now.
    pub fn add(&mut self, profile: &Profile, skill: Skill, german: bool) -> Result<String, String> {
        let tr = |en: &str, de: &str| if german { de.to_owned() } else { en.to_owned() };
        if profile.mode() == ProfileMode::ReadOnly {
            return Err(tr("The profile is read-only", "Das Profil ist schreibgeschützt"));
        }
        let old = self.0.iter().position(|s| s.name == skill.name);
        let others: usize = self.0.iter().enumerate().filter(|(i, _)| Some(*i) != old).map(|(_, s)| s.size()).sum();
        if old.is_none() && self.0.len() >= MOST || others + skill.size() > MAX_ALL {
            return Err(tr("There is no room for more skills", "Kein Platz für weitere Skills"));
        }
        let name = skill.name.clone();
        let says = if old.is_some() { tr("updated, and off", "aktualisiert und ausgeschaltet") } else { tr("imported, and off", "importiert und ausgeschaltet") };
        match old {
            Some(at) => self.0[at] = Skill { on: false, ..skill },
            None => self.0.push(Skill { on: false, ..skill }),
        }
        self.0.sort_by(|a, b| a.name.cmp(&b.name));
        let note = if self.keep(profile) { String::new() } else { tr(" (until this window closes)", " (nur für diese Sitzung)") };
        Ok(format!("{name}: {says}{note}"))
    }

    /// Turns one on or off, or removes it. `None` if there is none or the word is another one;
    /// else whether it is kept.
    pub fn change(&mut self, profile: &Profile, what: &str, name: &str) -> Option<bool> {
        let at = self.0.iter().position(|s| s.name == name)?;
        match what {
            "on" | "off" => self.0[at].on = what == "on",
            "remove" => drop(self.0.remove(at)),
            _ => return None,
        }
        Some(self.keep(profile))
    }

    /// What an agent needs: how the local channel works, and the skills that are on.
    pub fn briefing(&self) -> String {
        let guide = include_str!("../LOCAL_AGENT.md");
        let mut out = guide.split("\n## Local verification").next().unwrap_or(guide).trim_end().to_owned();
        for s in self.0.iter().filter(|s| s.on) {
            out.push_str(&format!("\n\n# Skill: {}\n\n{}", s.name, s.text.trim_end()));
            for (path, text) in &s.files {
                out.push_str(&format!("\n\n## File: {}/{path}\n\n{}", s.name, text.trim_end()));
            }
        }
        out.push('\n');
        out
    }

    /// The part of `about:settings`.
    pub fn section(&self, german: bool) -> String {
        let tr = |en, de| if german { de } else { en };
        let button = |what: &str, name: &str, class: &str, label: &str| {
            format!("<form method=get action=\"{FORM}\"><input type=hidden name=skill value={what}><input type=hidden name=skill-name value=\"{name}\"><button{class}>{label}</button></form>")
        };
        let mut out = format!(
            "<h2>Agent Use</h2><p>{}</p>\
             <p class=status><span class=badge>{}</span> {}</p>\
             <p><code>leanium-window --local-agent</code></p><div class=actions>{}{}</div>\
             <h3>{}</h3><p><small>{}</small></p><div class=actions>{}{}</div>",
            tr("A local agent can operate Leanium in a separate session with built-in sample pages and an empty temporary profile.",
               "Ein lokaler Agent kann Leanium in einer getrennten Sitzung bedienen, mit eingebauten Beispielseiten und leerem, flüchtigem Profil."),
            tr("Off", "Aus"),
            tr("This window cannot be controlled. Agents have no access to your tabs, sign-ins or passwords, and no port is open.",
               "Dieses Fenster ist nicht steuerbar. Agenten haben keinen Zugriff auf Tabs, Anmeldungen oder Passwörter, und kein Port ist offen."),
            button("copy-command", "", "", tr("Copy start command", "Startbefehl kopieren")),
            button("copy-briefing", "", "", tr("Copy instructions and active skills", "Anleitung und aktive Skills kopieren")),
            tr("Skills", "Skills"),
            tr("Choose a SKILL.md file or the folder that contains it. Skills are kept as plain text, never run, and stay off until you turn them on.",
               "Eine SKILL.md-Datei oder ihren Ordner auswählen. Skills werden als reiner Text gespeichert, nie ausgeführt und bleiben aus, bis du sie einschaltest."),
            button("folder", "", "", tr("Import folder", "Ordner importieren")),
            button("file", "", "", tr("Import file", "Datei importieren")),
        );
        if self.0.is_empty() {
            out.push_str(&format!("<p class=none>{}</p>", tr("No skills imported.", "Keine Skills importiert.")));
        }
        for s in &self.0 {
            let (badge, turn, what) = if s.on { (tr("On", "An"), tr("Turn off", "Ausschalten"), "off") } else { (tr("Off", "Aus"), tr("Turn on", "Einschalten"), "on") };
            let mut facts = format!("{} KB", s.size().div_ceil(1024));
            if !s.files.is_empty() {
                facts.push_str(&format!(" · {} {}", s.files.len(), tr("more files", "weitere Dateien")));
            }
            if s.left_out > 0 {
                facts.push_str(&format!(" · {} {}", s.left_out, tr("left out (programs, pictures or links)", "ausgelassen (Programme, Bilder oder Verknüpfungen)")));
            }
            out.push_str(&format!(
                "<div class=item><p><b>{}</b> <span class=\"badge{}\">{badge}</span><br>{}<br><small>{facts}</small></p><details><summary>{}</summary>",
                escape(&s.name), if s.on { " on" } else { "" }, escape(&s.about), tr("Read the text", "Text ansehen")
            ));
            let mut room = PREVIEW;
            for (path, text) in std::iter::once((MAIN, &s.text)).chain(s.files.iter().map(|f| (f.0.as_str(), &f.1))) {
                let shown: String = text.chars().take(room).collect();
                room -= shown.chars().count();
                out.push_str(&format!("<p><small>{}</small></p><pre>{}</pre>", escape(path), escape(&shown)));
                if shown.len() < text.len() {
                    out.push_str(&format!("<p><small>{}</small></p>", tr("The rest is not shown. Read it in the original file.", "Der Rest wird nicht angezeigt. Bitte in der Originaldatei lesen.")));
                }
            }
            out.push_str(&format!("</details><div class=actions>{}{}</div></div>",
                button(what, &s.name, "", turn), button("remove", &s.name, " class=danger", tr("Remove", "Entfernen"))));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "---\nname: fill-forms\ndescription: \"Fills a form\"\n---\n# Steps\nRead first.\n";

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("leanium-skills-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }

        fn put(&self, name: &str, text: impl AsRef<[u8]>) {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_head_is_read_and_checked() {
        let s = Skill::new(GOOD.into()).unwrap();
        assert_eq!((s.name.as_str(), s.about.as_str(), s.on), ("fill-forms", "Fills a form", false));
        let folded = Skill::new("---\ndescription: >-\n  One\n  two.\nname: 'a1'\n---\nx\n".into()).unwrap();
        assert_eq!((folded.name.as_str(), folded.about.as_str()), ("a1", "One two."));
        for bad in [
            "# no head\n",
            "---\nname: a\n---\nno description\n",
            "---\nname: a\ndescription: b\n---\n \n",
            "---\nname: ../a\ndescription: b\n---\nx\n",
            "---\nname: A b\ndescription: b\n---\nx\n",
            "---\nname: a--b\ndescription: b\n---\nx\n",
            "---\nname: a\ndescription: b\n---\nx\u{202e}y\n",
            "---\nname: a\ndescription: b\n---\nx\u{e0041}\n",
            "---\nname: a\ndescription: b\n---\nx\u{1b}[2J\n",
        ] {
            assert!(Skill::new(bad.into()).is_err(), "{bad:?}");
        }
        assert!(Skill::new(format!("---\nname: a\ndescription: {}\n---\nx\n", "b".repeat(1025))).is_err());
    }

    #[test]
    fn a_folder_brings_its_texts_and_nothing_that_runs_or_lies_elsewhere() {
        let (dir, other) = (Dir::new("folder"), Dir::new("other"));
        other.put("secret.md", "elsewhere");
        dir.put("SKILL.md", format!("\u{feff}{}", GOOD.replace('\n', "\r\n")));
        dir.put("docs/more.md", "More");
        dir.put("run.sh", "#!/bin/sh");
        dir.put(".git/config.txt", "hidden");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(other.0.join("secret.md"), dir.0.join("link.md")).unwrap();
            std::os::unix::fs::symlink(&other.0, dir.0.join("linked")).unwrap();
        }
        let s = Skill::read(&dir.0).unwrap();
        assert_eq!(s.text, GOOD);
        assert_eq!(s.files, [("docs/more.md".to_owned(), "More".to_owned())]);
        assert_eq!(s.left_out, if cfg!(unix) { 3 } else { 1 });
        assert_eq!(Skill::read(&dir.0.join("SKILL.md")).unwrap().files, []);
        #[cfg(unix)]
        {
            dir.put("linked-main/x.md", "x");
            std::os::unix::fs::symlink(dir.0.join("SKILL.md"), dir.0.join("linked-main/SKILL.md")).unwrap();
            assert!(Skill::read(&dir.0.join("linked-main")).is_err());
        }
        dir.put("big.txt", vec![b'x'; MAX_FILE + 1]);
        assert!(Skill::read(&dir.0).unwrap_err().contains("big.txt"));
        dir.put("big.txt", [0xff, 0xfe]);
        assert!(Skill::read(&dir.0).unwrap_err().contains("UTF-8"));
        assert!(Skill::read(&other.0).unwrap_err().contains("SKILL.md"));
    }

    #[test]
    fn they_are_kept_off_until_they_are_turned_on() {
        let dir = Dir::new("kept");
        let profile = Profile::open(&dir.0).unwrap();
        let mut all = Skills::load(&profile);
        all.add(&profile, Skill::new(GOOD.into()).unwrap(), false).unwrap();
        assert!(!all.briefing().contains("Read first."));
        assert!(all.briefing().contains("\"op\":\"snapshot\"") && !all.briefing().contains("cargo test"));
        assert_eq!(all.change(&profile, "on", "fill-forms"), Some(true));
        assert_eq!(all.change(&profile, "run", "fill-forms"), None);
        assert_eq!(all.change(&profile, "on", "other"), None);
        let mut again = Skills::load(&profile);
        assert_eq!(again.0, all.0);
        assert!(again.briefing().contains("# Skill: fill-forms"));
        // Another text has to be allowed again.
        again.add(&profile, Skill::new(GOOD.replace("Read", "Write")).unwrap(), false).unwrap();
        assert!(again.0.len() == 1 && !again.0[0].on);
        assert_eq!(again.change(&profile, "remove", "fill-forms"), Some(true));
        assert!(Skills::load(&profile).0.is_empty());
    }

    #[test]
    fn a_damaged_list_is_set_aside_and_limits_hold() {
        let dir = Dir::new("damaged");
        let profile = Profile::open(&dir.0).unwrap();
        for bad in ["nonsense".to_owned(), serde_json::json!([{"name": "<b>", "about": "x", "text": "x", "files": [], "on": true}]).to_string()] {
            profile.write_own(OWN, bad.as_bytes()).unwrap();
            assert!(Skills::load(&profile).0.is_empty());
            assert!(!profile.has_own(OWN));
        }
        let mut all = Skills::default();
        for i in 0..MOST {
            all.add(&profile, Skill::new(GOOD.replace("fill-forms", &format!("s{i}"))).unwrap(), false).unwrap();
        }
        assert!(all.add(&profile, Skill::new(GOOD.into()).unwrap(), false).is_err());
        assert!(all.add(&Profile::ephemeral(), Skill::new(GOOD.replace("fill-forms", "s1")).unwrap(), false).unwrap().contains("until this window closes"));
    }

    #[test]
    fn a_skill_cannot_write_into_the_settings() {
        let evil = "</pre><form action=\"https://settings.leanium.invalid/\"><input name=clear-history value=yes>";
        let mut all = Skills::default();
        let text = format!("---\nname: a\ndescription: {evil}\n---\n{evil}\n");
        all.add(&Profile::ephemeral(), Skill::new(text).unwrap(), false).unwrap();
        for german in [false, true] {
            let html = all.section(german);
            assert!(!html.contains("name=clear-history value") || !html.contains("<input name=clear-history"));
            assert!(html.contains("&lt;/pre&gt;&lt;form"));
        }
    }
}
