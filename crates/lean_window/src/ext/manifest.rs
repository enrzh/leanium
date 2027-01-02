//! What an extension says about itself in `manifest.json`: version 3 of the format only.

use super::commands::{self, Command};
use super::json::Json;
use super::pattern::{fits_glob, Pattern};

/// Bytes of the file.
pub const MAX_MANIFEST: usize = 1 << 20;
/// Patterns, scripts and the like in one list.
const MAX_LIST: usize = 500;

/// When a content script runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Before any script of the page.
    Start,
    /// Once the document is read.
    End,
    /// The same, or a little later.
    Idle,
}

impl When {
    /// Reads `run_at`.
    pub fn parse(text: Option<&str>) -> When {
        match text {
            Some("document_start") => When::Start,
            Some("document_end") => When::End,
            _ => When::Idle,
        }
    }

    /// How the format has it.
    pub fn name(self) -> &'static str {
        match self {
            When::Start => "document_start",
            When::End => "document_end",
            When::Idle => "document_idle",
        }
    }
}

/// Scripts and style sheets for pages.
#[derive(Clone, Debug, PartialEq)]
pub struct ContentScript {
    /// The pages.
    pub matches: Vec<Pattern>,
    /// But not these.
    pub excludes: Vec<Pattern>,
    /// The whole address has to fit one of these, if there are any,
    pub globs: Vec<String>,
    /// and none of these. `*` stands for anything, `?` for one letter.
    pub no_globs: Vec<String>,
    /// Files, in this order.
    pub js: Vec<String>,
    /// Style sheets.
    pub css: Vec<String>,
    /// When the scripts run.
    pub when: When,
    /// Also in frames,
    pub frames: bool,
    /// and in those that a page has made itself, such as `about:blank`.
    pub blank: bool,
    /// As scripts of the page, which see its variables and have no interfaces of extensions.
    pub main: bool,
}

/// Where a document is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// It is the page.
    Page,
    /// It is in a frame.
    Frame,
    /// The same, and it is one that the document at the address has made itself.
    Made,
}

impl ContentScript {
    /// Reads an entry of `content_scripts`. `matches`, `exclude` and the like have the names
    /// of the manifest, or those of `scripting.registerContentScripts`.
    pub fn parse(script: &Json, names: [&str; 5]) -> Result<ContentScript, String> {
        let [excludes, frames, blank, fallback, when] = names;
        let is = |name: &str| script.get(name).is_some_and(Json::is_true);
        Ok(ContentScript {
            matches: patterns(script, "matches"),
            excludes: if script.texts(excludes).len() > MAX_LIST { return Err(format!("there is too much in {excludes}")) } else { patterns(script, excludes) },
            globs: globs(script, "include_globs")?,
            no_globs: globs(script, "exclude_globs")?,
            js: files(script, "js")?,
            css: files(script, "css")?,
            when: When::parse(script.get(when).and_then(Json::text)),
            frames: is(frames),
            blank: is(blank) || is(fallback),
            main: script.get("world").and_then(Json::text) == Some("MAIN"),
        })
    }

    /// Whether it is for this document.
    pub fn is_at(&self, url: &str, place: Place) -> bool {
        let there = match place {
            Place::Page => true,
            Place::Frame => self.frames,
            Place::Made => self.frames && self.blank,
        };
        there && self.is_for(url)
    }

    /// Whether it is for this page.
    pub fn is_for(&self, url: &str) -> bool {
        let url = url.split('#').next().unwrap_or(url);
        self.matches.iter().any(|p| p.matches(url))
            && !self.excludes.iter().any(|p| p.matches(url))
            && (self.globs.is_empty() || self.globs.iter().any(|g| fits_glob(g, url)))
            && !self.no_globs.iter().any(|g| fits_glob(g, url))
    }
}

/// The manifest, as far as it is of use.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// Its name, perhaps `__MSG_name__`.
    pub name: String,
    /// Its version.
    pub version: String,
    /// What it says that it does.
    pub description: String,
    /// The interfaces it wants and that there are here.
    pub permissions: Vec<String>,
    /// What it wants or has in vain, for the user.
    pub missing: Vec<String>,
    /// The sites it wants.
    pub hosts: Vec<Pattern>,
    /// The interfaces and the sites that it may ask the user for while it runs.
    pub optional: (Vec<String>, Vec<Pattern>),
    /// Scripts for pages.
    pub scripts: Vec<ContentScript>,
    /// The script in the background, and whether it is a module.
    pub background: Option<(String, bool)>,
    /// Keys that it wants to be told of.
    pub commands: Vec<Command>,
    /// The page beside the others.
    pub panel: Option<String>,
    /// The page of the button.
    pub popup: Option<String>,
    /// The page with its settings.
    pub options: Option<String>,
    /// The folder of the language that has all texts.
    pub locale: Option<String>,
    /// Files that pages of these sites may have. A star stands for anything.
    pub lent: Vec<(Vec<String>, Vec<Pattern>)>,
    /// Its pages that are in a sandbox.
    pub boxed: Vec<String>,
    /// All of it, for `runtime.getManifest`.
    pub whole: Json,
}

/// The name of a file in the package, if it can be one: no way leads out.
pub fn file_name(text: &str) -> Option<String> {
    let text = text.split(['?', '#']).next()?;
    let text = text.strip_prefix("./").or_else(|| text.strip_prefix('/')).unwrap_or(text);
    let plain = |p: &str| !p.is_empty() && !p.starts_with('.') && p.bytes().all(|b| (b' '..=b'~').contains(&b) && !matches!(b, b'\\' | b':' | b'%'));
    (text.len() <= 240 && text.split('/').all(plain)).then(|| text.to_owned())
}

fn patterns(of: &Json, name: &str) -> Vec<Pattern> {
    of.texts(name).iter().take(MAX_LIST).filter_map(|p| Pattern::parse(p)).collect()
}

/// None is left out: the script would be in pages where it is not wanted.
fn globs(of: &Json, name: &str) -> Result<Vec<String>, String> {
    let all = of.texts(name);
    if all.len() > MAX_LIST || all.iter().any(|g| g.len() > 2000) {
        return Err(format!("there is too much in {name}"));
    }
    Ok(all)
}

fn files(of: &Json, name: &str) -> Result<Vec<String>, String> {
    let all = of.texts(name);
    if all.len() > MAX_LIST {
        return Err(format!("there are too many files in {name}"));
    }
    all.iter().map(|f| file_name(f).ok_or_else(|| format!("{f} is no name of a file in it"))).collect()
}

fn short(text: Option<&Json>, most: usize) -> String {
    text.and_then(Json::text).unwrap_or_default().chars().filter(|c| !c.is_control()).take(most).collect()
}

impl Manifest {
    /// Reads the file. `works` are the permissions that there is something for.
    ///
    /// # Errors
    ///
    /// Says to the user why the extension cannot be used.
    pub fn parse(text: &str, works: &[&str]) -> Result<Manifest, String> {
        let whole = Some(text).filter(|t| t.len() <= MAX_MANIFEST).and_then(Json::parse_with_comments);
        let whole = whole.filter(|w| matches!(w, Json::Object(_))).ok_or("manifest.json cannot be read")?;
        if whole.get("manifest_version").and_then(Json::number) != Some(3.0) {
            return Err("only extensions with manifest version 3 can be used".into());
        }
        let name = short(whole.get("name"), 100);
        let version = short(whole.get("version"), 40);
        if name.trim().is_empty() || version.is_empty() {
            return Err("manifest.json has no name or version".into());
        }
        let wanted = whole.texts("permissions").into_iter().take(MAX_LIST).filter(|p| Pattern::parse(p).is_none());
        let wanted = wanted.map(|p| p.chars().filter(|c| c.is_ascii_graphic()).take(60).collect::<String>());
        let (permissions, mut missing): (Vec<String>, Vec<String>) = wanted.partition(|p| works.contains(&p.as_str()));
        let optional = whole.texts("optional_permissions").into_iter().take(MAX_LIST).filter(|p| works.contains(&p.as_str()) && !permissions.contains(p)).collect();
        let optional = (optional, patterns(&whole, "optional_host_permissions"));
        let mut scripts = Vec::new();
        for script in whole.get("content_scripts").map(Json::items).unwrap_or_default().iter().take(MAX_LIST) {
            scripts.push(ContentScript::parse(script, ["exclude_matches", "all_frames", "match_about_blank", "match_origin_as_fallback", "run_at"])?);
        }
        missing.sort();
        missing.dedup();
        let one = |of: Option<&Json>| match of.and_then(Json::text).filter(|t| !t.is_empty()) {
            Some(f) => file_name(f).map(Some).ok_or_else(|| format!("{f} is no name of a file in it")),
            None => Ok(None),
        };
        // With or without a slash.
        let paths = |of: &Json, name: &str| of.texts(name).iter().take(MAX_LIST).map(|p| p.trim_start_matches('/').to_owned()).collect::<Vec<_>>();
        let lent = whole.get("web_accessible_resources").map(Json::items).unwrap_or_default().iter().take(MAX_LIST);
        let lent = lent.map(|l| (paths(l, "resources"), patterns(l, "matches"))).collect();
        let boxed = whole.get("sandbox").map(|s| paths(s, "pages")).unwrap_or_default();
        let background = whole.get("background");
        let is_module = background.and_then(|b| b.get("type")).and_then(Json::text) == Some("module");
        let options = whole.get("options_ui").and_then(|o| o.get("page")).or_else(|| whole.get("options_page"));
        Ok(Manifest {
            name,
            version,
            description: short(whole.get("description"), 300),
            permissions,
            missing,
            hosts: patterns(&whole, "host_permissions"),
            optional,
            scripts,
            background: one(background.and_then(|b| b.get("service_worker")))?.map(|f| (f, is_module)),
            commands: commands::parse(&whole, cfg!(target_os = "macos")),
            panel: one(whole.get("side_panel").and_then(|p| p.get("default_path")))?,
            popup: one(whole.get("action").and_then(|a| a.get("default_popup")))?,
            options: one(options)?,
            locale: whole.get("default_locale").and_then(Json::text).filter(|l| is_locale(l)).map(str::to_owned),
            lent,
            boxed,
            whole,
        })
    }

    /// All sites that it is about, for the question to the user. `None` means every site.
    pub fn sites(&self) -> Option<Vec<String>> {
        let all = self.hosts.iter().chain(self.scripts.iter().flat_map(|s| &s.matches));
        let mut sites = all.map(|p| p.site().map(str::to_owned)).collect::<Option<Vec<_>>>()?;
        sites.sort();
        sites.dedup();
        Some(sites)
    }
}

/// Whether it can be the name of a folder in `_locales`.
pub fn is_locale(text: &str) -> bool {
    !text.is_empty() && text.len() <= 20 && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Puts the texts of a language in the place of `__MSG_name__`.
pub fn translate(text: &str, messages: &Json) -> String {
    let Some(key) = text.strip_prefix("__MSG_").and_then(|t| t.strip_suffix("__")) else { return text.to_owned() };
    let entry = messages.members().iter().find(|(name, _)| name.eq_ignore_ascii_case(key));
    let found = entry.and_then(|(_, e)| e.get("message")?.text());
    found.unwrap_or(key).chars().filter(|c| !c.is_control()).take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKS: [&str; 2] = ["storage", "tabs"];

    #[test]
    fn a_manifest_is_read() {
        let m = Manifest::parse(
            r#"{ // of a test
            "manifest_version": 3, "name": "__MSG_name__", "version": "1.2", "default_locale": "en",
            "permissions": ["storage", "tabs", "nativeMessaging"], "host_permissions": ["https://*.a.test/*"],
            "background": {"service_worker": "js/back.js", "type": "module"},
            "action": {"default_popup": "/popup.html?x"}, "options_ui": {"page": "options.html"},
            "content_scripts": [{"matches": ["*://b.test/*"], "exclude_matches": ["*://b.test/no*"], "js": ["a.js"], "css": ["a.css"], "run_at": "document_start"},
                                {"matches": ["*://c.test/*"], "js": ["m.js"], "world": "MAIN", "all_frames": true}]}"#,
            &WORKS,
        )
        .unwrap();
        assert_eq!((m.permissions.len(), m.missing.len(), m.missing[0].as_str()), (2, 1, "nativeMessaging"));
        assert_eq!(m.background, Some(("js/back.js".into(), true)));
        assert_eq!((m.popup.as_deref(), m.options.as_deref()), (Some("popup.html"), Some("options.html")));
        assert_eq!(m.scripts.len(), 2);
        let main = &m.scripts[1];
        assert!(main.main && main.is_at("http://c.test/", Place::Frame) && !main.is_at("http://c.test/", Place::Made));
        assert!(!m.scripts[0].main && m.scripts[0].is_at("http://b.test/", Place::Page) && !m.scripts[0].is_at("http://b.test/", Place::Frame));
        assert!(m.scripts[0].is_for("http://b.test/yes") && !m.scripts[0].is_for("http://b.test/no1") && m.scripts[0].when == When::Start);
        assert_eq!(m.sites(), Some(vec!["a.test".to_owned(), "b.test".to_owned(), "c.test".to_owned()]));
        let texts = Json::parse(r#"{"Name": {"message": "Test"}}"#).unwrap();
        assert_eq!((translate(&m.name, &texts), translate("x", &texts)), ("Test".to_owned(), "x".to_owned()));
    }

    #[test]
    fn globs_narrow_a_script() {
        let of = |more: &str| ContentScript::parse(&Json::parse(&format!(r#"{{"matches":["*://a.test/*"],"js":["a.js"]{more}}}"#)).unwrap(), ["exclude_matches", "", "", "", ""]).unwrap();
        let all = of("");
        assert!(all.is_for("https://a.test/x") && all.is_for("https://a.test/x#y"));
        let some = of(r#","include_globs":["*a.test/p?ge*","*/other"],"exclude_globs":["*secret*"]"#);
        assert!(some.is_for("https://a.test/page1") && some.is_for("https://a.test/other") && some.is_for("https://a.test/pages#secret"));
        assert!(!some.is_for("https://a.test/pge") && !some.is_for("https://a.test/page?secret") && !some.is_for("https://a.test/"));
        assert!(!some.is_for("https://b.test/page"), "they only take away");
        for name in ["include_globs", "exclude_globs", "exclude_matches"] {
            let many = vec![format!("\"{}\"", "*://a.test/*"); MAX_LIST + 1].join(",");
            let text = format!(r#"{{"matches":["*://a.test/*"],"js":["a.js"],"{name}":[{many}]}}"#);
            assert!(ContentScript::parse(&Json::parse(&text).unwrap(), ["exclude_matches", "", "", "", ""]).is_err(), "{name}: none is left out without a word");
        }
    }

    #[test]
    fn what_cannot_be_used_says_why() {
        for (text, why) in [
            ("", "read"),
            ("[]", "read"),
            (r#"{"manifest_version": 2, "name": "a", "version": "1"}"#, "version 3"),
            (r#"{"manifest_version": 3, "version": "1"}"#, "no name"),
            (r#"{"manifest_version": 3, "name": "a", "version": "1", "background": {"service_worker": "../a.js"}}"#, "no name of a file"),
            (r#"{"manifest_version": 3, "name": "a", "version": "1", "content_scripts": [{"js": ["a/../../b.js"]}]}"#, "no name of a file"),
        ] {
            let said = Manifest::parse(text, &WORKS).unwrap_err();
            assert!(said.contains(why), "{said}");
        }
        assert_eq!(file_name("%2e%2e/x"), None);
        let all = r#"{"manifest_version": 3, "name": "a", "version": "1", "host_permissions": ["<all_urls>"]}"#;
        assert_eq!(Manifest::parse(all, &WORKS).unwrap().sites(), None);
    }
}
