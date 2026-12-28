//! What is under the pointer when the user opens the context menu. The menu itself is
//! the browser's.

use lean_ipc::act::{Video, VideoAction, MAX_EXCERPT};

use super::*;

/// What a context menu can be about.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Menu {
    /// Where the link there leads.
    pub link: Option<Navigation>,
    /// The picture there.
    pub image: Option<Navigation>,
    /// A video in the document of the tab.
    pub video: Option<Video<Navigation>>,
    /// The start of the text that is selected there, empty if there is none or if it is
    /// that of a password.
    pub selected: String,
    /// It is a field for text, and whether the user can change it.
    pub field: Option<bool>,
}

impl PageSession<'_> {
    /// The field for text that a press on this element is for.
    pub(super) fn field_at(&self, target: NodeId) -> Option<NodeId> {
        let v = self.view.borrow();
        let boxed = |n| v.styles.as_ref().is_none_or(|s| has_box(s, n));
        self.engine.doc(|d| forms::focus_at(d, target, self.input.focus, &boxed).filter(|&n| forms::text_kind(d, n).is_some()))
    }

    /// The secondary button gives the keyboard to a field, for what the menu does there.
    /// What is selected in it stays.
    pub(super) fn focus_for_menu(&mut self, target: NodeId, point: (f32, f32)) {
        if !self.engine.doc(|d| d.is_alive(target) && connected(d, target)) {
            return;
        }
        let Some(field) = self.field_at(target) else { return self.menu_in_host(target, point) };
        let chosen = self.input.edit.as_ref().is_some_and(|e| e.node == field && !e.text.selection().is_empty());
        self.input.by_key = false;
        self.set_focus(Some(field));
        self.led_to(Some(field));
        if !chosen && self.input.edit.as_ref().is_some_and(|e| e.node == field) {
            self.place_caret(point, false);
        }
    }

    /// Has the browser show the menu for this place.
    pub(super) fn open_menu(&mut self, target: NodeId, link: Option<NodeId>, point: (f32, f32)) {
        self.input.video_menu = None;
        // Script may have taken away what was pressed.
        let there = |n: NodeId| self.engine.doc(|d| d.is_alive(n) && connected(d, n));
        if !there(target) {
            return self.updates.push(Update::Menu(Box::default()));
        }
        let link = link.filter(|&l| there(l)).map(|l| self.clicked(l)).and_then(|c| {
            let referrer = c.referrer();
            Some(self.lead_to(c.url?, referrer))
        });
        let video = self.video_at(target);
        let image = self.image_at(target).map(|url| self.lead_to(url, None));
        let field = self.field_at(target);
        let edit = self.input.edit.as_ref().filter(|e| Some(e.node) == field);
        let (selected, field) = match edit {
            Some(e) => {
                let fixed = self.engine.doc(|d| d.attr_by_name(e.node, "readonly").is_some() || forms::is_disabled(d, e.node));
                let secret = e.kind == TextKind::Password;
                (if secret { String::new() } else { e.text.selected().to_owned() }, Some(!fixed))
            }
            None => {
                let edits = self.is_pressed_to_edit(target);
                (self.selected_at(point).unwrap_or_default(), edits.then_some(true))
            }
        };
        let selected = selected[..selected.floor_char_boundary(MAX_EXCERPT)].to_owned();
        self.updates.push(Update::Menu(Box::new(Menu {
            link,
            image,
            video,
            selected,
            field,
        })));
    }

    fn video_playing(&self, node: NodeId) -> bool {
        self.services
            .borrow()
            .canvases
            .borrow()
            .players
            .get(&node)
            .is_some_and(|p| p.playing)
    }

    fn video_at(&mut self, node: NodeId) -> Option<Video<Navigation>> {
        if self.services.borrow().frames.seat.me != crate::frames::TOP {
            return None;
        }
        let (src, looping, controls, allowed) = self.engine.doc(|d| {
            if d.tag(node) != Some(a::VIDEO) {
                return None;
            }
            let src = d.attr_by_name(node, "src").or_else(|| {
                d.children(node)
                    .filter(|&n| d.tag_name(n) == Some("source"))
                    .find_map(|n| d.attr_by_name(n, "src"))
            });
            let has = |name| d.attr_by_name(node, name).is_some();
            Some((
                src.filter(|s| !s.is_empty() && s.len() <= lean_ipc::act::MAX_URL)
                    .map(str::to_owned),
                has("loop"),
                has("controls"),
                !has("disablepictureinpicture"),
            ))
        })?;
        let source = src
            .and_then(|s| {
                resolve_link_in(
                    &self.page_url,
                    &self.base,
                    &s,
                    self.services.borrow().encoding,
                )
            })
            .filter(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .map(|url| self.lead_to(url, None));
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        self.input.video_menu = Some((token, node));
        let picture = allowed
            && self
                .security
                .asks_as(&lean_js::PermissionAsk::Small(Some(node)))
                .is_some();
        Some(Video {
            token,
            source,
            playing: self.video_playing(node),
            looping,
            controls,
            picture,
        })
    }

    /// The browser never supplies a DOM node. Consume the target once, if it is still there.
    pub(in crate::session) fn video_choice(&mut self, token: u32, action: VideoAction) {
        let Some((_, node)) = self.input.video_menu.take_if(|m| m.0 == token) else {
            return;
        };
        if !self
            .engine
            .doc(|d| d.is_alive(node) && connected(d, node) && d.tag(node) == Some(a::VIDEO))
        {
            return;
        }
        match action {
            VideoAction::Play => {
                let control = if self.video_playing(node) {
                    MediaControl::Pause
                } else {
                    MediaControl::Play
                };
                self.stir(|js| js.media_control(node, control));
            }
            VideoAction::Loop | VideoAction::Controls => {
                let attr = if action == VideoAction::Loop {
                    "loop"
                } else {
                    "controls"
                };
                let enable = self.engine.doc(|d| d.attr_by_name(node, attr).is_none());
                self.set_attr(node, attr, enable.then_some(""));
                if enable && action == VideoAction::Controls {
                    // As for markup with controls and preload=none.
                    self.services
                        .borrow()
                        .canvases
                        .borrow_mut()
                        .players
                        .entry(node)
                        .or_default();
                }
            }
            VideoAction::Picture => {
                if self
                    .engine
                    .doc(|d| d.attr_by_name(node, "disablepictureinpicture").is_some())
                {
                    return;
                }
                let ask = lean_js::PermissionAsk::Small(Some(node));
                let Some(origin) = self.security.asks_as(&ask) else {
                    return;
                };
                let Engine::Live(live) = &mut self.engine else {
                    return;
                };
                if !live.media().has(node) {
                    self.stir(|js| js.media_control(node, MediaControl::Play));
                }
                let wish = crate::security::WantsPermission {
                    number: token | (1 << 31),
                    origin,
                    ask,
                };
                self.note_small(&wish);
                self.updates.push(Update::Permission(Box::new(wish)));
            }
        }
    }

    /// As with a link that opens a new tab.
    fn lead_to(&self, url: Url, referrer: Option<ReferrerPolicy>) -> Navigation {
        let mut to = self.navigation(url, None, referrer, false);
        if let Some(by) = &mut to.initiator {
            by.sandbox = self.security.sandbox_of_popups();
        }
        to
    }

    /// The address of the picture that an element shows, if one could have led there by
    /// a link.
    pub(super) fn image_at(&self, node: NodeId) -> Option<Url> {
        let services = self.services.borrow();
        let src = self.engine.doc(|d| match d.tag(node) {
            Some(a::IMG) => services.pictures.source(node).or_else(|| d.attr_by_name(node, "src")).map(str::to_owned),
            Some(a::INPUT) if forms::input_type(d, node).as_deref() == Some("image") => d.attr_by_name(node, "src").map(str::to_owned),
            _ => None,
        })?;
        resolve_link_in(&self.page_url, &self.base, &src, services.encoding)
    }

    /// The selected text, if the point is on it.
    pub(super) fn selected_at(&mut self, point: (f32, f32)) -> Option<String> {
        let scroll = self.view.borrow().scroll;
        let (x, y) = (point.0 + scroll.0, point.1 + scroll.1);
        let on = |r: &Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        self.selection_marks().iter().any(on).then(|| self.selected_text()).flatten()
    }
}
