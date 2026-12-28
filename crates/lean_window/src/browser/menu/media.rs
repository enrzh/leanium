//! A snapshot of the sessions. Page ids stay valid across tab moves and never
//! target a replacement document if a page leaves while the menu is open.
use lean_ipc::stage::{Do, Playing, VIDEO};

use super::{brief, ui, About, Browser, Deed, Entry, PageId};

fn controls(page: PageId, playing: Playing, small: bool, de: bool) -> Vec<Entry> {
    let title = brief(&playing.title);
    let mut entries = Vec::new();
    let mut add = |name: &str, action| entries.push(Entry { label: format!("{name} · {title}"), deed: Deed::Media(page, action), usable: true });
    if playing.plays {
        add("Pause", Do::Pause);
    } else {
        add(if de { "Wiedergeben" } else { "Play" }, Do::Play);
    }
    if playing.actions & VIDEO != 0 {
        let name = match (de, small) {
            (true, false) => "Bild im Bild",
            (true, true) => "Bild im Bild beenden",
            (false, false) => "Picture in Picture",
            (false, true) => "Exit Picture in Picture",
        };
        add(name, Do::Picture(0));
    }
    entries
}

impl Browser {
    pub(in crate::browser) fn open_media(&mut self, start: usize) {
        let width = self.size.0 as f32 / self.scale;
        let rows = ((self.size.1 as f32 / self.scale - self.top()) / ui::ROW) as usize;
        let count = (rows.saturating_sub(2) / 2).clamp(1, 16);
        let mut sessions = self.media_sessions(start, count + 1);
        let more = sessions.len() > count;
        sessions.truncate(count);
        let de = self.german();
        let mut entries = Vec::new();
        if start > 0 {
            entries
                .push(Entry { label: if de { "Zurück" } else { "Back" }.into(), usable: true, deed: Deed::Sessions(start.saturating_sub(count)) });
        }
        for (page, playing, small) in sessions {
            entries.extend(controls(page, playing, small, de));
        }
        if more {
            entries.push(Entry {
                label: if de { "Weitere Medien" } else { "More media" }.into(),
                usable: true,
                deed: Deed::Sessions(start.saturating_add(count)),
            });
        }
        if !entries.is_empty() {
            self.take_keyboard();
            self.show_menu(About::Window, (width, self.top()), entries);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_film_has_a_picture_control() {
        let p = Playing { title: "Test".into(), ..Playing::default() };
        assert_eq!(controls(1, p.clone(), false, false).len(), 1);
        let film = Playing { actions: VIDEO, ..p };
        let de = controls(2, film.clone(), false, true);
        assert_eq!(de[0].label, "Wiedergeben · Test");
        assert_eq!(de[1].deed, Deed::Media(2, Do::Picture(0)));
        assert_eq!(de[1].label, "Bild im Bild · Test");
        assert_eq!(controls(2, film, true, false)[1].label, "Exit Picture in Picture · Test");
    }
}
