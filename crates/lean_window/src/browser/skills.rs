//! The part of `about:settings` about agents: only the user imports skills, turns them on and
//! copies them. Nothing here lets anybody control this window.

use std::time::Instant;

use lean_shell::session::Navigation;

use super::files::Wanted;
use super::{Browser, Kind};
use crate::clipboard;
use crate::skills::Skill;

/// The program beside this one, in quotes for a shell.
fn command() -> String {
    let own = std::env::current_exe().ok().and_then(|p| p.to_str().map(str::to_owned));
    let own = own.unwrap_or_else(|| "leanium-window".into());
    format!("'{}' --local-agent", own.replace('\'', "'\\''"))
}

impl Browser {
    /// Takes a form of `about:settings`. False if it is about something else.
    pub(super) fn change_skills(&mut self, index: usize, pairs: &[(String, String)], now: Instant) -> bool {
        let of = |name: &str| pairs.iter().find(|p| p.0 == name).map(|p| p.1.as_str()).unwrap_or_default();
        let (what, name) = (of("skill"), of("skill-name"));
        if what.is_empty() {
            return false;
        }
        if self.is_private() {
            return true;
        }
        let german = self.home_store().german;
        match what {
            "file" => self.choose_file(Wanted::Skill),
            "folder" => self.choose_file(Wanted::SkillFolder),
            "copy-command" | "copy-briefing" => {
                let text = if what == "copy-command" { command() } else { self.home_store().skills.briefing() };
                clipboard::write(&text);
                self.tell(if german { "In die Zwischenablage kopiert" } else { "Copied to the clipboard" }.into());
            }
            _ => {
                let kept = self.home_store().skills.change(self.home_profile(), what, name);
                match kept {
                    Some(kept) => self.setting_notice(kept),
                    None => self.tell(if german { "Diesen Skill gibt es nicht" } else { "There is no such skill" }.into()),
                }
                self.load(index, Navigation::to("about:settings"), Kind::Replace, now);
            }
        }
        true
    }

    /// The user has chosen one, and it is good.
    pub(super) fn add_skill(&mut self, skill: Skill, now: Instant) {
        if self.is_private() {
            return;
        }
        let says = {
            let mut store = self.home_store();
            let german = store.german;
            store.skills.add(self.home_profile(), skill, german)
        };
        self.tell(says.unwrap_or_else(|why| why));
        if self.shown().is_some_and(|s| s.info.url == "about:settings") {
            self.load(self.active, Navigation::to("about:settings"), Kind::Replace, now);
        }
    }
}

#[test]
fn the_command_survives_a_shell() {
    let c = command();
    assert!(c.starts_with('\'') && c.ends_with("' --local-agent"));
}
