//! Search live and discarded tabs in this house, selecting by stable tab number.
use super::{Browser, Choice, Instant, Row};
use crate::browser::menu::brief;

impl Browser {
    /// Whether a tab search from another window selected a tab here.
    pub fn take_tab_focus(&mut self) -> bool {
        std::mem::take(&mut self.user.raise)
    }

    pub(in crate::browser) fn tend_tab_search(&mut self, now: Instant) {
        let selected = self.house.note_tabs(
            self.window,
            (self.toolbar_dirty || self.user.strip.is_none()).then_some(self.tabs.as_slice()),
        );
        if let Some(i) = selected.and_then(|id| self.tabs.iter().position(|t| t.number == id)) {
            self.select_tab(i, now);
            self.user.raise = true;
            self.user.strip = None;
        }
        let row = self.tab_row();
        let width = self.size.0 as f32 / self.scale;
        let active = self.slot(self.active);
        let strip = (active, row, width, self.ends.left, self.ends.right);
        if self.user.strip != Some(strip) {
            self.ends.shift(width, row, 0.0, Some(active));
            self.user.strip = Some(strip);
            self.toolbar_dirty = true;
        }
    }

    pub(in crate::browser) fn search_tabs(&mut self) {
        self.focus_address();
        self.edit.set("@tabs ");
        self.suggest();
    }

    pub(super) fn matching_tabs(&self, query: &str, only: bool) -> Vec<Row> {
        let query = query.trim().to_lowercase();
        let mut rows = Vec::new();
        if !only && query.is_empty() {
            return rows;
        }
        let switch = if self.store().german {
            "Zum Tab wechseln"
        } else {
            "Switch to tab"
        };
        let mut add = |id, title: &str, url: &str| {
            if !only && rows.len() >= 3 {
                return;
            }
            if !title.to_lowercase().contains(&query) && !url.to_lowercase().contains(&query) {
                return;
            }
            let title = brief(title);
            let url: String = url.chars().take(200).collect();
            rows.push(Row {
                label: format!("{switch}  –  {title}  {url}"),
                choice: Choice::Switch(id),
            });
        };
        for (i, t) in self.tabs.iter().enumerate() {
            if i != self.active || only {
                let url = t.url();
                add(t.number, &t.title(), &url[..url.floor_char_boundary(2048)]);
            }
        }
        self.house.other_tabs(self.window, add);
        rows
    }
}

#[test]
fn tab_search_switches_by_identity_across_windows() {
    use crate::browser::{house::What, SavedTab, Tab, Wake};
    use crate::input::{Key, Mods};
    let size = (620, 400);
    let mut a = Browser::new(Default::default(), size, 1.0, std::sync::Arc::new(|| {}));
    let mut b = Browser::in_house(a.house.clone(), What::Nothing, size, 1.0);
    let now = Instant::now();
    a.tabs.push(Tab::default());
    b.tabs.push(Tab::default());
    b.tabs.push(Tab::asleep(SavedTab {
        url: "https://example.test/target".into(),
        title: "Berlin".into(),
        wake: Wake::Asked,
        ..Default::default()
    }));
    b.tend_tab_search(now);
    let private = a
        .house
        .open(crate::browser::house::Wish::fresh(true), size, 1.0);
    assert!(private.matching_tabs("berlin", true).is_empty());
    a.key(
        &Key::Text("A".into()),
        Mods {
            meta: true,
            ctrl: !cfg!(target_os = "macos"),
            shift: true,
            ..Default::default()
        },
        now,
    );
    assert_eq!(a.edit.text(), "@tabs ");
    a.edit.insert("berlin");
    a.suggest();
    assert_eq!(a.user.found.len(), 1);
    assert!(matches!(
        a.matching_tabs("target", false)[0].choice,
        Choice::Switch(_)
    ));
    b.tabs.insert(1, Tab::default());
    a.edit_key(&Key::Enter, Mods::default(), now);
    b.tend_tab_search(now);
    assert!(b.take_tab_focus());
    assert_eq!((a.tabs.len(), b.active), (1, 2));
}
