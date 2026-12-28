//! Site controls belong to the displayed document, even during navigation.
use super::{About, Browser, Deed, Entry, WIDTH};
use crate::permissions::{is_origin, Kind};
use crate::ui;
use lean_shell::security::Permission;
use lean_style::Url;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::browser) enum Site {
    Choose(Kind),
    Set(Kind, Permission),
}

fn label(p: Permission, de: bool) -> &'static str {
    match (p, de) {
        (Permission::Ask, true) => "Fragen",
        (Permission::Granted, true) => "Erlauben",
        (Permission::Denied, true) => "Blockieren",
        (Permission::Ask, false) => "Ask",
        (Permission::Granted, false) => "Allow",
        (Permission::Denied, false) => "Block",
    }
}

impl Browser {
    pub(in crate::browser) fn open_site(&mut self, choice: Option<Site>) {
        let Some(shown) = self.shown() else { return };
        let page = shown.page.id;
        let Ok(url) = Url::parse(&shown.info.url) else {
            return;
        };
        let origin = url.origin().ascii_serialization();
        if !is_origin(&origin) {
            return;
        }
        if let Some(Site::Set(kind, answer)) = choice {
            {
                let mut store = self.store();
                match answer {
                    Permission::Ask => {
                        store.permissions.forget(&origin, kind);
                    }
                    _ => store
                        .permissions
                        .set(&origin, kind, answer == Permission::Granted),
                }
                store.permissions.keep(self.shared.client.profile());
            }
            self.recheck_permission(&origin, kind);
            (self.waker)();
            return;
        }

        let room = (self.size.0 as f32 / self.scale).min(WIDTH.1) - 24.0;
        let mut entries: Vec<_> = self
            .toolbar
            .wrapped(&origin, room.max(80.0))
            .into_iter()
            .map(|label| Entry {
                label,
                usable: false,
                deed: Deed::Nothing,
            })
            .collect();
        let store = self.store();
        let de = store.german;
        if let Some(Site::Choose(kind)) = choice {
            entries.push(Entry {
                label: kind.title(de).into(),
                usable: false,
                deed: Deed::Nothing,
            });
            for answer in [Permission::Ask, Permission::Granted, Permission::Denied] {
                let mark = if store.permissions.of(&origin, kind) == answer {
                    "✓ "
                } else {
                    ""
                };
                entries.push(Entry {
                    label: format!("{mark}{}", label(answer, de)),
                    usable: true,
                    deed: Deed::Site(Site::Set(kind, answer)),
                });
            }
        } else {
            for kind in Kind::ALL {
                let value = label(store.permissions.of(&origin, kind), de);
                entries.push(Entry {
                    label: format!("{}  ·  {value}", kind.title(de)),
                    usable: true,
                    deed: Deed::Site(Site::Choose(kind)),
                });
            }
        }
        drop(store);
        self.take_keyboard();
        self.show_menu(
            About::Page(page),
            (ui::URL_X - ui::BUTTON, self.top()),
            entries,
        );
    }
}
