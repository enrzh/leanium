//! What V8's code cache saves on the scripts of a real page.
//!
//!     cargo run --release -p lean_js --example codecache -- <dir> <page url> [rounds]
//!
//! `<dir>` holds `index.html` and what the page loads, each file named by the
//! FNV hash of its URL. URLs without a file are printed, to be fetched.

#[macro_use]
#[path = "../tests/common/free.rs"]
mod free;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_js::{
    script_kind, CodeCache, CodeCacheKey, FetchRequest, JsConfig, JsHost, JsRuntime, LogLevel,
    ResourceKind, ScriptKind,
};

#[derive(Default)]
struct Store {
    /// `None` until a cache is there.
    caches: HashMap<CodeCacheKey, Option<Arc<[u8]>>>,
    on: bool,
    fetches: Vec<u32>,
    now: f64,
}

struct Host(Rc<RefCell<Store>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, error: &lean_js::JsError) {
        if std::env::var_os("SHOW_ERRORS").is_some() {
            println!("  {}", error.message.chars().take(150).collect::<String>());
        }
    }
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        self.0.borrow_mut().fetches.push(request.id);
        Ok(())
    }
    fn now(&mut self) -> f64 {
        self.0.borrow().now
    }
    fn keeps_code_cache(&mut self) -> bool {
        self.0.borrow().on
    }
    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        match self.0.borrow_mut().caches.entry(*key).or_default() {
            Some(bytes) => CodeCache::Bytes(bytes.clone()),
            None => CodeCache::Wanted,
        }
    }
    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        self.0.borrow_mut().caches.insert(*key, Some(bytes.into()));
    }
}

struct Files {
    dir: PathBuf,
    texts: HashMap<String, Option<String>>,
    used: usize,
    bytes: usize,
}

impl Files {
    fn get(&mut self, url: &str) -> Option<String> {
        let dir = &self.dir;
        let text = self.texts.entry(url.to_owned()).or_insert_with(|| {
            let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
            let text = std::fs::read(dir.join(format!("{hash:016x}")));
            if text.is_err() {
                println!("missing {hash:016x} {url}");
            }
            text.ok().map(|t| String::from_utf8_lossy(&t).into_owned())
        });
        self.used += 1;
        self.bytes += text.as_ref().map_or(0, String::len);
        text.clone()
    }
}

/// Loads the page; returns the time spent in the runtime until it rests, and
/// the runtime.
fn load(
    html: &[u8],
    page: &str,
    files: &mut Files,
    store: &Rc<RefCell<Store>>,
) -> (Duration, JsRuntime) {
    store.borrow_mut().now = 0.0;
    (files.used, files.bytes) = (0, 0);
    let doc = lean_dom::parse_html(html, None);
    let base = url::Url::parse(page).unwrap();
    let config = JsConfig {
        user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36".into(),
        ..JsConfig::default()
    };
    let mut js = JsRuntime::new(config, Box::new(Host(store.clone())), doc, page).unwrap();
    let scripts: Vec<_> = js.with_document(|d| {
        d.descendants(d.root())
            .filter(|&n| d.is_html_element(n) && d.tag_name(n) == Some("script"))
            .map(|n| {
                let src = d.attr_by_name(n, "src").and_then(|s| base.join(s).ok());
                let late =
                    d.attr_by_name(n, "defer").is_some() || d.attr_by_name(n, "async").is_some();
                (n, script_kind(d, n), src.map(String::from), late)
            })
            .collect()
    });
    let mut time = Duration::ZERO;
    let mut timed = |js: &mut JsRuntime, f: &mut dyn FnMut(&mut JsRuntime)| {
        let t = Instant::now();
        f(js);
        time += t.elapsed();
    };
    let mut modules = Vec::new();
    for late in [false, true] {
        for (node, kind, src, l) in &scripts {
            let classic = *kind == ScriptKind::Classic;
            if (*l || !classic) != late {
                continue;
            }
            js.mark_script_started(*node);
            match (kind, src) {
                (ScriptKind::Classic, Some(url)) => {
                    if let Some(text) = files.get(url) {
                        timed(&mut js, &mut |js| drop(js.run_script(*node, &text, url)));
                    }
                }
                (ScriptKind::Classic, None) => {
                    let text = js.script_text(*node);
                    timed(&mut js, &mut |js| drop(js.run_script(*node, &text, page)));
                }
                (ScriptKind::Module, Some(url)) => {
                    modules.push(js.add_module_script(*node, url, None))
                }
                (ScriptKind::Module, None) => {
                    let text = js.script_text(*node);
                    timed(&mut js, &mut |js| {
                        modules.push(js.add_module_script(*node, page, Some(&text)));
                    });
                }
                (ScriptKind::ImportMap, _) => drop(js.set_import_map(&js.script_text(*node))),
                (ScriptKind::Data, _) => {}
            }
        }
    }
    for round in 0..200 {
        let mut idle = true;
        for module in js.take_module_requests() {
            idle = false;
            let text = files.get(&module.url).ok_or_else(|| "missing".to_owned());
            timed(&mut js, &mut |js| {
                js.complete_module(&module, text.clone().map(|t| lean_js::ModuleSource::script(&module.url, t)))
            });
        }
        let mut waiting = Vec::new();
        for module in modules.drain(..) {
            if js.is_module_ready(&module) {
                idle = false;
                timed(&mut js, &mut |js| drop(js.run_module(&module)));
            } else {
                waiting.push(module);
            }
        }
        modules = waiting;
        for request in js.take_resource_requests() {
            idle = false;
            let text = (request.kind == ResourceKind::Script)
                .then(|| files.get(&request.url))
                .flatten();
            timed(&mut js, &mut |js| {
                if let Some(text) = &text {
                    let _ = js.run_script(request.node, text, &request.url);
                }
                js.resource_done(request.node, text.is_some());
            });
        }
        for id in std::mem::take(&mut store.borrow_mut().fetches) {
            js.complete_fetch(id, Err("offline".into()));
        }
        if round == 0 {
            timed(&mut js, &mut |js| js.fire_dom_content_loaded());
            timed(&mut js, &mut |js| js.fire_load());
        }
        timed(&mut js, &mut |js| {
            js.run_until_idle(Duration::from_millis(1));
        });
        if js.wants_animation_frame() && round < 50 {
            timed(&mut js, &mut |js| js.run_animation_frame());
        }
        store.borrow_mut().now += 50.0;
        if idle && round > 60 {
            break;
        }
    }
    (time, js)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (dir, page) = (PathBuf::from(&args[1]), &args[2]);
    let rounds: usize = args.get(3).and_then(|r| r.parse().ok()).unwrap_or(15);
    let html = std::fs::read(dir.join("index.html")).unwrap();
    let mut files = Files {
        dir,
        texts: HashMap::new(),
        used: 0,
        bytes: 0,
    };
    let store = Rc::new(RefCell::new(Store::default()));
    let median = |mut times: Vec<Duration>| {
        times.sort();
        times[times.len() / 2].as_secs_f64() * 1e3
    };
    let mut run = |on: bool, n: usize| {
        store.borrow_mut().on = on;
        let mut heap = 0;
        let times = (0..n)
            .map(|_| {
                let (time, mut js) = load(&html, page, &mut files, &store);
                heap = js.memory_usage().heap_used;
                if rounds == 1 {
                    println!(
                        "  title {:?}",
                        js.eval(
                            "document.title + ' ' + document.querySelectorAll('*').length",
                            ""
                        )
                        .map(|v| v.to_string())
                    );
                }
                time
            })
            .collect();
        (median(times), heap, files.used, files.bytes)
    };
    run(false, 1);
    // Interleaved, so that a busy moment hits both.
    let (plain, heap, used, bytes) = run(false, rounds);
    store.borrow_mut().on = true;
    {
        let (_, mut js) = load(&html, page, &mut files, &store);
        let t = Instant::now();
        js.store_code_caches(Duration::from_secs(10));
        let stats = js.code_cache_stats();
        println!(
            "{used} external scripts, {} KB; {} caches with {} KB, made in {:.1} ms",
            bytes / 1024,
            stats.stored,
            stats.stored_bytes / 1024,
            t.elapsed().as_secs_f64() * 1e3
        );
    }
    let mut hits = Vec::new();
    let mut heap_cached = 0;
    let times: Vec<Duration> = (0..rounds)
        .map(|_| {
            let (time, mut js) = load(&html, page, &mut files, &store);
            hits.push(js.code_cache_stats());
            heap_cached = js.memory_usage().heap_used;
            time
        })
        .collect();
    let cached = median(times);
    println!(
        "compile + run: {plain:.1} ms from source, {cached:.1} ms with cache ({:+.1} ms); hits {}, rejected {}; heap {} / {} KB",
        cached - plain,
        hits[0].hits,
        hits[0].rejected,
        heap / 1024,
        heap_cached / 1024
    );
}
