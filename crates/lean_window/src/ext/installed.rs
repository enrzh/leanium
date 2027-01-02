//! An extension that is there: its folder, what it wants, and what the user has allowed.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lean_net::OWN_POLICY;

use super::json::Json;
use super::manifest::{file_name, is_locale, translate, ContentScript, Manifest, Place, MAX_MANIFEST};
use super::pattern::{fits, Pattern};

/// The permissions that there is something for.
pub const WORKS: [&str; 17] = [
    "webRequest", "webRequestAuthProvider", "declarativeNetRequest",
    "storage", "unlimitedStorage", "tabs", "activeTab", "scripting", "alarms", "contextMenus", "webNavigation",
    "idle", "notifications", "offscreen", "sidePanel", "clipboardRead", "clipboardWrite",
];
/// Where the hosts of extensions are. The name leads nowhere outside.
pub const ZONE: &str = ".extension.invalid";
/// The document around the script in the background.
pub const BACKGROUND: &str = "_background";
/// Stands among what the user has allowed for a script in the background. No interface in
/// [`WORKS`] has this name. Lists from before it was kept do not have it, so the user is asked once.
const BEHIND: &str = "background";
/// Interfaces that lead to nothing of the user: an old list may allow them, see [`allowed_in`].
const HARMLESS: [&str; 3] = ["storage", "unlimitedStorage", "alarms"];
/// Rights that the user has given one later.
pub const MAX_GRANTED: usize = 200;
/// Longest file of an extension.
const MAX_FILE: u64 = 16 << 20;
/// Longest text that a page gets of all its extensions; `lean_ipc::still::MAX_WORLD` is as much.
const MAX_WORLD: usize = 3 << 20;

/// The extension that an address belongs to.
pub fn owner(url: &str) -> Option<&str> {
    let host = url.strip_prefix("https://")?;
    let host = &host[..host.find(['/', '?', '#']).unwrap_or(host.len())];
    host.strip_suffix(ZONE).filter(|id| is_id(id))
}

/// Whether it can be the name of an extension: 32 letters from a to p.
pub fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// What a saved list says that the user has allowed: the sites, and the interfaces with [`BEHIND`].
/// Old lists have all in one, and among the sites also what was none and nobody has read. Which
/// names there are true cannot be told, so only harmless ones count and the user is asked once.
pub(super) fn allowed_in(mut sites: Vec<String>, rights: Option<Vec<String>>) -> Vec<String> {
    let rights = rights.unwrap_or_else(|| sites.iter().filter(|s| HARMLESS.contains(&s.as_str())).cloned().collect());
    sites.retain(|s| Pattern::parse(s).is_some());
    sites.extend(rights.into_iter().filter(|r| r == BEHIND || WORKS.contains(&r.as_str())));
    sites
}

/// The host of a web address, without its port.
fn host_of(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let rest = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let rest = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    Some(rest.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(rest, |(h, _)| h))
}

/// See the module.
#[derive(Clone, Debug, PartialEq)]
pub struct Extension {
    /// Its name in addresses.
    pub id: String,
    /// Its files.
    pub dir: PathBuf,
    /// The folder is a copy in the profile, which goes with it.
    pub copied: bool,
    /// It came from the store.
    pub shop: bool,
    /// The user has turned it on.
    pub on: bool,
    /// Also in private windows.
    pub private: bool,
    /// The only sites where it may be; `None` for all that it wants.
    pub sites: Option<Vec<String>>,
    /// What it wanted when the user has allowed it.
    pub allowed: Vec<String>,
    /// What the user has allowed since then, when it has asked, and the sites among that.
    pub granted: Vec<String>,
    /// See [`granted`](Self::granted).
    pub granted_hosts: Vec<Pattern>,
    /// What it says of itself.
    pub manifest: Manifest,
    /// Its texts in the language of the user.
    pub messages: Json,
    /// Case-insensitive CSS lookups, shared when a permission changes.
    pub(super) translations: std::sync::Arc<HashMap<String, String>>,
    /// That language.
    pub locale: String,
}

impl Extension {
    /// Reads what is in the folder. It is off.
    ///
    /// # Errors
    ///
    /// Says to the user why it cannot be used.
    pub fn read(id: String, dir: &Path, languages: &[String]) -> Result<Extension, String> {
        let dir = dir.canonicalize().map_err(|_| "the folder is not there")?;
        let text = read_in(&dir, "manifest.json", MAX_MANIFEST as u64).and_then(|b| String::from_utf8(b).ok());
        let mut manifest = Manifest::parse(&text.ok_or("there is no manifest.json in the folder")?, &WORKS)?;
        let (messages, locale) = texts(&dir, &manifest, languages);
        manifest.name = translate(&manifest.name, &messages);
        manifest.description = translate(&manifest.description, &messages);
        let mut translations = HashMap::new();
        for (name, entry) in messages.members() {
            if let Some(message) = entry.get("message").and_then(Json::text) {
                translations.entry(name.to_ascii_lowercase()).or_insert_with(|| message.to_owned());
            }
        }
        Ok(Extension { translations: translations.into(), id, dir, copied: false, shop: false, on: false, private: false, sites: None, allowed: Vec::new(), granted: Vec::new(), granted_hosts: Vec::new(), manifest, messages, locale })
    }

    /// Everything that it may do if the user lets it, as the settings show it: interfaces, sites,
    /// and [`BEHIND`]. This is kept as what the user has allowed, so nothing is in it that they
    /// have not read.
    pub fn wants(&self) -> Vec<String> {
        let m = &self.manifest;
        let mut sites = m.whole.texts("host_permissions");
        for script in m.whole.get("content_scripts").map(Json::items).unwrap_or_default() {
            sites.extend(script.texts("matches"));
        }
        sites.retain(|s| Pattern::parse(s).is_some());
        let mut all = m.permissions.clone();
        all.extend(sites);
        all.extend(m.background.is_some().then(|| BEHIND.to_owned()));
        all.sort();
        all.dedup();
        all
    }

    /// Whether it wants nothing that it did not want when the user has allowed it.
    pub fn is_as_allowed(&self) -> bool {
        self.wants().iter().all(|w| self.allowed.contains(w))
    }

    /// Whether it has this interface.
    pub fn has(&self, permission: &str) -> bool {
        self.manifest.permissions.iter().chain(&self.granted).any(|p| p == permission)
    }

    /// Whether it may know of a request to `url` that the document at `by` makes: only with the
    /// right to both. `by` is empty for the document of a tab.
    pub fn sees_request(&self, url: &str, by: &str) -> bool {
        let sees = |url: &str| self.may_see(url) || owner(url) == Some(&self.id);
        self.has("webRequest") && sees(url) && (by.is_empty() || sees(by))
    }

    /// Whether it may say a name and a password for one.
    pub fn answers_logins(&self, url: &str, by: &str) -> bool {
        self.has("webRequestAuthProvider") && self.sees_request(url, by)
    }

    /// Whether it may ask the user for this, an interface or a pattern for sites.
    pub fn offers(&self, right: &str) -> bool {
        let (names, sites) = &self.manifest.optional;
        match Pattern::parse(right) {
            Some(p) => sites.iter().any(|s| s.covers(&p)),
            None => names.iter().any(|n| n == right),
        }
    }

    /// Whether it has the right to all sites of a pattern.
    pub fn covers(&self, sites: &str) -> bool {
        self.sites.is_none() && Pattern::parse(sites).is_some_and(|p| self.manifest.hosts.iter().chain(&self.granted_hosts).any(|h| h.covers(&p)))
    }

    /// The user lets it have these besides what is in its manifest. What it does not offer there,
    /// perhaps not any more, does not count.
    pub fn set_granted(&mut self, all: &[String]) {
        self.granted.clear();
        for one in all.iter().take(MAX_GRANTED) {
            if self.offers(one) && !self.granted.contains(one) {
                self.granted.push(one.clone());
            }
        }
        self.granted_hosts = self.granted.iter().filter_map(|p| Pattern::parse(p)).collect();
    }

    /// Whether the user lets it be on this site at all.
    pub fn is_let_to(&self, url: &str) -> bool {
        let Some(host) = host_of(url) else { return false };
        // A grant for web sites never includes another extension's pages.
        if host.ends_with(ZONE) {
            return false;
        }
        let below = |site: &str| host == site || host.strip_suffix(site).is_some_and(|h| h.ends_with('.'));
        self.sites.as_ref().is_none_or(|all| all.iter().any(|s| below(s)))
    }

    /// Whether it may look into this page without having been asked to by a click.
    pub fn may_see(&self, url: &str) -> bool {
        self.is_let_to(url) && self.manifest.hosts.iter().chain(&self.granted_hosts).any(|p| p.matches(url))
    }

    /// Whether it has anything to do with this page.
    pub fn is_for(&self, url: &str) -> bool {
        self.is_let_to(url) && self.manifest.scripts.iter().any(|s| s.is_for(url)) || self.has("scripting") && self.may_see(url)
    }

    /// The same for a document in a frame. One where it can put a script later counts.
    pub fn is_at(&self, url: &str, place: Place) -> bool {
        self.is_let_to(url) && self.manifest.scripts.iter().any(|s| s.is_at(url, place)) || self.has("scripting") && self.may_see(url)
    }

    /// A file of it.
    pub fn file(&self, name: &str) -> Option<Vec<u8>> {
        read_in(&self.dir, &file_name(name)?, MAX_FILE)
    }

    /// The address of one of its files.
    pub fn address(&self, name: &str) -> String {
        format!("https://{}{ZONE}/{name}", self.id)
    }

    /// The answer to a request for one of its files: the type, the bytes, and its policies.
    pub fn answer(&self, path: &str) -> Option<(&'static str, Vec<u8>, Option<String>)> {
        let path = path.strip_prefix('/')?;
        if path == BACKGROUND {
            let (script, module) = self.manifest.background.as_ref()?;
            let kind = if *module { " type=module" } else { "" };
            // The name has no quote or bracket that would end the attribute.
            let script = script.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
            return Some(("text/html; charset=utf-8", format!("<!doctype html><script src=\"/{script}\"{kind}></script>").into_bytes(), self.policy(path)));
        }
        let file = if path.ends_with(".css") {
            self.with_texts(&self.script_text(path, MAX_WORLD)?, MAX_WORLD)?.into_bytes()
        } else {
            self.file(path)?
        };
        Some((kind_of(path), file, self.policy(path)))
    }

    /// A style sheet with the texts of the language in place of `__MSG_name__`.
    fn with_texts(&self, css: &str, limit: usize) -> Option<String> {
        let is_right = ["ar", "fa", "he", "iw", "ur", "yi"].contains(&self.locale.split('_').next().unwrap_or_default());
        let (start, end) = if is_right { ("right", "left") } else { ("left", "right") };
        let mut parts = css.split("__MSG_");
        let mut out = parts.next().filter(|s| s.len() <= limit)?.to_owned();
        for part in parts {
            let found = part.split_once("__").and_then(|(name, rest)| {
                let text = match name {
                    "@@extension_id" => self.id.as_str(),
                    "@@ui_locale" => self.locale.as_str(),
                    "@@bidi_dir" => if is_right { "rtl" } else { "ltr" },
                    "@@bidi_reversed_dir" => if is_right { "ltr" } else { "rtl" },
                    "@@bidi_start_edge" => start,
                    "@@bidi_end_edge" => end,
                    _ => self.translations.get(&name.to_ascii_lowercase())?.as_str(),
                };
                Some((text, rest))
            });
            let (text, rest) = found.unwrap_or(("__MSG_", part));
            if text.len() + rest.len() > limit - out.len() {
                return None;
            }
            out.push_str(text);
            out.push_str(rest);
        }
        Some(out)
    }

    /// Avoid reading a large file just to discover that it cannot fit.
    pub(crate) fn script_text(&self, name: &str, limit: usize) -> Option<String> {
        let bytes = read_in(&self.dir, &file_name(name)?, MAX_FILE.min(limit as u64))?;
        let text = String::from_utf8_lossy(&bytes);
        (text.len() <= limit).then(|| text.into_owned())
    }

    /// The policies of one of its pages. It can only forbid itself more than all have to: but a
    /// page in a sandbox, which has no interfaces and an origin like no other, has its own.
    fn policy(&self, path: &str) -> Option<String> {
        const BOXED: &str = "sandbox allow-scripts allow-forms allow-popups allow-modals; script-src 'self' 'unsafe-inline' 'unsafe-eval'; child-src 'self'";
        let own = |name: &str| {
            let all = self.manifest.whole.get("content_security_policy")?.get(name)?.text()?;
            Some(all.chars().filter(|c| (' '..='~').contains(c) && *c != ',').take(4000).collect::<String>())
        };
        if !self.manifest.boxed.iter().any(|p| fits(p, path)) {
            return own("extension_pages").map(|more| format!("{OWN_POLICY}, {more}"));
        }
        // It is one only if the words say so.
        let is_boxed = |p: &String| {
            let words = p.split(';').map(|d| d.trim().to_ascii_lowercase()).find(|d| d.split(' ').next() == Some("sandbox"));
            words.is_some_and(|w| !w.contains("allow-same-origin") && !w.contains("allow-top-navigation"))
        };
        Some(format!("{}, frame-ancestors 'self'", own("sandbox").filter(is_boxed).unwrap_or_else(|| BOXED.into())))
    }

    /// Whether the page at this address of it is in a sandbox.
    pub fn is_boxed(&self, url: &str) -> bool {
        let path = url.split(['?', '#']).next().unwrap_or_default().splitn(4, '/').nth(3).unwrap_or_default();
        self.manifest.boxed.iter().any(|p| fits(p, path))
    }

    /// Whether pages with this origin may have the file at this address: `web_accessible_resources`.
    pub fn lends(&self, origin: &str, url: &str) -> bool {
        let path = url.split(['?', '#']).next().unwrap_or_default().splitn(4, '/').nth(3).unwrap_or_default();
        let page = format!("{origin}/");
        self.manifest.lent.iter().any(|(files, pages)| files.iter().any(|f| fits(f, path)) && pages.iter().any(|p| p.matches_origin(&page)))
    }

    fn config(&self, private: bool) -> Vec<(String, Json)> {
        static LAST: AtomicU64 = AtomicU64::new(1);
        let text = |t: &str| Json::Text(t.to_owned());
        vec![
            ("id".into(), text(&self.id)),
            ("key".into(), Json::Text(LAST.fetch_add(1, Ordering::Relaxed).to_string())),
            ("base".into(), Json::Text(self.address(""))),
            ("manifest".into(), self.manifest.whole.clone()),
            ("messages".into(), self.messages.clone()),
            ("locale".into(), text(&self.locale)),
            ("private".into(), Json::Bool(private)),
        ]
    }

    /// What a page of the extension itself gets.
    pub fn for_own(&self, url: &str, private: bool) -> String {
        let mut config = self.config(private);
        config.push(("own".into(), Json::Bool(true)));
        config.push(("granted".into(), Json::List(self.granted.iter().cloned().map(Json::Text).collect())));
        config.push(("back".into(), Json::Bool(url == self.address(BACKGROUND))));
        Json::Object(config).write()
    }

    /// A late injection needs the API alone, even if a manifest script could not load.
    pub(crate) fn for_injection(&self, private: bool, limit: usize) -> Option<Json> {
        if self.manifest.whole.written_len() + self.messages.written_len() > limit {
            return None;
        }
        let mut config = self.config(private);
        config.push(("css".into(), Json::List(Vec::new())));
        config.push(("scripts".into(), Json::List(Vec::new())));
        let value = Json::Object(config);
        (value.written_len() <= limit).then_some(value)
    }

    /// What a document gets that it may be in. `more` are scripts that it has added itself.
    pub(crate) fn for_page(&self, url: &str, private: bool, place: Place, more: &[ContentScript], limit: usize) -> Option<Json> {
        // Reserve the fixed fields and the two list headers before copying the config.
        let mut left = limit.checked_sub(self.manifest.whole.written_len())?;
        left = left.checked_sub(self.messages.written_len())?;
        let mut config = self.config(private);
        let fixed = config.iter().filter(|(k, _)| k != "manifest" && k != "messages");
        left = left.checked_sub(64 + fixed.map(|(k, v)| k.len() + 4 + v.written_len()).sum::<usize>())?;
        // A translation may be empty. Charge the source even when the result shrinks.
        let mut input = limit;
        let mut read = |name: &str| {
            let source = self.script_text(name, input)?;
            input = input.checked_sub(source.len())?;
            Some(source)
        };
        let (mut css, mut scripts) = (Vec::new(), Vec::new());
        // Those that it has added need the right to the site, too.
        let more = more.iter().filter(|_| self.has("scripting") && self.may_see(url));
        for script in self.manifest.scripts.iter().chain(more).filter(|s| self.is_let_to(url) && s.is_at(url, place)) {
            left = left.checked_sub(64)?;
            for name in &script.css {
                let css_text = read(name)?;
                let value = Json::Text(self.with_texts(&css_text, left)?);
                left = left.checked_sub(value.written_len() + 1)?;
                css.push(value);
            }
            let mut files = Vec::new();
            for name in &script.js {
                let file = code(name, read(name)?);
                left = left.checked_sub(file.written_len() + 1)?;
                files.push(file);
            }
            let when = Json::Text(script.when.name().into());
            scripts.push(Json::Object(vec![("when".into(), when), ("main".into(), Json::Bool(script.main)), ("files".into(), Json::List(files))]));
        }
        config.push(("css".into(), Json::List(css)));
        config.push(("scripts".into(), Json::List(scripts)));
        Some(Json::Object(config))
    }
}

/// A script for `world.js`.
pub fn code(name: &str, code: String) -> Json {
    Json::Object(vec![("name".into(), Json::Text(name.to_owned())), ("code".into(), Json::Text(code))])
}

/// Puts what several extensions have for a page together. Those for which there is no room are
/// left out, and named.
pub(crate) fn joined<F: FnOnce(usize) -> Option<Json>>(all: impl IntoIterator<Item = (String, F)>) -> (Option<String>, Vec<String>) {
    let (mut text, mut left_out) = (String::new(), Vec::new());
    for (name, build) in all {
        let room = MAX_WORLD.saturating_sub(text.len() + 20);
        let Some(config) = build(room).filter(|c| c.written_len() <= room) else {
            left_out.push(name);
            continue;
        };
        let config = config.write();
        text.push_str(if text.is_empty() { "" } else { "," });
        text.push_str(&config);
    }
    ((!text.is_empty()).then(|| format!("{{\"worlds\":[{text}]}}")), left_out)
}

/// A file in a folder, and in no other place that a link leads to.
fn read_in(dir: &Path, name: &str, most: u64) -> Option<Vec<u8>> {
    let path = dir.join(name).canonicalize().ok().filter(|p| p.starts_with(dir))?;
    // Opening anything else may wait without end.
    std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file)?;
    let file = std::fs::File::open(path).ok()?;
    let there = file.metadata().ok().filter(|m| m.is_file() && m.len() <= most)?;
    let mut bytes = Vec::with_capacity(there.len() as usize);
    file.take(most + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= most).then_some(bytes)
}

/// The texts of an extension: those of its own language, and over them those of the user's.
fn texts(dir: &Path, manifest: &Manifest, languages: &[String]) -> (Json, String) {
    let Some(first) = &manifest.locale else { return (Json::Object(Vec::new()), "en".into()) };
    let read = |locale: &str| {
        let bytes = read_in(dir, &format!("_locales/{locale}/messages.json"), 2 << 20)?;
        Json::parse_with_comments(&String::from_utf8(bytes).ok()?).filter(|j| matches!(j, Json::Object(_)))
    };
    let mut all = read(first).map(|j| j.members().to_vec()).unwrap_or_default();
    let wanted = languages.first().map(|l| l.replace('-', "_")).filter(|l| is_locale(l));
    let short = wanted.as_ref().and_then(|l| l.split('_').next()).map(str::to_owned);
    for locale in wanted.into_iter().chain(short) {
        if locale == *first {
            return (Json::Object(all), locale);
        }
        if let Some(more) = read(&locale) {
            // The last one of a name counts, in script as here.
            let names: std::collections::HashSet<&str> = more.members().iter().map(|(n, _)| n.as_str()).collect();
            all.retain(|(n, _)| !names.contains(n.as_str()));
            all.extend(more.members().iter().cloned());
            return (Json::Object(all), locale);
        }
    }
    (Json::Object(all), first.clone())
}

fn kind_of(path: &str) -> &'static str {
    let end = path.rsplit_once('.').map_or("", |(_, e)| e).to_ascii_lowercase();
    match end.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
