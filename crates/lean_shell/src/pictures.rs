//! The pictures of `<img>` elements, as their events see them: what each
//! element asks for, how far that is, and who is to hear of it.
//!
//! There is one table for all that fetch: the driver of the scripts, which
//! sends for what elements ask for, the session, which sends for what the page
//! shows, and the stage that finishes a capture. Whoever wants a file calls
//! [`Pictures::begin`], and sends for it only if nobody else has. Whoever gets
//! one calls [`Pictures::landed`], and all elements that wait for it are told.
//!
//! As in the HTML standard every `<img>` loads, whether it is shown or not and
//! whether it is in the document or not, except in what a `<template>` holds.
//! One with `loading=lazy` only does when the page shows it. Of a file that
//! arrives the header is read; pixels are made by whoever paints them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Atom, Document, NodeId};
use lean_js as js;
use lean_net::Client;
use lean_paint::{ImageId, ImageStore};
use lean_style::{StyleContext, Url};

use crate::images::{self, Asset, Body};
use crate::options::{Budget, LoadOptions};
use crate::page::LoadedImage;
use crate::pool::Job;
use crate::security::{Destination, PageSecurity, RequestMode, SubresourceRequest};
use crate::urls::resolve_url;

/// Elements of one page whose pictures are loaded. Those beyond hear `error`.
const MAX_PICTURES: usize = 100_000;
/// Files that are asked for at once because of elements. The others wait here,
/// where they cost less than as a request.
const MAX_FLYING: usize = 32;
/// Files that no element asks for any more and that the page does not show are
/// kept for the next one up to this many bytes and this many of them.
const LOOSE: (usize, usize) = (8 << 20, 256);
/// Bytes of the files that elements hold and the page does not show, with their
/// names. What comes beyond them fails, as one more than [`MAX_PICTURES`] does.
const MAX_HELD: usize = 256 << 20;

/// A name is there twice, and one with `data:` can be as long as a file.
fn name_bytes(key: &str) -> usize {
    2 * key.len()
}

/// Files that came with CORS can be read where the same without cannot, so both
/// are kept. Those that come from the page itself are the same either way.
/// Another rule of the page decides about those of `<object>` and `<embed>`, so
/// neither answers for the other.
pub(crate) fn key(url: &str, cors: bool, what: Destination) -> String {
    picture_key(url, cors, what, false)
}

fn picture_key(url: &str, cors: bool, what: Destination, embed: bool) -> String {
    let object = match what {
        Destination::Object if embed && (url.starts_with("http:") || url.starts_with("https:")) => "embed ",
        Destination::Object => "object ",
        _ => "",
    };
    let cors = if cors && !(url.starts_with("blob:") || url.starts_with("data:")) { "cors " } else { "" };
    format!("{object}{cors}{url}")
}

/// The same key for layout and for elements waiting for the response.
pub(crate) fn element_key(doc: &Document, node: NodeId, url: &str, what: Destination) -> String {
    picture_key(url, doc.attr(node, a::CROSSORIGIN).is_some(), what, doc.tag(node) == Some(a::EMBED))
}

/// The key of what a request brings.
pub(crate) fn key_of(request: &SubresourceRequest) -> String {
    picture_key(request.url.as_str(), request.mode == RequestMode::Cors, request.destination, request.detail == Some("embed"))
}

/// The URL in a key.
pub(crate) fn url_of(key: &str) -> &str {
    let key = key.strip_prefix("object ").or_else(|| key.strip_prefix("embed ")).unwrap_or(key);
    key.strip_prefix("cors ").unwrap_or(key)
}

/// What an `<img>` asks for.
struct Picture {
    /// See [`key`]. Empty if what it names is no URL.
    key: Rc<str>,
    /// Its pixels per CSS px.
    density: f32,
    state: State,
    /// Only the page can say when it is time, and `load` does not wait for it.
    lazy: bool,
    /// The element has heard of it.
    told: bool,
    how: How,
}

/// What an element says about how to ask, and where it is. Another answer means
/// another request.
#[derive(Clone, Copy, PartialEq, Eq)]
struct How {
    /// 0 without CORS, 2 with cookies.
    cors: u8,
    referrer: u8,
    /// A `<source>` may choose for it.
    in_picture: bool,
}

impl How {
    fn of(doc: &Document, node: NodeId) -> How {
        const POLICIES: [&str; 8] = [
            "no-referrer", "no-referrer-when-downgrade", "same-origin", "origin", "strict-origin", "origin-when-cross-origin",
            "strict-origin-when-cross-origin", "unsafe-url",
        ];
        let referrer = doc.attr_by_name(node, "referrerpolicy").and_then(|v| POLICIES.iter().position(|p| v.eq_ignore_ascii_case(p)));
        How {
            cors: doc.attr(node, a::CROSSORIGIN).map_or(0, |v| 1 + u8::from(v.eq_ignore_ascii_case("use-credentials"))),
            referrer: referrer.map_or(0, |i| i as u8 + 1),
            in_picture: is_in_picture(doc, node),
        }
    }
}

#[derive(Clone, Copy)]
enum State {
    /// `load` or `error` follow.
    Coming,
    Here(LoadedImage),
    Failed,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    /// Nobody has sent for it.
    #[default]
    Idle,
    Flying,
    /// In [`Pictures::by_url`].
    Here,
    Failed,
}

#[derive(Default)]
struct File {
    stage: Stage,
    /// It was sent for because of an element.
    ours: bool,
    /// Elements that ask for it, and those that wait for it. The latter may
    /// have changed their mind.
    users: u32,
    waiting: Vec<NodeId>,
    /// The page shows it.
    used: bool,
    /// What it counts for in [`Pictures::held`].
    cost: usize,
}

/// What the request of an element depends on.
pub(crate) struct Asks<'a> {
    pub doc: &'a Document,
    pub cx: &'a StyleContext<'a>,
    /// The base of its URLs. To find it can take a look at the whole document.
    pub base: &'a dyn Fn() -> Url,
    /// What its `src` means, if nothing else counts.
    pub src: Option<Url>,
}

/// What fetches at once.
pub(crate) struct Loader {
    pub client: Arc<Client>,
    pub budget: Arc<Budget>,
    pub opts: LoadOptions,
}

/// See the [module](self).
#[derive(Default)]
pub(crate) struct Pictures {
    of: HashMap<NodeId, Picture>,
    files: HashMap<Rc<str>, File>,
    /// All that have arrived, by [`key`].
    pub by_url: HashMap<String, LoadedImage>,
    pub loader: Option<Loader>,
    /// A session sends for the files, see [`take_jobs`](Self::take_jobs).
    pub live: bool,
    /// Elements that the parser has made, until somebody looks at them.
    pub found: Vec<NodeId>,
    /// Those of them that load again, even if it is what they have.
    again: HashSet<NodeId>,
    /// Elements whose file is to be sent for, in order.
    queue: VecDeque<NodeId>,
    /// `blob:` files that only the engine knows.
    blobs: Vec<Rc<str>>,
    jobs: Vec<(Asset, Job)>,
    flying: usize,
    /// Elements that know now, with what they had asked for.
    ready: Vec<(NodeId, Rc<str>, bool)>,
    /// Those of [`take_ready`](Self::take_ready) that have not heard of it yet.
    owed: HashMap<NodeId, bool>,
    /// Elements that are one too many, see [`MAX_PICTURES`], until they hear.
    refused: HashSet<NodeId>,
    /// How many hold back the `load` event of the window.
    coming: usize,
    loose: VecDeque<(Rc<str>, usize)>,
    loose_bytes: usize,
    /// Bytes of all that the page does not show.
    held: usize,
    /// Pictures there was no room for.
    dropped: Vec<ImageId>,
    /// When an element asked for something new.
    asked: Option<Instant>,
}

impl Pictures {
    /// Whether pictures are loaded at all. If not, script is told that they
    /// were, so that the page goes on.
    pub fn is_on(&self) -> bool {
        self.loader.as_ref().is_some_and(|l| l.opts.load_images)
    }

    /// Whether nothing is known.
    pub fn is_empty(&self) -> bool {
        self.of.is_empty() && self.found.is_empty() && self.owed.is_empty() && self.refused.is_empty()
    }

    /// Looks what an element asks for now, which may be what it did before.
    pub fn look(&mut self, at: &Asks, node: NodeId) {
        let again = self.again.remove(&node);
        self.ask(at, node, again);
    }

    /// Script has set the `src` or `srcset` of an element, perhaps to what it
    /// was, which loads it again. Returns whether `load` or `error` follow, see
    /// [`JsRuntime::image_done`](js::JsRuntime::image_done).
    pub fn load(&mut self, at: &Asks, node: NodeId, blob: Option<Body>, store: &ImageStore) -> bool {
        let Some(key) = self.ask(at, node, true) else { return false };
        // What a `blob:` URL stands for is gone when script revokes it.
        if url_of(&key).starts_with("blob:") && self.files.get(&key).is_some_and(|f| f.stage == Stage::Idle) {
            let image = blob.and_then(|b| images::add(store, b).ok());
            self.landed(&key, image);
        }
        true
    }

    /// Returns what the element asks for if it is to hear of it.
    fn ask(&mut self, at: &Asks, node: NodeId, again: bool) -> Option<Rc<str>> {
        let doc = at.doc;
        if !self.is_on() {
            return None;
        }
        let shown = match &at.src {
            Some(url) => Some((url.clone(), 1.0, Destination::Image)),
            None => images::shown(doc, node, &(at.base)(), at.cx),
        };
        // With a `src` that is empty or no URL there is an `error`, without any
        // there is nothing.
        if shown.is_none() && doc.attr(node, a::SRC).is_none() && doc.attr(node, a::SRCSET).is_none_or(str::is_empty) {
            self.forget(node);
            return None;
        }
        let (lazy, how) = (is_lazy(doc, node), How::of(doc, node));
        let (key, density) = match shown {
            Some((url, density, what)) => (element_key(doc, node, url.as_str(), what), density),
            None => (String::new(), 1.0),
        };
        if let Some(old) = self.of.get_mut(&node).filter(|p| *p.key == *key) {
            let coming = matches!(old.state, State::Coming);
            old.density = density;
            let again = again || old.how != how;
            old.how = how;
            if coming && old.lazy && !lazy {
                old.lazy = false;
                self.coming += 1;
                self.queue.push_back(node);
            } else if coming && !old.lazy && lazy && self.files.get(&*key).is_some_and(|f| f.stage == Stage::Idle) {
                // It has become one before anybody has sent for it.
                old.lazy = true;
                self.coming -= 1;
            }
            // `src` and `srcset` are set one after the other.
            if coming || !again {
                return again.then(|| old.key.clone());
            }
        }
        self.forget(node);
        let room = MAX_HELD.saturating_sub(self.held);
        if self.of.len() >= MAX_PICTURES || !self.files.contains_key(&*key) && name_bytes(&key) > room {
            let none: Rc<str> = "".into();
            self.refused.insert(node);
            self.ready.push((node, none.clone(), false));
            return again.then_some(none);
        }
        let key = match self.files.get_key_value(&*key) {
            Some((known, _)) => known.clone(),
            None => {
                let (key, cost) = (Rc::<str>::from(&*key), name_bytes(&key));
                self.held += cost;
                self.files.insert(key.clone(), File { cost, ..File::default() });
                key
            }
        };
        let file = self.files.entry(key.clone()).or_default();
        file.users += 1;
        if key.is_empty() {
            file.stage = Stage::Failed;
        } else if again && file.stage == Stage::Failed {
            // Whoever tries once more may have luck.
            file.stage = Stage::Idle;
        }
        let here = self.by_url.get(&*key).copied();
        let state = match file.stage {
            Stage::Here => here.map_or(State::Failed, State::Here),
            Stage::Failed => State::Failed,
            Stage::Idle | Stage::Flying => {
                file.waiting.push(node);
                self.coming += usize::from(!lazy);
                self.asked = Some(Instant::now());
                if file.stage == Stage::Idle && url_of(&key).starts_with("blob:") {
                    self.blobs.push(key.clone());
                } else if !lazy {
                    self.queue.push_back(node);
                }
                State::Coming
            }
        };
        if !matches!(state, State::Coming) {
            self.ready.push((node, key.clone(), matches!(state, State::Here(_))));
        }
        self.of.insert(node, Picture { key: key.clone(), density, state, lazy, told: false, how });
        Some(key)
    }

    /// Script has changed an attribute that makes an element load anew.
    pub fn load_again(&mut self, node: NodeId) {
        if self.of.contains_key(&node) {
            self.again.insert(node);
        }
    }

    /// Whether an element that script has put somewhere has what it needs. Only
    /// a `<picture>` makes a difference, not another base of the document.
    pub fn stays(&self, doc: &Document, node: NodeId) -> bool {
        self.of.get(&node).is_some_and(|p| !p.how.in_picture && !is_in_picture(doc, node))
    }

    /// How far the picture of an element is, if that is known.
    pub fn state(&self, node: NodeId) -> Option<js::ImageState> {
        let picture = self.of.get(&node)?;
        Some(match picture.state {
            State::Coming => js::ImageState::Loading,
            State::Here(_) => js::ImageState::Loaded,
            // One that is no URL fails at once, and nobody is to see that.
            State::Failed if !picture.told => js::ImageState::Loading,
            State::Failed => js::ImageState::Broken,
        })
    }

    /// The URL that an element has chosen.
    pub fn source(&self, node: NodeId) -> Option<&str> {
        self.of.get(&node).map(|p| url_of(&p.key))
    }

    /// The picture of an element.
    pub fn here(&self, node: NodeId) -> Option<LoadedImage> {
        match self.of.get(&node)?.state {
            State::Here(image) => Some(image),
            _ => None,
        }
    }

    /// Its natural size in CSS px.
    pub fn size(&self, node: NodeId) -> Option<(u32, u32)> {
        let image = self.here(node)?;
        let density = self.of.get(&node)?.density;
        let px = |v: u32| (v as f32 / density).round() as u32;
        Some((px(image.width), px(image.height)))
    }

    /// The element is gone, or asks for something else.
    pub fn forget(&mut self, node: NodeId) {
        // Another node can have this id before the event is there.
        self.owed.remove(&node);
        self.refused.remove(&node);
        self.again.remove(&node);
        let Some(p) = self.of.remove(&node) else { return };
        self.coming -= usize::from(matches!(p.state, State::Coming) && !p.lazy);
        let Some(file) = self.files.get_mut(&p.key) else { return };
        file.users -= 1;
        if file.users == 0 {
            // Such as those of a page that makes one element after the other.
            file.waiting = Vec::new();
            self.release(&p.key);
        }
    }

    /// Nobody asks for a file any more.
    fn release(&mut self, key: &Rc<str>) {
        let Some(file) = self.files.get(key) else { return };
        match file.stage {
            Stage::Idle | Stage::Failed if !file.used => {
                self.held -= file.cost;
                self.files.remove(key);
            }
            Stage::Here if !file.used => {
                let bytes = self.by_url.get(&**key).map_or(0, |i| i.bytes) + name_bytes(key);
                self.loose_bytes += bytes;
                self.loose.push_back((key.clone(), bytes));
            }
            _ => {}
        }
    }

    /// The files of elements that are gone, but for the last ones, and those
    /// that there was no room for.
    pub fn take_loose(&mut self) -> Vec<ImageId> {
        let mut out = std::mem::take(&mut self.dropped);
        while self.loose_bytes > LOOSE.0 || self.loose.len() > LOOSE.1 {
            let Some((key, bytes)) = self.loose.pop_front() else { break };
            self.loose_bytes -= bytes;
            // It may have found somebody meanwhile, or be listed twice.
            if self.files.get(&key).is_some_and(|f| f.users == 0 && f.stage == Stage::Here && !f.used) {
                self.held -= self.files.remove(&key).map_or(0, |f| f.cost);
                out.extend(self.by_url.remove(&*key).map(|i| i.id));
            }
        }
        out
    }

    /// Somebody wants to show a file. Returns whether to send for it: nobody
    /// has, and it is neither here nor known not to come.
    pub fn begin(&mut self, key: &str) -> bool {
        let file = match self.files.get_mut(key) {
            Some(file) => file,
            None => self.files.entry(key.into()).or_default(),
        };
        file.used = true;
        self.held -= std::mem::take(&mut file.cost);
        let new = file.stage == Stage::Idle;
        if new {
            file.stage = Stage::Flying;
        }
        new
    }

    /// Whether a file is under way.
    pub fn flies(&self, key: &str) -> bool {
        self.files.get(key).is_some_and(|f| f.stage == Stage::Flying)
    }

    /// A file is here, or will not come.
    pub fn landed(&mut self, key: &str, mut image: Option<LoadedImage>) {
        if !self.files.contains_key(key) {
            self.held += name_bytes(key);
            self.files.insert(key.into(), File { cost: name_bytes(key), ..File::default() });
        }
        let mut full = false;
        if let (Some(new), Some(file)) = (image, self.files.get_mut(key)) {
            // What is in the table already is shown, or was counted.
            let known = self.by_url.contains_key(key);
            full = !file.used && !known && new.bytes > MAX_HELD.saturating_sub(self.held);
            if full {
                self.dropped.push(new.id);
                image = None;
            } else {
                if !file.used && !known {
                    file.cost += new.bytes;
                    self.held += new.bytes;
                }
                self.by_url.insert(key.to_owned(), new);
            }
        }
        let Some((key, _)) = self.files.get_key_value(key) else { return };
        let key = key.clone();
        let Some(file) = self.files.get_mut(&key) else { return };
        self.flying -= usize::from(std::mem::take(&mut file.ours));
        file.stage = match image {
            Some(_) => Stage::Here,
            // The page can still show it.
            None if full => Stage::Idle,
            None => Stage::Failed,
        };
        let gone = file.users == 0;
        for node in std::mem::take(&mut file.waiting) {
            let Some(p) = self.of.get_mut(&node).filter(|p| p.key == key && matches!(p.state, State::Coming)) else { continue };
            p.state = image.map_or(State::Failed, State::Here);
            self.coming -= usize::from(!p.lazy);
            self.ready.push((node, key.clone(), image.is_some()));
        }
        if gone {
            self.release(&key);
        }
    }

    /// Those of `load_images` in the budget have come to an end: what is not
    /// here and not `under way` any more will not come.
    pub fn settle(&mut self, under_way: impl Fn(&str) -> bool) {
        let over = |(key, f): (&Rc<str>, &File)| (f.stage == Stage::Flying && !under_way(key)).then(|| key.clone());
        let over: Vec<_> = self.files.iter().filter_map(over).collect();
        for key in over {
            let image = self.by_url.get(&*key).copied();
            self.landed(&key, image);
        }
        // Some are here that nobody had begun.
        let new = |(key, f): (&Rc<str>, &File)| (f.stage == Stage::Idle).then(|| self.by_url.get(&**key).map(|i| (key.clone(), *i)))?;
        let new: Vec<_> = self.files.iter().filter_map(new).collect();
        for (key, image) in new {
            self.landed(&key, Some(image));
        }
    }

    /// The keys of those that did not come.
    pub fn failed(&self) -> impl Iterator<Item = String> + '_ {
        self.files.iter().filter(|(_, f)| f.stage == Stage::Failed).map(|(k, _)| k.to_string())
    }

    /// Whether a file is known not to come.
    pub fn has_failed(&self, key: &str) -> bool {
        self.files.get(key).is_some_and(|f| f.stage == Stage::Failed)
    }

    /// The elements that ask for a file, with its pixels per CSS px.
    pub fn users(&self, key: &str) -> Vec<(NodeId, f32)> {
        self.of.iter().filter(|(_, p)| *p.key == *key).map(|(n, p)| (*n, p.density)).collect()
    }

    /// The `blob:` URLs that elements ask for and nobody has looked up yet.
    pub fn take_blobs(&mut self) -> Vec<Rc<str>> {
        let mut blobs = std::mem::take(&mut self.blobs);
        blobs.retain(|key| self.files.get(key).is_some_and(|f| f.stage == Stage::Idle));
        blobs
    }

    /// Makes the requests for the next files. What the page may not ask for
    /// fails.
    pub fn send(&mut self, doc: &Document, may: impl Fn(&Url) -> bool) {
        while self.flying < MAX_FLYING {
            let Some(node) = self.queue.pop_front() else { break };
            let Some(p) = self.of.get(&node).filter(|p| matches!(p.state, State::Coming) && !p.lazy) else { continue };
            let key = p.key.clone();
            let Some(file) = self.files.get_mut(&key).filter(|f| f.stage == Stage::Idle) else { continue };
            let Some(opts) = self.loader.as_ref().map(|l| &l.opts) else { break };
            match Url::parse(url_of(&key)).ok().filter(&may) {
                Some(url) => {
                    (file.stage, file.ours) = (Stage::Flying, true);
                    self.flying += 1;
                    let what = match doc.tag(node) {
                        Some(a::OBJECT | a::EMBED) => Destination::Object,
                        _ => Destination::Image,
                    };
                    self.jobs.push(images::image_job(SubresourceRequest::of_element(url, what, doc, node), opts));
                }
                None => self.landed(&key, None),
            }
        }
    }

    /// The requests since the last call, for the session or the stage that has
    /// the fetcher.
    pub fn take_jobs(&mut self) -> Vec<(Asset, Job)> {
        std::mem::take(&mut self.jobs)
    }

    /// The elements that are to hear `load` or `error` now.
    pub fn take_ready(&mut self) -> Vec<(NodeId, bool)> {
        let ready = std::mem::take(&mut self.ready);
        let mut still = |(node, key, _): &(NodeId, Rc<str>, bool)| match self.of.get_mut(node) {
            Some(p) => {
                p.told |= p.key == *key;
                p.key == *key
            }
            None => key.is_empty() && self.refused.remove(node),
        };
        // Whoever asks twice at once for what is here hears of it once.
        let mut heard = HashSet::with_capacity(ready.len());
        let new = |(node, key, loaded)| (still(&(node, key, loaded)) && heard.insert(node)).then_some((node, loaded));
        let ready: Vec<_> = ready.into_iter().filter_map(new).collect();
        self.owed.extend(ready.iter().copied());
        ready
    }

    /// What an element is to hear now that it is its turn. `None` if it is gone
    /// since [`take_ready`](Self::take_ready), asks for something else, or has
    /// heard of it.
    pub fn owes(&mut self, node: NodeId) -> Option<bool> {
        self.owed.remove(&node)
    }

    /// Whether there is something for the driver to do.
    pub fn has_news(&self) -> bool {
        !(self.found.is_empty() && self.ready.is_empty() && self.blobs.is_empty())
            || self.flying < MAX_FLYING && !self.queue.is_empty()
    }

    /// Whether some hold back the `load` event.
    pub fn is_waiting(&self) -> bool {
        self.coming > 0
    }

    /// The same if an element has asked for one within this time.
    pub fn is_waiting_since(&self, most: Duration) -> bool {
        self.coming > 0 && self.asked.is_some_and(|at| at.elapsed() < most)
    }
}

pub(crate) fn is_lazy(doc: &Document, node: NodeId) -> bool {
    doc.attr(node, a::LOADING).is_some_and(|l| l.trim().eq_ignore_ascii_case("lazy"))
}

/// The key of the picture that an element shows.
pub(crate) fn shown(doc: &Document, node: NodeId, base: &Url, cx: &StyleContext) -> Option<String> {
    let (url, _, what) = images::shown(doc, node, base, cx)?;
    Some(element_key(doc, node, url.as_str(), what))
}

fn is_in_picture(doc: &Document, node: NodeId) -> bool {
    doc.parent(node).is_some_and(|p| doc.tag(p) == Some(a::PICTURE))
}

/// The attributes that can mean another picture.
pub(crate) fn counts(doc: &Document, element: NodeId, name: Atom) -> bool {
    matches!(doc.tag(element), Some(a::IMG | a::SOURCE))
        && matches!(doc.atom_str(name), "src" | "srcset" | "sizes" | "crossorigin" | "referrerpolicy" | "loading" | "media" | "type")
}

/// Has the page's own rules about addresses, before those of the request.
pub(crate) fn may_ask(page: &PageSecurity, to: &Url) -> bool {
    match to.scheme() {
        "http" | "https" | "data" => true,
        "file" => page.url().scheme() == "file",
        _ => false,
    }
}

/// The `<img>` elements in what script has inserted. A tree that is put together
/// piece by piece is in the changes once for each piece, so what was `seen` is
/// not entered again.
pub(crate) fn within(doc: &Document, node: NodeId, seen: &mut HashSet<NodeId>, out: &mut Vec<NodeId>) {
    let mut open = vec![node];
    while let Some(node) = open.pop() {
        let shadow = doc.shadow_root(node);
        if shadow.is_some() || doc.first_child(node).is_some() {
            if !seen.insert(node) {
                continue;
            }
            let from = open.len();
            open.extend(doc.children(node));
            open[from..].reverse();
            open.extend(shadow);
        }
        if doc.tag(node) == Some(a::IMG) {
            out.push(node);
        }
    }
}

/// What the `src` of an element means, which script has set, if neither a
/// `srcset` nor a `<picture>` can choose something else.
pub(crate) fn plain(doc: &Document, node: NodeId, src: &str) -> Option<Url> {
    let alone = doc.attr(node, a::SRCSET).is_none() && doc.parent(node).is_none_or(|p| doc.tag(p) != Some(a::PICTURE));
    if alone { resolve_url(None, src) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Elements hold files up to a limit, names count, and all of it is given
    /// back. What the page shows does not count.
    #[test]
    fn files_of_elements_have_a_limit() {
        let html = "<img>".repeat(8);
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let nodes: Vec<_> = doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::IMG)).collect();
        let cx = StyleContext::new(1000.0, 800.0);
        let base = || Url::parse("https://a.test/").unwrap();
        let store = ImageStore::new(1 << 20);
        let opts = LoadOptions::default();
        let budget = Arc::new(Budget::new(&opts, Instant::now()));
        let mut p = Pictures { loader: Some(Loader { client: Arc::new(Client::new(Default::default())), budget, opts }), ..Pictures::default() };
        let file = |bytes| {
            let id = store.add(&b"<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'/>"[..]).unwrap();
            LoadedImage { id, width: 1, height: 1, bytes, readable: true }
        };
        let url = |i: usize| format!("https://a.test/{i}");
        let ask = |p: &mut Pictures, i: usize, url: &str| p.load(&Asks { doc: &doc, cx: &cx, base: &base, src: Url::parse(url).ok() }, nodes[i], None, &store);
        for i in 0..4 {
            assert!(ask(&mut p, i, &url(i)));
            p.landed(&url(i), Some(file(100 << 20)));
        }
        let ready: Vec<_> = p.take_ready().into_iter().map(|r| r.1).collect();
        assert_eq!(ready, [true, true, false, false]);
        assert_eq!(p.take_loose().len(), 2);
        // It can still be shown.
        assert!(p.begin(&url(2)));
        p.landed(&url(2), Some(file(100 << 20)));
        assert!(p.by_url.contains_key(&url(2)));
        // A name that is longer than the room fails at once.
        ask(&mut p, 5, &format!("data:image/png,{}", "x".repeat(40 << 20)));
        assert_eq!(p.take_ready().iter().map(|r| r.1).collect::<Vec<_>>(), [false]);
        for &n in &nodes {
            p.forget(n);
        }
        p.take_loose();
        // The last one of those that nobody asks for may stay.
        assert!(p.held <= LOOSE.0, "{}", p.held);
        assert_eq!(p.by_url.len(), 1, "but for what is shown");
    }

    /// Nobody hears what was meant for a node that is gone.
    #[test]
    fn who_is_gone_is_owed_nothing() {
        let mut p = Pictures::default();
        let doc = lean_dom::parse_html(b"<img><img>", None);
        let nodes: Vec<_> = doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::IMG)).collect();
        for &n in &nodes {
            p.refused.insert(n);
            p.ready.push((n, "".into(), false));
        }
        assert_eq!(p.take_ready().len(), 2);
        p.forget(nodes[0]);
        assert_eq!((p.owes(nodes[0]), p.owes(nodes[1]), p.owes(nodes[1])), (None, Some(false), None));
    }
}
