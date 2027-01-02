//! Sound decisions follow the host across ports and tabs, like page zoom.
use lean_net::Profile;
use lean_style::Url;

const FILE: &str = "mutedsites";
const LIMIT: usize = 1000;

#[derive(Default)]
pub(crate) struct Sites(Vec<String>);

pub(crate) fn host(address: &str) -> Option<String> {
    let url = Url::parse(address).ok()?;
    let name = url.host_str()?;
    (matches!(url.scheme(), "http" | "https") && valid(name)).then(|| name.to_owned())
}

fn valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= 253 && !name.contains(char::is_whitespace)
}

impl Sites {
    pub fn load(profile: &Profile) -> Self {
        let bytes = profile.read_own(FILE, LIMIT * 254).unwrap_or_default();
        Self(String::from_utf8_lossy(&bytes).lines().filter(|s| valid(s)).take(LIMIT).map(str::to_owned).collect())
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Forgets all sites. False if the profile still has them.
    pub fn clear(&mut self, profile: &Profile) -> bool {
        self.0.clear();
        profile.remove_own(FILE).is_ok()
    }

    pub fn has(&self, address: &str) -> bool {
        !self.0.is_empty() && host(address).is_some_and(|h| self.0.contains(&h))
    }

    pub fn shown(&self, address: &str, cached: &std::sync::OnceLock<Option<String>>) -> bool {
        !self.0.is_empty() && cached.get_or_init(|| host(address)).as_ref().is_some_and(|h| self.0.contains(h))
    }

    /// Apply the menu choice only to the host it named, under the store lock.
    pub fn set_for(&mut self, address: &str, expected: &str, wanted: bool, profile: &Profile) {
        if host(address).as_deref() == Some(expected) && self.has(address) != wanted {
            self.toggle(address, profile);
        }
    }

    pub fn toggle(&mut self, address: &str, profile: &Profile) {
        let Some(name) = host(address) else { return };
        if self.0.contains(&name) {
            self.0.retain(|s| s != &name);
        } else {
            if self.0.len() >= LIMIT {
                self.0.remove(0);
            }
            self.0.push(name);
        }
        let _ = profile.write_own(FILE, self.0.join("\n").as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_survives_reopening_a_profile() {
        let dir = std::env::temp_dir().join(format!("leanium-mute-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir(&dir).unwrap();
        let profile = Profile::open(&dir).unwrap();
        Sites::default().toggle("https://example.org/", &profile);
        drop(profile);
        let profile = Profile::open(&dir).unwrap();
        let mut sites = Sites::load(&profile);
        assert!(sites.has("http://example.org/other"));
        sites.set_for("https://other.example/", "example.org", true, &profile);
        sites.set_for("https://example.org/", "example.org", true, &profile);
        assert!(sites.has("https://example.org/") && !sites.has("https://other.example/"));
        sites.toggle("https://example.org/", &profile);
        assert!(!Sites::load(&profile).has("https://example.org/"));
        drop(profile);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_same_host_is_silent() {
        let sites = Sites(vec!["example.org".into()]);
        assert!(sites.has("https://EXAMPLE.org:123/page"));
        assert!(!sites.has("http://other.example.org"));
        assert!(!sites.has("data:text/plain,example.org"));
    }
}
