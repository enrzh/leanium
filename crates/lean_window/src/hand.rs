//! Input and what a page wants, between the types of the engine and those of
//! the messages to a page process. Both processes use this.

use lean_dom::NodeId;
use lean_ipc::access::MAX_WORD;
use lean_ipc::favor::Picked;
use lean_ipc::act::{Act, Field, Key as WireKey, Tell, MAX_PASTE, MAX_TITLE, MAX_URL};
use lean_ipc::fresh::NewField;
use lean_ipc::frame_want::{FIRST, UNKNOWN};
use lean_ipc::secret::{MAX_NAME, MAX_PASSWORD};
use lean_shell::security::{PermissionAsk, ReferrerPolicy};
use lean_shell::session::{Command, Cursor, Key, Listens, LoginField, Mods, MouseKind, Navigation, PickedFile, Update};

/// The number by which the browser knows the document that leads somewhere.
pub(crate) fn led_by(to: &Navigation) -> u32 {
    to.initiator.as_ref().map_or(FIRST, |by| by.document.unwrap_or(UNKNOWN))
}

/// The browser has already decided who leads there. Only withhold more.
pub(crate) fn restrict_referrer(to: &mut Navigation, no_referrer: bool) {
    if no_referrer && to.post.is_none() {
        if let Some(by) = &mut to.initiator {
            by.referrer_policy = ReferrerPolicy::NoReferrer;
        }
    }
}

/// The pointers, in the order of [`Cursor`].
const CURSORS: [Cursor; 36] = {
    use Cursor::*;
    [
        Auto, Default, None, ContextMenu, Help, Pointer, Progress, Wait, Cell, Crosshair, Text, VerticalText, Alias, Copy, Move,
        NoDrop, NotAllowed, Grab, Grabbing, EResize, NResize, NeResize, NwResize, SResize, SeResize, SwResize, WResize, EwResize,
        NsResize, NeswResize, NwseResize, ColResize, RowResize, AllScroll, ZoomIn, ZoomOut,
    ]
};

/// The pointer of this number.
pub fn cursor(number: u8) -> Cursor {
    CURSORS.get(usize::from(number)).copied().unwrap_or(Cursor::Default)
}

fn bits(mods: Mods) -> u8 {
    u8::from(mods.shift) | u8::from(mods.ctrl) << 1 | u8::from(mods.alt) << 2 | u8::from(mods.meta) << 3
}

fn mods(bits: u8) -> Mods {
    Mods { shift: bits & 1 != 0, ctrl: bits & 2 != 0, alt: bits & 4 != 0, meta: bits & 8 != 0 }
}

const NAMED: [Key; 17] = [
    Key::Enter, Key::Escape, Key::Tab, Key::Backspace, Key::Delete, Key::Left, Key::Right, Key::Up, Key::Down, Key::Home,
    Key::End, Key::PageUp, Key::PageDown, Key::Shift, Key::Control, Key::Alt, Key::Meta,
];

fn key_out(key: &Key) -> WireKey {
    let (code, f, text) = match key {
        Key::Text(text) => (0, 0, text.clone()),
        Key::F(n) => (1, *n, String::new()),
        other => (NAMED.iter().position(|k| k == other).map_or(3, |i| i as u8 + 2), 0, String::new()),
    };
    WireKey { code, f, text }
}

fn key_in(key: WireKey) -> Key {
    match key.code {
        0 => Key::Text(key.text),
        1 => Key::F(key.f),
        code => NAMED.get(usize::from(code.saturating_sub(2))).cloned().unwrap_or(Key::Escape),
    }
}

/// What the page process is told of a command; `None` for those that go another
/// way or not at all.
pub fn act(command: &Command) -> Option<Act> {
    Some(match command {
        Command::Mouse { kind, point, mods } => {
            let (kind, button) = match *kind {
                MouseKind::Move => (0, 0),
                MouseKind::Leave => (1, 0),
                MouseKind::Down(button) => (2, button),
                MouseKind::Up(button) => (3, button),
                MouseKind::Push => (4, 0),
            };
            Act::Mouse { kind, button, point: *point, mods: bits(*mods) }
        }
        Command::Wheel { point, delta, mods, notched } => Act::Wheel { point: *point, delta: *delta, mods: bits(*mods), notched: *notched },
        Command::Key { key, mods, down, paste } => Act::Key { key: key_out(key), mods: bits(*mods), down: *down, paste: paste.clone() },
        Command::Compose { text, caret, done, acts } => {
            Act::Compose { text: text.clone(), caret: caret.and_then(|c| u32::try_from(c).ok()), done: *done, acts: *acts }
        }
        Command::Scroll(x, y) => Act::Scroll(*x, *y),
        Command::Visible(on) => Act::Visible(*on),
        Command::WindowMessage(k, o, t, d) => Act::WindowMessage(k.clone(), o.clone(), t.clone(), d.clone()),
        Command::DarkMode(on) => Act::DarkMode(*on),
        Command::ReduceMotion(on) => Act::ReduceMotion(*on),
        Command::Covered(on) => Act::Covered(*on),
        Command::Eval(source) => Act::Eval(source.clone()),
        Command::Watch(on) => Act::Watch(*on),
        // A part of it would be of no use.
        Command::Extension(text) if text.len() <= MAX_PASTE => Act::Extension(text.clone()),
        Command::ExtensionIn { frame, text } if text.len() <= MAX_PASTE => Act::ExtensionIn { frame: *frame, text: text.clone() },
        Command::Contains(what) => Act::Contains(what.clone()),
        Command::Leave => Act::Leave,
        Command::Travel { url, state } => Act::Travel { url: url.clone(), state: *state },
        Command::Fragment(fragment) => Act::Fragment(fragment.clone()),
        Command::Permission { number, answer } => Act::Permission { number: *number, answer: answer.clone() },
        Command::FillAddress(field, address) => Act::FillAddress(*field, address.clone()),
        Command::Fill { field, name, password } if name.len() <= MAX_NAME && password.expose().len() <= MAX_PASSWORD => {
            Act::Fill { field: *field, name: name.clone(), password: password.clone() }
        }
        Command::FillNew { field, password } if password.expose().len() <= MAX_PASSWORD => {
            Act::FillNew { field: *field, password: password.clone() }
        }
        Command::Access(on) => Act::Access(*on),
        Command::Touch(node, touch) => Act::Touch(*node, *touch),
        Command::Enter(node, text) if text.len() <= MAX_PASTE => Act::Enter { node: *node, text: text.clone() },
        Command::Service(old, text) if text.len() <= lean_ipc::favor::SERVICE_LIMIT && old.text.len() <= lean_ipc::favor::SERVICE_LIMIT => {
            Act::Service(old.clone(), text.clone())
        }
        Command::Spell(on) => Act::Spell(*on),
        Command::Paste { key, mods, text, html, files } => {
            let (key, mods, text) = (key_out(key), bits(*mods), text.clone());
            if text.len() <= MAX_PASTE && html.len() <= MAX_PASTE {
                Act::Paste { key, mods, text, html: html.clone(), files: files.clone() }
            } else {
                Act::Key { key, mods, down: true, paste: Some(text) }
            }
        }
        // Only files that the page may know already have a number.
        Command::Drag { drag, mods, files } => {
            let told = |f: &PickedFile| Some(Picked { number: f.number()?, name: f.within().map_or_else(|| f.name(), str::to_owned), size: f.size().unwrap_or(0), modified: f.modified_ms() });
            Act::Drag { drag: (**drag).clone(), mods: bits(*mods), files: files.iter().filter_map(told).collect() }
        }
        Command::Look { scale, left, top } => Act::Look { scale: *scale, left: *left, top: *top },
        Command::Block((x, y)) => Act::Block(*x, *y),
        Command::Stage(what) => Act::Stage(*what),
        Command::Video(token, action) => Act::Video(*token, *action),
        Command::Respell(word) if word.len() <= MAX_WORD => Act::Respell(word.clone()),
        _ => return None,
    })
}

/// The command of what the browser has told.
pub fn command(act: Act) -> Command {
    match act {
        Act::Mouse { kind, button, point, mods: m } => {
            let kind = match kind {
                0 => MouseKind::Move,
                2 => MouseKind::Down(button),
                3 => MouseKind::Up(button),
                4 => MouseKind::Push,
                _ => MouseKind::Leave,
            };
            Command::Mouse { kind, point, mods: mods(m) }
        }
        Act::Wheel { point, delta, mods: m, notched } => Command::Wheel { point, delta, mods: mods(m), notched },
        Act::Key { key, mods: m, down, paste } => Command::Key { key: key_in(key), mods: mods(m), down, paste },
        Act::Compose { text, caret, done, acts } => {
            // Where the engine can cut the text.
            let caret = caret.map(|c| text.floor_char_boundary(c as usize));
            Command::Compose { text, caret, done, acts }
        }
        Act::Scroll(x, y) => Command::Scroll(x, y),
        Act::Visible(on) => Command::Visible(on),
        Act::WindowMessage(k, o, t, d) => Command::WindowMessage(k, o, t, d),
        Act::DarkMode(on) => Command::DarkMode(on),
        Act::ReduceMotion(on) => Command::ReduceMotion(on),
        Act::Covered(on) => Command::Covered(on),
        Act::Eval(source) => Command::Eval(source),
        Act::Extension(text) => Command::Extension(text),
        Act::ExtensionIn { frame, text } => Command::ExtensionIn { frame, text },
        Act::Watch(on) => Command::Watch(on),
        Act::Contains(what) => Command::Contains(what),
        Act::Leave => Command::Leave,
        Act::Travel { url, state } => Command::Travel { url, state },
        Act::Fragment(fragment) => Command::Fragment(fragment),
        Act::FillAddress(field, address) => Command::FillAddress(field, address),
        Act::Fill { field, name, password } => Command::Fill { field, name, password },
        Act::FillNew { field, password } => Command::FillNew { field, password },
        Act::Permission { number, answer } => Command::Permission { number, answer },
        Act::Access(on) => Command::Access(on),
        Act::Touch(node, touch) => Command::Touch(node, touch),
        Act::Enter { node, text } => Command::Enter(node, text),
        Act::Service(old, text) => Command::Service(old, text),
        Act::Spell(on) => Command::Spell(on),
        Act::Video(token, action) => Command::Video(token, action),
        Act::Respell(word) => Command::Respell(word),
        Act::Stage(what) => Command::Stage(what),
        Act::Look { scale, left, top } => Command::Look { scale, left, top },
        Act::Block(x, y) => Command::Block((x, y)),
        Act::Paste { key, mods: m, text, html, files } => Command::Paste { key: key_in(key), mods: mods(m), text, html, files },
        Act::Drag { drag, mods: m, files } => {
            let files = files.into_iter().map(|f| PickedFile::handed(f.number, f.name, f.size, f.modified)).collect();
            Command::Drag { drag: Box::new(drag), mods: mods(m), files }
        }
    }
}

/// What [`Tell::Permission`] is for.
pub(crate) fn asked(what: u8, title: String, body: String) -> PermissionAsk {
    match what {
        0 => PermissionAsk::ReadClipboard,
        1 => PermissionAsk::Notifications,
        3 => PermissionAsk::WriteClipboard(body),
        4 | 5 => PermissionAsk::StayAwake(what == 4),
        6 => PermissionAsk::Place,
        7 => PermissionAsk::Files(body),
        // Which film it is only the page has to know.
        8 => PermissionAsk::Small(Some(NodeId::DOCUMENT)),
        9 => PermissionAsk::Small(None),
        10 => PermissionAsk::Share(body),
        11 => PermissionAsk::Pointer(Some(NodeId::DOCUMENT)),
        12 => PermissionAsk::Pointer(None),
        17 => PermissionAsk::Screen,
        18 => PermissionAsk::ReadRich,
        19 => PermissionAsk::WriteRich(body),
        20 => PermissionAsk::CloseNotice,
        21 => PermissionAsk::MenuPicture(NodeId::DOCUMENT, title.parse().unwrap_or(0)),
        22 | 23 => PermissionAsk::SecurityKey { by: title.parse().unwrap_or(UNKNOWN), cross: false, create: what == 22, options: Some(body) },
        24 => PermissionAsk::SecurityKey { by: title.parse().unwrap_or(UNKNOWN), cross: false, create: false, options: None },
        13..=16 => PermissionAsk::Capture { sound: (what - 13) & 1 != 0, pictures: what >= 15 },
        _ => PermissionAsk::Notify { title, body },
    }
}

/// The bits of [`Tell::Listens`].
pub fn listens(bits: u8) -> Listens {
    let has = |bit: u8| bits & 1 << bit != 0;
    Listens { keys: has(0), wheel: has(1), blocking_wheel: has(2), editing: has(3), unload: has(4), no_pinch: has(5), no_swipe: has(6), no_bounce: has(7) }
}

fn field_out(f: &LoginField) -> Field {
    Field { number: f.number, area: [f.rect.x, f.rect.y, f.rect.width, f.rect.height], fixed: f.fixed, led: f.led }
}

/// What the browser is told of an update; `None` for what a page in a process of
/// its own cannot ask for.
pub fn tell(update: Update) -> Option<Tell> {
    Some(match update {
        Update::Listens(l) => Tell::Listens(
            [l.keys, l.wheel, l.blocking_wheel, l.editing, l.unload, l.no_pinch, l.no_swipe, l.no_bounce]
                .into_iter()
                .rev()
                .fold(0, |bits, on| bits << 1 | u8::from(on)),
        ),
        Update::Title(title) => Tell::Title(title),
        Update::Hover { cursor, link } => {
            Tell::Hover { cursor: CURSORS.iter().position(|c| *c == cursor).map_or(1, |i| i as u8), link }
        }
        Update::ScrollTo(x, y) => Tell::ScrollTo(x, y),
        Update::KeyDefault(..) => Tell::KeyDefault,
        Update::WheelDefault { .. } => Tell::WheelDefault,
        Update::Clipboard(text) => Tell::Clipboard(text),
        Update::Copied(both) => Tell::Copied { text: both.0, html: both.1 },
        Update::Menu(menu) => {
            // All of it is in one document.
            let by = menu
                .link
                .as_ref()
                .or(menu.image.as_ref())
                .or_else(|| menu.video.as_ref()?.source.as_ref())
                .map_or(FIRST, led_by);
            let url = |to: Option<Navigation>| to.map(|t| t.url);
            Tell::Menu {
                video: menu.video.map(|v| v.map(|t| Some(t.url))),
                link: url(menu.link),
                image: url(menu.image),
                selected: menu.selected,
                field: menu.field,
                by,
            }
        }
        Update::Evaluated(result) => Tell::Evaluated(result),
        Update::Console(line) => Tell::Console(line),
        Update::Extension(text) if text.len() <= MAX_PASTE => Tell::Extension(text),
        Update::ExtensionIn(said) if said.text.len() <= MAX_PASTE => {
            Tell::ExtensionIn { frame: said.frame, parent: said.parent, document: said.document, gone: said.gone, text: said.text }
        }
        Update::Contains(yes) => Tell::Contains(yes),
        Update::Block(area) => Tell::Block(area.map(|r| [r.x, r.y, r.width, r.height])),
        Update::Leave(yes) => Tell::Leave(yes),
        Update::Permission(wish) => {
            let (what, title, body) = match wish.ask {
                PermissionAsk::ReadRich => (18, String::new(), String::new()),
                PermissionAsk::WriteRich(body) => (19, String::new(), body),
                PermissionAsk::ReadClipboard => (0, String::new(), String::new()),
                PermissionAsk::Notifications => (1, String::new(), String::new()),
                PermissionAsk::Notify { title, body } => (2, title, body),
                PermissionAsk::WriteClipboard(text) => (3, String::new(), text),
                PermissionAsk::Place => (6, String::new(), String::new()),
                PermissionAsk::Files(text) => (7, String::new(), text),
                PermissionAsk::Small(film) => (if film.is_some() { 8 } else { 9 }, String::new(), String::new()),
                PermissionAsk::Share(text) => (10, String::new(), text),
                PermissionAsk::Pointer(element) => (if element.is_some() { 11 } else { 12 }, String::new(), String::new()),
                PermissionAsk::StayAwake(on) => (if on { 4 } else { 5 }, String::new(), String::new()),
                PermissionAsk::Capture { sound, pictures } => (13 + u8::from(sound) + 2 * u8::from(pictures), String::new(), String::new()),
                PermissionAsk::SecurityKey { by, create, options: Some(text), .. } => (if create { 22 } else { 23 }, by.to_string(), text),
                PermissionAsk::SecurityKey { by, options: None, .. } => (24, by.to_string(), String::new()),
                PermissionAsk::Screen => (17, String::new(), String::new()),
                PermissionAsk::CloseNotice => (20, String::new(), String::new()),
                PermissionAsk::MenuPicture(_, ticket) => (21, ticket.to_string(), String::new()),
            };
            Tell::Permission { number: wish.number, what, title, body }
        }
        // Whose they are the browser knows itself.
        Update::Address(_, address) => Tell::Address(address),
        Update::AddressField(field) => Tell::AddressField(field.map(|f| field_out(&f))),
        Update::Login(l) if l.name.len() <= MAX_NAME && l.password.expose().len() <= MAX_PASSWORD => {
            Tell::Login { name: l.name, password: l.password }
        }
        Update::LoginField(field) => Tell::LoginField(field.map(|f| field_out(&f))),
        Update::NewPassword(new) => {
            Tell::NewField(new.map(|n| Box::new(NewField { field: field_out(&n.field), sure: n.sure, rules: n.rules })))
        }
        Update::Words(words) => Tell::Words(words.map(|w| *w)),
        Update::Playing(playing) => Tell::Playing(playing.map(|p| *p)),
        Update::Film(film) => Tell::Film(*film),
        Update::Outside { to, .. } => Tell::Outside { by: led_by(&to), url: to.url },
        Update::Drag(start) => Tell::Drag(*start),
        Update::DragTold { effect, dropped } => Tell::DragTold { effect, dropped },
        // Files are not to be saved or sent from here.
        Update::Navigate { to, new_tab, replace } => {
            if to.download.is_some() || to.url.len() > MAX_URL {
                return None;
            }
            let by = led_by(&to);
            let post = match to.post {
                Some(body) if !body.files.is_empty() || body.bytes.len() > MAX_PASTE || body.kind.len() > MAX_TITLE => return None,
                body => body.map(|b| (b.kind, b.bytes)),
            };
            let form = to.initiator.as_ref().is_some_and(|by| by.form.is_some());
            let no_referrer = new_tab && to.initiator.as_ref().is_some_and(|i| i.referrer_policy == ReferrerPolicy::NoReferrer);
            Tell::Navigate { url: to.url, post, form, new_tab, replace, refresh: to.refreshes > 0, by, no_referrer }
        }
        Update::Reload(_) => Tell::Reload,
        Update::Travel(delta) => Tell::Travel(delta),
        Update::SameDocument { url, state, push } if url.len() <= MAX_URL => Tell::SameDocument { url, state, push },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_shell::security::WantsPermission;

    #[test]
    fn wishes_to_see_and_hear_come_back_as_they_were() {
        let all = [(true, false), (false, true), (true, true)].map(|(sound, pictures)| PermissionAsk::Capture { sound, pictures });
        for ask in all.into_iter().chain([
            PermissionAsk::Screen,
            PermissionAsk::ReadRich,
            PermissionAsk::WriteRich("item".into()),
            PermissionAsk::CloseNotice,
            PermissionAsk::MenuPicture(NodeId::DOCUMENT, 42),
            PermissionAsk::SecurityKey { by: 42, cross: false, create: true, options: Some("{}".into()) },
            PermissionAsk::SecurityKey { by: 42, cross: false, create: false, options: Some("{}".into()) },
            PermissionAsk::SecurityKey { by: 42, cross: false, create: false, options: None },
        ]) {
            let wish = WantsPermission { number: 1, origin: String::new(), ask: ask.clone() };
            let Some(Tell::Permission { what, title, body, .. }) = tell(Update::Permission(Box::new(wish))) else { panic!("no word") };
            assert_eq!(asked(what, title, body), ask);
        }
    }
}
