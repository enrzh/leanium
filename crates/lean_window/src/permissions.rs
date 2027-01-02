//! What the user has allowed or blocked for each site: by origin, kept in the profile, if
//! that keeps anything.

use lean_net::Profile;
use lean_shell::security::Permission;
use lean_style::Url;

use crate::pages::escape;
use crate::settings::FORM;

const HEAD: &str = "leanium-permissions 1";
const FILE: &str = "permissions";
/// Answers that are kept. The one that was given longest ago goes first.
const MAX_ANSWERS: usize = 1000;
/// Longest origin: a name of the DNS with a scheme and a port.
const MAX_ORIGIN: usize = 270;
const MAX_FILE: usize = (MAX_ANSWERS + 1) * (MAX_ORIGIN + 48);

/// The field of `about:settings` that takes an answer back.
pub(crate) const FORGET: &str = "forget-permission";

/// What the user is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Clipboard,
    Notifications,
    Place,
    Camera,
    Microphone,
    /// One question; the answer is kept for each of them.
    CameraAndMicrophone,
    /// To change a file or a folder that he has chosen. The answer is not kept.
    Files,
    /// More rights for an extension, which has a page there. The extension keeps the answer.
    Extension,
}

impl Kind {
    /// Those whose answers are kept.
    pub(crate) const ALL: [Kind; 5] = [
        Kind::Clipboard,
        Kind::Notifications,
        Kind::Place,
        Kind::Camera,
        Kind::Microphone,
    ];

    pub(crate) fn title(self, german: bool) -> &'static str {
        match (self, german) {
            (Kind::Clipboard, true) => "Zwischenablage",
            (Kind::Notifications, true) => "Benachrichtigungen",
            (Kind::Place, true) => "Standort",
            (Kind::Camera, true) => "Kamera",
            (Kind::Microphone, true) => "Mikrofon",
            (Kind::Clipboard, false) => "Clipboard",
            (Kind::Notifications, false) => "Notifications",
            (Kind::Place, false) => "Location",
            (Kind::Camera, false) => "Camera",
            (Kind::Microphone, false) => "Microphone",
            _ => self.name(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Clipboard => "clipboard",
            Kind::Notifications => "notifications",
            Kind::Place => "location",
            Kind::Camera => "camera",
            Kind::Microphone => "microphone",
            Kind::CameraAndMicrophone => "camera and microphone",
            Kind::Files => "files",
            Kind::Extension => "extension",
        }
    }

    fn named(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == name)
    }

    /// What a page wants, after its origin.
    pub fn wants(self) -> &'static str {
        match self {
            Kind::Clipboard => " wants to read the clipboard",
            Kind::Notifications => " wants to show notifications",
            Kind::Place => " wants to know where you are",
            Kind::Camera => " wants to use your camera",
            Kind::Microphone => " wants to use your microphone",
            Kind::CameraAndMicrophone => " wants to use your camera and microphone",
            Kind::Files => " wants to change",
            Kind::Extension => " wants more rights",
        }
    }

    /// The same where there is little room.
    pub fn short(self) -> &'static str {
        match self {
            Kind::Clipboard => ": read clipboard?",
            Kind::Notifications => ": notifications?",
            Kind::Place => ": your location?",
            Kind::Camera => ": camera?",
            Kind::Microphone => ": microphone?",
            Kind::CameraAndMicrophone => ": camera and microphone?",
            Kind::Files => ": change file?",
            Kind::Extension => ": more rights?",
        }
    }
}

/// What a page wants with this file or folder, after its origin. For a folder the user has to
/// know that it is about all that is inside, too.
pub(crate) fn wants_to_change(name: &str, is_folder: bool) -> String {
    let what = if is_folder { " wants to change and delete everything in the folder" } else { Kind::Files.wants() };
    format!("{what} \u{201c}{name}\u{201d}")
}

/// The same where there is little room. All of it is below the bar then, see
/// `Browser::question_picture`.
pub(crate) fn wants_to_change_short(is_folder: bool) -> &'static str {
    if is_folder { ": change whole folder?" } else { Kind::Files.short() }
}

/// The same for one that the page has had before, and wants to read again.
pub(crate) fn wants_to_see(name: &str, is_folder: bool) -> String {
    let what = if is_folder { " wants to read everything in the folder" } else { " wants to read" };
    format!("{what} \u{201c}{name}\u{201d}")
}

pub(crate) fn wants_to_see_short(is_folder: bool) -> &'static str {
    if is_folder { ": read whole folder?" } else { ": read file?" }
}

/// What the user has said, the latest last. Whom he has not been asked about is not here.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Permissions(Vec<(String, Kind, bool, u64)>, Vec<(String, Kind, std::sync::Arc<()>)>);

impl Permissions {
    // A pending prompt holds a weak reference to its version. Dropping
    // the store's token invalidates it even if the answer returns to Ask.
    pub(crate) fn watch(&mut self, origin: &str, kind: Kind) -> std::sync::Weak<()> {
        self.1.retain(|(_, _, v)| std::sync::Arc::weak_count(v) != 0);
        let token = std::sync::Arc::new(());
        let version = std::sync::Arc::downgrade(&token);
        self.1.push((origin.to_owned(), kind, token));
        version
    }

    pub fn load(profile: &Profile) -> Permissions {
        profile.read_own(FILE, MAX_FILE).map(|b| Permissions::parse(&b)).unwrap_or_default()
    }

    /// False if nothing is kept beyond this window.
    pub fn keep(&self, profile: &Profile) -> bool {
        profile.write_own(FILE, &self.to_bytes()).is_ok()
    }

    /// Forgets all answers, also in the profile.
    pub fn clear(&mut self, profile: &Profile) {
        self.1.clear();
        self.0.clear();
        let _ = profile.remove_own(FILE);
    }

    pub fn of(&self, origin: &str, kind: Kind) -> Permission {
        match self.0.iter().find(|p| p.0 == origin && p.1 == kind) {
            None => Permission::Ask,
            Some((_, _, true, _)) => Permission::Granted,
            Some((_, _, false, _)) => Permission::Denied,
        }
    }

    pub fn set(&mut self, origin: &str, kind: Kind, allowed: bool) {
        self.put(origin, kind, allowed, crate::settings::timestamp());
    }

    pub(crate) fn forget_since(&mut self, since: u64) {
        self.1.clear();
        self.0.retain(|p| p.3 < since);
    }

    fn put(&mut self, origin: &str, kind: Kind, allowed: bool, time: u64) {
        self.forget(origin, kind);
        if !is_origin(origin) {
            return;
        }
        if self.0.len() >= MAX_ANSWERS {
            self.0.remove(0);
        }
        self.0.push((origin.to_owned(), kind, allowed, time));
    }

    /// Asks again the next time. False if there was no answer.
    pub(crate) fn forget(&mut self, origin: &str, kind: Kind) -> bool {
        let device = |k| matches!(k, Kind::Camera | Kind::Microphone | Kind::CameraAndMicrophone);
        self.1.retain(|(site, k, _)| site != origin || (*k != kind && !(device(*k) && device(kind))));
        let before = self.0.len();
        self.0.retain(|p| p.0 != origin || p.1 != kind);
        self.0.len() != before
    }

    /// The same with what a button of [`Permissions::list_in`] sends.
    pub fn forget_named(&mut self, what: &str) -> bool {
        let found = what.split_once(' ').and_then(|(kind, origin)| Some((Kind::named(kind)?, origin)));
        found.is_some_and(|(kind, origin)| self.forget(origin, kind))
    }

    #[cfg(test)]
    fn list(&self) -> String {
        self.list_in(false)
    }

    /// The part of `about:settings` with the answers there are.
    pub fn list_in(&self, german: bool) -> String {
        let tr = |en, de| if german { de } else { en };
        let title = tr("What sites may do", "Was Websites dürfen");
        if self.0.is_empty() {
            return format!("<h2>{title}</h2><p class=none>{}</p>", tr("No site has asked for anything that you have answered.", "Noch keine Website hat eine Antwort von dir."));
        }
        let rows = self.0.iter().rev().map(|(origin, kind, allowed, _)| {
            let (says, class) = if *allowed { (tr("allowed", "erlaubt"), " on") } else { (tr("blocked", "blockiert"), "") };
            let (origin, title, kind) = (escape(origin), kind.title(german), kind.name());
            format!(
                "<form method=get action=\"{FORM}\" class=row><span>{origin}<br><small>{title}</small></span><span class=actions><span class=\"state{class}\">{says}</span>\
                 <input type=hidden name={FORGET} value=\"{kind} {origin}\"><button>{}</button></span></form>", tr("Reset", "Zurücksetzen")
            )
        });
        format!("<h2>{title}</h2>{}", rows.collect::<String>())
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\n");
        for (origin, kind, allowed, time) in &self.0 {
            out.push_str(&format!(
                "{time}\t{} {} {origin}\n",
                if *allowed { "allow" } else { "block" },
                kind.name()
            ));
        }
        out.into_bytes()
    }

    fn parse(bytes: &[u8]) -> Permissions {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        let mut all = Permissions::default();
        if lines.next() != Some(HEAD) {
            return all;
        }
        for line in lines {
            let (time, line) = crate::settings::dated(line);
            let mut parts = line.splitn(3, ' ');
            let allowed = match parts.next() {
                Some("allow") => true,
                Some("block") => false,
                _ => continue,
            };
            if let (Some(kind), Some(origin)) = (parts.next().and_then(Kind::named), parts.next()) {
                all.put(origin, kind, allowed, time);
            }
        }
        all
    }
}

pub(crate) fn is_origin(text: &str) -> bool {
    let web = |u: &Url| matches!(u.scheme(), "http" | "https") && u.origin().ascii_serialization() == text;
    text.len() <= MAX_ORIGIN && Url::parse(text).is_ok_and(|u| web(&u))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_for_one_origin_and_one_thing() {
        let mut p = Permissions::default();
        p.set("https://a.test", Kind::Clipboard, true);
        p.set("https://a.test", Kind::Notifications, false);
        let of = |p: &Permissions, origin| (p.of(origin, Kind::Clipboard), p.of(origin, Kind::Notifications));
        assert_eq!(of(&p, "https://a.test"), (Permission::Granted, Permission::Denied));
        for other in ["http://a.test", "https://a.test:8443", "https://b.a.test"] {
            assert_eq!(of(&p, other), (Permission::Ask, Permission::Ask), "{other}");
        }
        assert!(p.list().contains("value=\"clipboard https://a.test\""));
        assert!(p.forget_named("clipboard https://a.test") && !p.forget_named("clipboard https://a.test") && !p.forget_named("x"));
        assert_eq!(of(&p, "https://a.test"), (Permission::Ask, Permission::Denied));
    }

    #[test]
    fn a_folder_is_not_taken_for_a_file() {
        assert_eq!(wants_to_change("a.txt", false), " wants to change \u{201c}a.txt\u{201d}");
        assert_eq!(wants_to_change("Documents", true), " wants to change and delete everything in the folder \u{201c}Documents\u{201d}");
        assert_eq!((wants_to_change_short(false), wants_to_change_short(true)), (": change file?", ": change whole folder?"));
    }

    #[test]
    fn what_is_kept_comes_back() {
        let mut p = Permissions::default();
        for i in 0..MAX_ANSWERS + 2 {
            p.set(&format!("https://h{i}.test"), Kind::Clipboard, i % 2 == 0);
        }
        assert_eq!((p.0.len(), p.of("https://h1.test", Kind::Clipboard)), (MAX_ANSWERS, Permission::Ask));
        assert_eq!(Permissions::parse(&p.to_bytes()), p);
        let odd = format!("{HEAD}\nallow clipboard null\nallow scent https://a.test\nmaybe clipboard https://a.test\nallow clipboard https://a.test/x\nallow\nblock clipboard https://a.test\n");
        assert_eq!(Permissions::parse(odd.as_bytes()).0, [("https://a.test".to_owned(), Kind::Clipboard, false, 0)]);
        assert_eq!(Permissions::parse(b"else\nallow clipboard https://a.test\n"), Permissions::default());
    }
}
