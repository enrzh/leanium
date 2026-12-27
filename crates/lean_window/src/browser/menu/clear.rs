//! The selection lives only in the open menu. Escape and outside clicks discard it.
use super::{About, Browser, Deed, Entry};
use crate::settings::timestamp;
use lean_net::ClearWhat;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Data {
    History,
    Downloads,
    Permissions,
    Zoom,
    Cookies,
    Cache,
}

use Data::*;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Selection {
    hours: Option<u64>,
    kinds: Vec<Data>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Clear {
    Edit(Selection),
    Range(Selection),
    Delete(Selection),
}

impl Selection {
    fn available(&self, kind: Data) -> bool {
        self.hours.is_none() || !matches!(kind, Cookies | Cache)
    }

    fn range(&self, hours: Option<u64>) -> Self {
        let mut next = Self {
            hours,
            kinds: Vec::new(),
        };
        for &kind in &self.kinds {
            if next.available(kind) {
                next.kinds.push(kind);
            }
        }
        next
    }
}

fn spans(de: bool) -> [(Option<u64>, &'static str); 5] {
    [
        (Some(1), if de { "Letzte Stunde" } else { "Last hour" }),
        (
            Some(24),
            if de {
                "Letzte 24 Stunden"
            } else {
                "Last 24 hours"
            },
        ),
        (Some(168), if de { "Letzte 7 Tage" } else { "Last 7 days" }),
        (
            Some(672),
            if de {
                "Letzte 4 Wochen"
            } else {
                "Last 4 weeks"
            },
        ),
        (None, if de { "Gesamte Zeit" } else { "All time" }),
    ]
}

impl Browser {
    pub(in crate::browser) fn open_clear(&mut self, now: Instant) {
        let kinds = if self.is_private() {
            vec![Downloads]
        } else {
            vec![History]
        };
        self.clear_choice(
            Clear::Edit(Selection {
                hours: Some(1),
                kinds,
            }),
            now,
        );
    }

    pub(super) fn clear_choice(&mut self, choice: Clear, now: Instant) {
        let de = self.home_store().german;
        let mut rows = Vec::new();
        let mut add = |label: String, usable, deed| {
            rows.push(Entry {
                label,
                usable,
                deed,
            })
        };
        match choice {
            Clear::Delete(selection) => return self.delete_selected(selection, now),
            Clear::Range(s) => {
                for (hours, label) in spans(de) {
                    add(label.into(), true, Deed::Clear(Clear::Edit(s.range(hours))));
                }
            }
            Clear::Edit(s) => {
                add(
                    if de {
                        "Browserdaten löschen"
                    } else {
                        "Delete browsing data"
                    }
                    .into(),
                    false,
                    Deed::Nothing,
                );
                for (hours, label) in spans(de) {
                    if hours == s.hours {
                        add(
                            format!("{label}  ▸"),
                            true,
                            Deed::Clear(Clear::Range(s.clone())),
                        );
                    }
                }
                for (kind, en, german) in [
                    (History, "Browsing history", "Browserverlauf"),
                    (Downloads, "Download history", "Downloadverlauf"),
                    (Permissions, "Site permissions", "Website-Berechtigungen"),
                    (Zoom, "Page zoom", "Seitenzoom"),
                    (Cookies, "Cookies and site data", "Cookies und Websitedaten"),
                    (
                        Cache,
                        "Cached images and files",
                        "Bilder und Dateien im Cache",
                    ),
                ] {
                    if kind == History && self.is_private() {
                        continue;
                    }
                    let mut next = s.clone();
                    let checked = s.kinds.contains(&kind);
                    if checked {
                        next.kinds.retain(|d| *d != kind);
                    } else {
                        next.kinds.push(kind);
                    }
                    let label = if de { german } else { en };
                    let mark = if checked { "✓" } else { "–" };
                    let suffix = if s.available(kind) {
                        ""
                    } else if de {
                        " (nur gesamte Zeit)"
                    } else {
                        " (all time only)"
                    };
                    add(
                        format!("{mark}  {label}{suffix}"),
                        s.available(kind),
                        Deed::Clear(Clear::Edit(next)),
                    );
                }
                add(
                    if de { "Abbrechen" } else { "Cancel" }.into(),
                    true,
                    Deed::Nothing,
                );
                add(
                    if de { "Daten löschen" } else { "Delete data" }.into(),
                    !s.kinds.is_empty(),
                    Deed::Clear(Clear::Delete(s)),
                );
            }
        }
        self.take_keyboard();
        self.show_menu(About::Window, (0.0, self.top()), rows);
    }

    fn delete_selected(&mut self, selection: Selection, now: Instant) {
        let since = selection
            .hours
            .map(|h| timestamp().saturating_sub(h.saturating_mul(3600)).max(1));
        let profile = self.shared.client.profile().clone();
        let mut network = Vec::new();
        for &kind in &selection.kinds {
            if !selection.available(kind) {
                continue;
            }
            match kind {
                History if self.is_private() => {}
                History => {
                    if let Some(time) = since {
                        self.user.forget();
                        let mut store = self.home_store();
                        store.visits.forget_since(time);
                        store.visits.keep(&profile);
                    } else {
                        self.forget_visits();
                        self.house.forget_all_closed();
                    }
                    if crate::visits::is_history(self.url()) && !self.loading() {
                        self.reload(false, now);
                    }
                }
                Downloads => self.downloads.forget_since(since.unwrap_or(0)),
                Permissions => {
                    if let Some(time) = since {
                        let mut store = self.store();
                        store.permissions.forget_since(time);
                        store.permissions.keep(&profile);
                    } else {
                        self.store().permissions.clear(&profile);
                    }
                    self.tend_wishes(now);
                }
                Zoom => {
                    if let Some(time) = since {
                        let mut store = self.store();
                        store.zooms.forget_since(time);
                        store.zooms.keep(&profile);
                    } else {
                        self.store().zooms.clear(&profile);
                    }
                    self.follow_zoom(now);
                }
                Cookies => network.push(ClearWhat::Cookies),
                Cache => network.push(ClearWhat::Cache),
            }
        }
        (self.waker)();
        if !network.is_empty() {
            let client = self.shared.client.clone();
            let _ = std::thread::Builder::new()
                .name("clear".into())
                .spawn(move || {
                    for kind in network {
                        if let Err(e) = lean_shell::clear_data(&client, kind, None) {
                            eprintln!("leanium-window: cannot delete browsing data: {e}");
                        }
                    }
                });
        }
    }
}

#[test]
fn shortening_the_range_never_clears_undated_stores() {
    let all = Selection {
        hours: None,
        kinds: vec![History, Cache, Cookies, Zoom, Downloads, Permissions],
    };
    assert_eq!(
        all.range(Some(1)).kinds,
        [History, Zoom, Downloads, Permissions]
    );
}
