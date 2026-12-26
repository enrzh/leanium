//! Links for other programs, such as `mailto:`. The page says that the user wants to go there;
//! what becomes of it is up to the browser, which asks him.

use lean_style::Url;

use super::{PageSession, Update};

impl PageSession<'_> {
    /// Says that a link or a script leads to such an address. Nothing happens with one that
    /// must not go outside.
    pub(super) fn lead_outside(&mut self, url: Option<&Url>) {
        let Some(url) = url.filter(|u| lean_sys::outside_scheme(u.as_str()).is_some()) else { return };
        if self.sandboxed("allow-popups") {
            return;
        }
        let to = self.navigation(url.clone(), None, None, false);
        let origin = self.security.origin();
        let origin = if origin.is_opaque() { "null".into() } else { origin.to_string() };
        self.updates.push(Update::Outside { to: Box::new(to), origin });
    }
}
