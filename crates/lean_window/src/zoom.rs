//! How large the user wants the pages of each site: in percent, by host. It is
//! kept in the profile, if that keeps anything.

use lean_net::Profile;
use lean_style::Url;

const HEAD: &str = "leanium-zoom 1";
const FILE: &str = "zoom";
/// Sites that are kept. The one that was changed longest ago goes first.
const MAX_SITES: usize = 1000;
/// Longest name of a host in the DNS.
const MAX_NAME: usize = 253;
const MAX_FILE: usize = (MAX_SITES + 1) * (MAX_NAME + 30);

/// The sizes there are, in percent.
pub(crate) const STEPS: [u16; 20] = [25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 135, 150, 160, 175, 185, 200, 250, 300, 400, 500];
/// The size of a page that nobody has changed.
pub(crate) const USUAL: u16 = 100;

/// A supported step from the settings page or profile.
pub(crate) fn percent(value: &str) -> Option<u16> {
    value.parse().ok().filter(|p| STEPS.contains(p))
}

/// What the user does to the size of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    Larger,
    Smaller,
    Usual,
}

impl Way {
    /// The next size from this one, which stays at the ends.
    pub fn from(self, percent: u16) -> u16 {
        // Settings offer finer defaults between the regular keyboard steps.
        let mut steps = STEPS.into_iter().filter(|&step| !matches!(step, 135 | 160 | 185));
        match self {
            Way::Larger => steps.find(|s| *s > percent).unwrap_or(STEPS[STEPS.len() - 1]),
            Way::Smaller => steps.rfind(|s| *s < percent).unwrap_or(STEPS[0]),
            Way::Usual => USUAL,
        }
    }
}

/// What goes by the same size: a host, whatever the port, or all addresses of a
/// scheme without hosts.
fn site(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let name = match url.host_str().filter(|h| !h.is_empty()) {
        Some(host) => host.to_owned(),
        None => format!("{}:", url.scheme()),
    };
    (name.len() <= MAX_NAME && !name.contains(char::is_whitespace)).then_some(name)
}

/// The sizes that are not the usual one, the latest change last.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Zooms(Vec<(String, u16, u64)>);

impl Zooms {
    pub fn load(profile: &Profile) -> Zooms {
        profile.read_own(FILE, MAX_FILE).map(|b| Zooms::parse(&b)).unwrap_or_default()
    }

    /// False if nothing is kept beyond this window.
    pub fn keep(&self, profile: &Profile) -> bool {
        profile.write_own(FILE, &self.to_bytes()).is_ok()
    }

    /// How many sites there are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Forgets all sites. False if the profile still has them.
    pub fn clear(&mut self, profile: &Profile) -> bool {
        self.0.clear();
        profile.remove_own(FILE).is_ok()
    }

    /// The size of the page at this address.
    pub fn of(&self, url: &str, default: u16) -> u16 {
        if self.0.is_empty() {
            return default;
        }
        let Some(site) = site(url) else {
            return default;
        };
        self.0.iter().find(|z| z.0 == site).map_or(default, |z| z.1)
    }

    /// Changes it, and that of all others of its site. Returns false if the address
    /// has none.
    pub fn set(&mut self, url: &str, percent: u16, default: u16) -> bool {
        let Some(site) = site(url) else { return false };
        self.put(
            site,
            (percent != default).then_some(percent),
            crate::settings::timestamp(),
        );
        true
    }

    pub(crate) fn forget_since(&mut self, since: u64) {
        self.0.retain(|z| z.2 < since);
    }

    fn put(&mut self, site: String, percent: Option<u16>, time: u64) {
        self.0.retain(|z| z.0 != site);
        let Some(percent) = percent else { return };
        if self.0.len() >= MAX_SITES {
            self.0.remove(0);
        }
        self.0.push((site, percent, time));
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("{HEAD}\n");
        for (site, percent, time) in &self.0 {
            out.push_str(&format!("{time}\t{percent} {site}\n"));
        }
        out.into_bytes()
    }

    fn parse(bytes: &[u8]) -> Zooms {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        let mut all = Zooms::default();
        if lines.next() != Some(HEAD) {
            return all;
        }
        for (time, row) in lines.map(crate::settings::dated) {
            let Some((percent, site)) = row.split_once(' ') else {
                continue;
            };
            let percent = percent.parse().ok().filter(|p| STEPS.contains(p));
            let good = !site.is_empty() && site.len() <= MAX_NAME && !site.contains(char::is_whitespace);
            if let Some(percent) = percent.filter(|_| good) {
                all.put(site.to_owned(), Some(percent), time);
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_exceptions_survive_restart() {
        let mut z = Zooms::default();
        let a = "https://a.test/";
        z.set(a, 150, 125);
        z.set("https://c.test/", 100, 125);
        let mut z = Zooms::parse(&z.to_bytes());
        assert_eq!(
            (
                z.of(a, 125),
                z.of("https://b.test/", 125),
                z.of("https://c.test/", 125)
            ),
            (150, 125, 100)
        );
        z.set(a, 125, 125);
        assert_eq!(z.of(a, 175), 175);
        assert_eq!(percent("126"), None);
    }

    #[test]
    fn steps_end() {
        assert_eq!((Way::Larger.from(100), Way::Smaller.from(100), Way::Usual.from(300)), (110, 90, 100));
        assert_eq!((Way::Larger.from(500), Way::Smaller.from(25)), (500, 25));
        assert_eq!((Way::Larger.from(120), Way::Smaller.from(120)), (125, 110));
    }

    #[test]
    fn shortcuts_step_across_intermediate_defaults_in_both_directions() {
        for (lower, default, upper) in [(125, 135, 150), (150, 160, 175), (175, 185, 200)] {
            assert_eq!(percent(&default.to_string()), Some(default));
            assert_eq!(Way::Larger.from(lower), upper);
            assert_eq!(Way::Smaller.from(upper), lower);
            assert_eq!(Way::Larger.from(default), upper);
            assert_eq!(Way::Smaller.from(default), lower);
        }
    }

    #[test]
    fn a_site_has_one_size() {
        let mut z = Zooms::default();
        assert!(z.set("https://Example.test:8080/a?b", 150, USUAL));
        assert_eq!(
            (
                z.of("http://example.test/c", USUAL),
                z.of("https://www.example.test/", USUAL)
            ),
            (150, 100)
        );
        assert!(z.set("file:///a/b.pdf", 50, USUAL) && z.of("file:///c", USUAL) == 50);
        assert!(!z.set("no address", 50, USUAL));
        z.set("https://example.test/", USUAL, USUAL);
        assert_eq!(z.0.len(), 1);
        assert_eq!(z.of("file:///a", USUAL), 50);
    }

    #[test]
    fn what_is_kept_comes_back() {
        let mut z = Zooms::default();
        for i in 0..MAX_SITES + 5 {
            z.set(&format!("https://h{i}.test/"), 200, USUAL);
        }
        assert_eq!(
            (
                z.0.len(),
                z.of("https://h4.test/", USUAL),
                z.of("https://h5.test/", USUAL)
            ),
            (MAX_SITES, 100, 200)
        );
        assert_eq!(Zooms::parse(&z.to_bytes()), z);
        let odd = format!("{HEAD}\n101 a.test\nx b.test\n150\n150 \n150 c d\n150 e.test\n");
        assert_eq!(Zooms::parse(odd.as_bytes()).0, [("e.test".to_owned(), 150, 0)]);
        assert_eq!(Zooms::parse(b"something else\n150 e.test\n"), Zooms::default());
    }
}
