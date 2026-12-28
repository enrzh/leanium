//! Code caches: made after a run, used by the next, refused when damaged.
#[macro_use]
#[path = "common/free.rs"]
mod free;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lean_js::{CodeCache, CodeCacheKey, CodeCacheStats, JsConfig, JsHost, JsRuntime, LogLevel, ModuleRequest, ModuleSource};

#[derive(Default)]
struct Disk {
    files: HashMap<CodeCacheKey, Arc<[u8]>>,
    asked: usize,
    skip: bool,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Disk>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn keeps_code_cache(&mut self) -> bool {
        true
    }
    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        let mut disk = self.0.borrow_mut();
        disk.asked += 1;
        match disk.files.get(key) {
            _ if disk.skip => CodeCache::Skip,
            Some(bytes) => CodeCache::Bytes(bytes.clone()),
            None => CodeCache::Wanted,
        }
    }
    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        assert_eq!(key.to_string().len(), 64);
        self.0.borrow_mut().files.insert(*key, bytes.into());
    }
}

fn script(name: &str) -> String {
    let filler: String = (0..60)
        .map(|i| format!("function unused{i}() {{ return [1, 2, 3].map((x) => x * 2); }}\n"))
        .collect();
    format!("{filler}\nfunction used(a) {{ return a + 1; }}\nvar {name} = used(41);")
}

/// Loads a page with a classic script and two modules.
fn visit(host: &Host) -> CodeCacheStats {
    let doc = lean_dom::parse_html(b"<script></script><script type=module></script>", None);
    let mut js = JsRuntime::new(
        JsConfig::default(),
        Box::new(host.clone()),
        doc,
        "https://a.b/",
    )
    .unwrap();
    let scripts: Vec<_> = js.with_document(|d| {
        d.descendants(d.root())
            .filter(|&n| d.tag_name(n) == Some("script"))
            .collect()
    });
    js.run_script(scripts[0], &script("a"), "https://a.b/a.js")
        .unwrap();
    // Too short to be worth it.
    js.eval("var tiny = 1", "tiny.js").unwrap();
    let inline = format!(
        "import {{ b }} from './b.js'; {}\nwindow.c = b + d;",
        script("d")
    );
    let module = js.add_module_script(scripts[1], "https://a.b/", Some(&inline));
    assert_eq!(js.take_module_requests(), [ModuleRequest::script("https://a.b/b.js")]);
    let source = format!("{}\nexport {{ b }}", script("b"));
    js.complete_module(
        &ModuleRequest::script("https://a.b/b.js"),
        Ok(ModuleSource::script("https://a.b/b.js", source)),
    );
    js.run_module(&module).unwrap();
    assert_eq!(js.eval("a + ' ' + c", "").unwrap().to_string(), "42 84");
    assert!(!js.store_code_caches(Duration::from_secs(9)));
    js.code_cache_stats()
}

#[test]
fn the_second_visit_compiles_nothing() {
    let host = Host::default();
    let first = visit(&host);
    assert_eq!((first.hits, first.rejected, first.stored), (0, 0, 3));
    let bytes: usize = host.0.borrow().files.values().map(|f| f.len()).sum();
    assert_eq!(first.stored_bytes, bytes);
    let second = visit(&host);
    assert_eq!((second.hits, second.rejected, second.stored), (3, 0, 0));
    assert_eq!(host.0.borrow().asked, 6);
    // A host that does not want one is not given one.
    let host = Host::default();
    host.0.borrow_mut().skip = true;
    assert_eq!(visit(&host), CodeCacheStats::default());
}

#[test]
fn damaged_and_mixed_up_caches_do_no_harm() {
    let good = Host::default();
    visit(&good);
    let files = good.0.borrow().files.clone();
    type Damage = fn(&[u8]) -> Vec<u8>;
    let damages: [Damage; 8] = [
        |_| Vec::new(),
        |b| b[..b.len() / 2].to_vec(),
        |b| b[..20].to_vec(),
        |b| [b, b].concat(),
        |b| vec![0; b.len()],
        |b| b.iter().map(|x| !x).collect(),
        |b| {
            let mut b = b.to_vec();
            let at = b.len() / 3;
            b[at] ^= 1;
            b
        },
        |b| b[1..].to_vec(),
    ];
    for damage in damages {
        let host = Host::default();
        host.0.borrow_mut().files = files.iter().map(|(k, v)| (*k, damage(v).into())).collect();
        let stats = visit(&host);
        assert_eq!((stats.hits, stats.rejected, stats.stored), (0, 3, 3));
        // They have been replaced by good ones.
        assert_eq!(visit(&host).hits, 3);
    }
    // Each under the name of another.
    let host = Host::default();
    let mut values: Vec<_> = files.values().cloned().collect();
    values.rotate_left(1);
    host.0.borrow_mut().files = files.keys().copied().zip(values).collect();
    assert_eq!(visit(&host).rejected, 3);
}

#[test]
fn pending_scripts_share_a_source_budget_and_release_it() {
    let host = Host::default();
    let mut js = JsRuntime::new(
        JsConfig::default(),
        Box::new(host),
        lean_dom::Document::new(),
        "https://a.b/",
    )
    .unwrap();
    let padding = " ".repeat(4 << 20);
    for name in ["a", "b"] {
        js.eval(&format!("var {name} = 42; /*{padding}*/"), "big.js")
            .unwrap();
    }
    assert!(!js.store_code_caches(Duration::from_secs(9)));
    assert_eq!(js.code_cache_stats().stored, 1);
    js.eval(&format!("var more = 42; /*{padding}*/"), "more.js")
        .unwrap();
    assert!(!js.store_code_caches(Duration::from_secs(9)));
    assert_eq!(js.code_cache_stats().stored, 2);
    js.eval(&script("c"), "c.js").unwrap();
    js.low_memory(lean_js::MemoryPressure::Critical);
    assert!(!js.store_code_caches(Duration::from_secs(9)));
    assert_eq!(js.code_cache_stats().stored, 2);
    js.eval(&script("d"), "d.js").unwrap();
    assert!(!js.store_code_caches(Duration::from_secs(9)));
    assert_eq!(js.code_cache_stats().stored, 3);
    assert_eq!(js.eval("a + b + c + d", "").unwrap().to_string(), "168");
}

#[test]
fn pending_budget_counts_wide_v8_strings() {
    let host = Host::default();
    let mut js = JsRuntime::new(
        JsConfig::default(),
        Box::new(host),
        lean_dom::Document::new(),
        "https://a.b/",
    )
    .unwrap();
    let padding = " ".repeat(3 << 20);
    for name in ["a", "b"] {
        js.eval(&format!("var {name} = 42; /*中{padding}*/"), "wide.js")
            .unwrap();
    }
    assert_eq!(js.code_cache_stats().stored, 0);
    assert!(!js.store_code_caches(Duration::from_secs(9)));
    assert_eq!(js.code_cache_stats().stored, 1);
}

#[test]
fn oversized_source_is_cached_immediately_and_reused() {
    let host = Host::default();
    let source = format!("var big = 42; /*{}*/", " ".repeat(8 << 20));
    for visit in 0..2 {
        let mut js = JsRuntime::new(
            JsConfig::default(),
            Box::new(host.clone()),
            lean_dom::Document::new(),
            "https://a.b/",
        )
        .unwrap();
        js.eval(&source, "big.js").unwrap();
        assert_eq!(js.code_cache_stats().hits, visit);
        assert_eq!(js.code_cache_stats().stored, 1 - visit);
        assert!(!js.store_code_caches(Duration::ZERO));
    }
}
