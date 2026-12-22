//! The state shared between the runtime and its V8 callbacks.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{Document, NodeId};

use crate::bindings::Templates;
use crate::collections::Collections;
use crate::event_loop::Queues;
use crate::host::JsHost;
use crate::mutation::Mutations;
use crate::node::TreeIndex;
use crate::selector::SelectorList;
use crate::strings::StringCaches;

/// Everything callbacks can reach. Borrow rule: never hold a borrow of a cell
/// while calling into JavaScript.
pub(crate) struct Shared {
    pub state: RefCell<State>,
    pub queues: RefCell<Queues>,
    pub host: RefCell<Box<dyn JsHost>>,
    pub templates: OnceCell<Templates>,
    pub interrupt: OnceCell<v8::IsolateHandle>,
    /// Set to the original heap limit when the limit was hit.
    pub out_of_memory: Cell<Option<usize>>,
    /// `now()` when the document was loaded.
    pub time_origin: Cell<f64>,
}

pub(crate) struct State {
    pub doc: Document,
    pub url: String,
    pub ready_state: &'static str,
    pub user_agent: String,
    pub language: String,
    pub viewport: (u32, u32),
    pub wrappers: WrapperTable,
    pub index: TreeIndex,
    pub mutations: Mutations,
    pub strings: StringCaches,
    pub collections: Collections,
    pub selectors: SelectorCache,
    /// Functions the prelude hands back to native code.
    pub hooks: Hooks,
    /// Detached wrappers that trigger the next collection pass.
    pub collect_at: usize,
}

/// Detached wrappers tolerated before a collection pass is considered.
pub(crate) const MIN_COLLECT: usize = 20_000;

#[derive(Default)]
pub(crate) struct Hooks {
    /// `(name, message) -> DOMException`
    pub dom_exception: Option<v8::Global<v8::Function>>,
    /// `(target, type, bubbles, cancelable)`: dispatches a trusted event.
    pub fire: Option<v8::Global<v8::Function>>,
    /// Settles a `fetch()` promise.
    pub fetch_done: Option<v8::Global<v8::Function>>,
}

impl State {
    pub fn new(doc: Document, url: &str) -> State {
        State {
            doc,
            url: url.to_owned(),
            ready_state: "loading",
            user_agent: String::new(),
            language: String::new(),
            viewport: (0, 0),
            wrappers: WrapperTable::default(),
            index: TreeIndex::default(),
            mutations: Mutations::default(),
            strings: StringCaches::new(),
            collections: Collections::default(),
            selectors: SelectorCache::default(),
            hooks: Hooks::default(),
            collect_at: MIN_COLLECT,
        }
    }
}

const PAGE: usize = 256;
type Page = [Option<v8::Global<v8::Object>>; PAGE];

/// Node -> wrapper object. Pages are allocated when first used, so a large
/// document of which script touches little costs little.
#[derive(Default)]
pub(crate) struct WrapperTable {
    pages: Vec<Option<Box<Page>>>,
    len: usize,
    /// Wrappers whose node is not in the document.
    pub detached: usize,
}

impl WrapperTable {
    #[inline]
    pub fn get(&self, node: NodeId) -> Option<&v8::Global<v8::Object>> {
        let i = node.index();
        self.pages.get(i / PAGE)?.as_ref()?[i % PAGE].as_ref()
    }

    pub fn insert(&mut self, node: NodeId, wrapper: v8::Global<v8::Object>) {
        let i = node.index();
        if self.pages.len() <= i / PAGE {
            self.pages.resize_with(i / PAGE + 1, || None);
        }
        let page = self.pages[i / PAGE].get_or_insert_with(|| Box::new([const { None }; PAGE]));
        self.len += page[i % PAGE].replace(wrapper).is_none() as usize;
    }

    pub fn take(&mut self, node: NodeId) -> Option<v8::Global<v8::Object>> {
        let i = node.index();
        let taken = self.pages.get_mut(i / PAGE)?.as_mut()?[i % PAGE].take();
        self.len -= taken.is_some() as usize;
        taken
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Empties the table and returns what it held.
    pub fn drain(&mut self) -> Vec<v8::Global<v8::Object>> {
        let pages = std::mem::take(&mut self.pages);
        (self.len, self.detached) = (0, 0);
        pages
            .into_iter()
            .flatten()
            .flat_map(|p| p.into_iter().flatten())
            .collect()
    }

    /// Frees pages without wrappers.
    pub fn shrink(&mut self) {
        for page in &mut self.pages {
            if page.as_ref().is_some_and(|p| p.iter().all(Option::is_none)) {
                *page = None;
            }
        }
        while self.pages.last().is_some_and(Option::is_none) {
            self.pages.pop();
        }
        self.pages.shrink_to_fit();
    }

    /// Bytes on the Rust side.
    pub fn bytes(&self) -> usize {
        self.pages.capacity() * std::mem::size_of::<Option<Box<Page>>>()
            + self.pages.iter().flatten().count() * std::mem::size_of::<Page>()
    }
}

/// Parsed selectors by source text.
#[derive(Default)]
pub(crate) struct SelectorCache(HashMap<Box<str>, Rc<SelectorList>>);

impl SelectorCache {
    pub fn get(&mut self, src: &str, doc: &mut Document) -> Result<Rc<SelectorList>, String> {
        if let Some(hit) = self.0.get(src) {
            return Ok(hit.clone());
        }
        let list = Rc::new(crate::selector::parse(src, doc)?);
        if self.0.len() >= 256 {
            self.0.clear();
        }
        if src.len() <= 1024 {
            self.0.insert(src.into(), list.clone());
        }
        Ok(list)
    }

    pub fn clear(&mut self) {
        self.0 = HashMap::new();
    }
}
