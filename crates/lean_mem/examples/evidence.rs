//! Measures what the crate saves on two pages, and what its primitives cost.
//!
//! `cargo run --release -p lean_mem --example evidence`
//!
//! "heap" is what the program holds from the allocator, counted there; it is
//! not an estimate from `memory_usage()`.

mod support;

use std::alloc::System;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hint::black_box;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cap::Cap;
use lean_dom::{parse_html, serialize, Atom, Document, Namespace, NodeId, NodeKind};
use lean_mem::tree::{decode, TreeEncoder, TreeSink};
use lean_mem::{
    compact_ids, BudgetedCache, ChunkedVec, Codec, Column, CompressedBytes, CompressedStr,
    HotBlocks, MemError, MemoryPressure, PressureConfig, PressureController, PressureSource,
    ReclaimStage, Reclaimable, Reclaimed, Snapshot, SnapshotWriter, StepBudget, StrPool, Tag,
    Visibility,
};
use lean_paint::ImageStore;
use lean_style::{compute_styles, StyleContext, StyleMap};

#[global_allocator]
static HEAP: Cap<System> = Cap::new(System, usize::MAX);

fn heap() -> usize {
    HEAP.allocated()
}

fn time<R>(f: impl FnOnce() -> R) -> (R, Duration) {
    let t = Instant::now();
    let r = f();
    (r, t.elapsed())
}

fn sink<T>(v: T) {
    black_box(v);
}

fn ms(d: Duration) -> String {
    format!("{:.2} ms", d.as_secs_f64() * 1e3)
}

fn kb(bytes: usize) -> String {
    format!("{} KB", bytes.div_ceil(1024))
}

// ----- freezing a document through lean_dom's public API -----

const TEXT: u32 = 1;
const COMMENT: u32 = 2;
const STATE: Tag = Tag(*b"TABS");

const NAMESPACES: [Namespace; 7] = [
    Namespace::None,
    Namespace::Html,
    Namespace::Svg,
    Namespace::MathMl,
    Namespace::XLink,
    Namespace::Xml,
    Namespace::XmlNs,
];

fn ns_code(ns: Namespace) -> u32 {
    NAMESPACES.iter().position(|&n| n == ns).unwrap_or(0) as u32
}

/// Freezes a document in steps, so that it can run between other work. The
/// document must not change in between, which holds for a tab in the background.
struct Freezer {
    w: SnapshotWriter<Vec<u8>>,
    tree: TreeEncoder,
    next: Option<NodeId>,
}

impl Freezer {
    fn new(doc: &Document, scroll: (f64, f64), form: &[(u32, &str)]) -> Result<Self, MemError> {
        let mut w = SnapshotWriter::new(Vec::new())?;
        let mut state = w.section(STATE, 1)?;
        state.f64(&mut w, scroll.0)?;
        state.f64(&mut w, scroll.1)?;
        state.column(&mut w, Column::DeltaPrev, form.iter().map(|f| f.0))?;
        for (_, value) in form {
            state.str(&mut w, value)?;
        }
        state.finish(&mut w)?;
        let tree = TreeEncoder::new(&mut w)?;
        Ok(Freezer {
            w,
            tree,
            next: doc.first_child(doc.root()),
        })
    }

    /// True when the document is complete.
    fn step(&mut self, doc: &Document, budget: &StepBudget) -> Result<bool, MemError> {
        let mut count = 0u32;
        while let Some(id) = self.next {
            self.node(doc, id)?;
            count += 1;
            if count.is_multiple_of(64) && budget.expired() {
                return Ok(self.next.is_none());
            }
        }
        Ok(true)
    }

    /// Writes one node and moves on to the next in document order.
    fn node(&mut self, doc: &Document, id: NodeId) -> Result<(), MemError> {
        let (w, tree) = (&mut self.w, &mut self.tree);
        match doc.kind(id) {
            Some(NodeKind::Element) => {
                let ns = ns_code(doc.namespace(id).unwrap_or(Namespace::Html));
                let attrs = doc
                    .attrs(id)
                    .map(|a| (ns_code(a.namespace), doc.atom_str(a.name), a.value));
                tree.open(w, ns, doc.tag_name(id).unwrap_or(""), attrs)?;
                if let Some(child) = doc.first_child(id) {
                    self.next = Some(child);
                    return Ok(());
                }
                tree.close(w)?;
            }
            Some(NodeKind::Text) => tree.leaf(w, TEXT, doc.text(id).unwrap_or(""))?,
            Some(NodeKind::Comment) => tree.leaf(w, COMMENT, doc.text(id).unwrap_or(""))?,
            // The example leaves doctypes and template contents out.
            _ => {}
        }
        let mut at = id;
        self.next = loop {
            if let Some(sibling) = doc.next_sibling(at) {
                break Some(sibling);
            }
            match doc.parent(at) {
                Some(parent) if parent != doc.root() => {
                    tree.close(w)?;
                    at = parent;
                }
                _ => break None,
            }
        };
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>, MemError> {
        self.tree.finish(&mut self.w)?;
        let mut data = self.w.finish()?;
        data.shrink_to_fit();
        Ok(data)
    }
}

fn freeze(doc: &Document, scroll: (f64, f64), form: &[(u32, &str)]) -> Result<Vec<u8>, MemError> {
    let mut f = Freezer::new(doc, scroll, form)?;
    f.step(doc, &StepBudget::unlimited())?;
    f.finish()
}

/// How a tab plugs into the pressure controller.
#[derive(Default)]
struct Tab {
    doc: RefCell<Option<Document>>,
    freezer: RefCell<Option<Freezer>>,
    frozen: RefCell<Vec<u8>>,
}

impl Tab {
    fn step(&self, budget: &StepBudget) -> Result<Reclaimed, MemError> {
        let mut slot = self.doc.borrow_mut();
        let Some(doc) = slot.as_ref() else {
            return Ok(Reclaimed {
                bytes: 0,
                done: true,
            });
        };
        let mut freezer = match self.freezer.take() {
            Some(f) => f,
            None => Freezer::new(doc, (0.0, 0.0), &[])?,
        };
        if !freezer.step(doc, budget)? {
            *self.freezer.borrow_mut() = Some(freezer);
            return Ok(Reclaimed {
                bytes: 0,
                done: false,
            });
        }
        let frozen = freezer.finish()?;
        let bytes = doc.memory_usage().total().saturating_sub(frozen.len());
        *self.frozen.borrow_mut() = frozen;
        *slot = None;
        Ok(Reclaimed { bytes, done: true })
    }
}

impl Reclaimable for Tab {
    fn reclaim(&self, level: MemoryPressure) -> usize {
        self.reclaim_within(level, &StepBudget::unlimited()).bytes
    }

    fn reclaim_within(&self, _: MemoryPressure, budget: &StepBudget) -> Reclaimed {
        // A tab that cannot be frozen stays as it is.
        self.step(budget).unwrap_or(Reclaimed {
            bytes: 0,
            done: true,
        })
    }
}

struct Builder {
    doc: Document,
    atoms: Vec<Option<Atom>>,
    at: Vec<NodeId>,
}

impl Builder {
    /// Interns each distinct name once.
    fn atom(&mut self, id: u32, name: &str) -> Atom {
        let id = id as usize;
        if self.atoms.len() <= id {
            self.atoms.resize(id + 1, None);
        }
        *self.atoms[id].get_or_insert_with(|| self.doc.intern(name))
    }

    fn append(&mut self, node: NodeId) {
        let parent = self.at.last().copied().unwrap_or(self.doc.root());
        let _ = self.doc.append_child(parent, node);
    }
}

impl TreeSink for Builder {
    fn open(&mut self, id: u32, kind: u32, name: &str) {
        let atom = self.atom(id, name);
        let node = self
            .doc
            .create_element_ns(NAMESPACES[kind as usize % 7], atom);
        self.append(node);
        self.at.push(node);
    }

    fn attr(&mut self, id: u32, kind: u32, name: &str, value: &str) {
        let Some(&node) = self.at.last() else { return };
        let atom = self.atom(id, name);
        let _ = self
            .doc
            .set_attr_ns(node, NAMESPACES[kind as usize % 7], atom, value);
    }

    fn leaf(&mut self, kind: u32, text: &str) {
        let node = match kind {
            COMMENT => self.doc.create_comment(text),
            _ => self.doc.create_text(text),
        };
        self.append(node);
    }

    fn close(&mut self) {
        self.at.pop();
    }
}

fn thaw(data: &[u8]) -> Result<Document, MemError> {
    let snapshot = Snapshot::parse(data)?;
    let mut state = snapshot.section(STATE)?;
    let _scroll = (state.f64()?, state.f64()?);
    for _ in state.column(Column::DeltaPrev)? {
        state.str()?;
    }
    state.end()?;
    let mut b = Builder {
        doc: Document::new(),
        atoms: Vec::new(),
        at: Vec::new(),
    };
    decode(&snapshot, &mut b)?;
    b.doc.shrink_to_fit();
    Ok(b.doc)
}

/// A stand-in for the direct dump of lean_dom's stores described in the crate
/// docs: the same columns, taken through the public API, with stable ids.
fn dump_columns(doc: &Document) -> Result<Vec<u8>, MemError> {
    let mut w = SnapshotWriter::new(Vec::new())?;
    let nodes: Vec<NodeId> = (1..doc.node_capacity())
        .filter_map(NodeId::from_index)
        .collect();
    let link = |f: &dyn Fn(NodeId) -> Option<NodeId>| -> Vec<u32> {
        nodes
            .iter()
            .map(|&n| f(n).map_or(0, |l| l.index() as u32))
            .collect()
    };
    let mut s = w.section(Tag(*b"NODE"), 1)?;
    for column in [
        link(&|n| doc.parent(n)),
        link(&|n| doc.first_child(n)),
        link(&|n| doc.last_child(n)),
        link(&|n| doc.prev_sibling(n)),
        link(&|n| doc.next_sibling(n)),
    ] {
        s.column(&mut w, Column::DeltaIndex, column.into_iter())?;
    }
    s.column(
        &mut w,
        Column::Varint,
        nodes
            .iter()
            .map(|&n| doc.tag(n).map_or(0, |t| t.index() + 1)),
    )?;
    s.column(
        &mut w,
        Column::Varint,
        nodes
            .iter()
            .map(|&n| doc.text(n).map_or(0, |t| t.len() as u32)),
    )?;
    let attrs = || nodes.iter().flat_map(|&n| doc.attrs(n));
    s.column(
        &mut w,
        Column::Varint,
        nodes.iter().map(|&n| doc.attrs(n).len() as u32),
    )?;
    s.column(
        &mut w,
        Column::Varint,
        attrs()
            .map(|a| a.name.index())
            .collect::<Vec<_>>()
            .into_iter(),
    )?;
    s.column(
        &mut w,
        Column::Varint,
        attrs()
            .map(|a| a.value.len() as u32)
            .collect::<Vec<_>>()
            .into_iter(),
    )?;
    s.finish(&mut w)?;
    let mut t = w.section(Tag(*b"TEXT"), 1)?;
    for text in nodes.iter().filter_map(|&n| doc.text(n)) {
        t.bytes(&mut w, text.as_bytes())?;
    }
    t.finish(&mut w)?;
    let mut v = w.section(Tag(*b"VALS"), 1)?;
    for a in attrs() {
        v.bytes(&mut w, a.value.as_bytes())?;
    }
    v.finish(&mut w)?;
    w.finish()
}

// ----- the page table -----

/// How `lean_paint`'s image store plugs into the controller.
struct Images(ImageStore);

impl Reclaimable for Images {
    fn reclaim(&self, _: MemoryPressure) -> usize {
        let before = self.0.memory_usage().decoded_bytes;
        self.0.purge_decoded();
        before - self.0.memory_usage().decoded_bytes
    }
}

struct Fixed(MemoryPressure);

impl PressureSource for Fixed {
    fn poll(&mut self) -> MemoryPressure {
        self.0
    }
}

struct Row<'a>(&'a str, usize, String);

fn page(name: &str, mut html: String, mut css: String) {
    html.shrink_to_fit();
    css.shrink_to_fit();
    let base = heap() - html.capacity() - css.capacity();
    let mut rows: Vec<Row> = Vec::new();
    // Tiles stand for a raster cache, which the engine does not have yet.
    let tiles = support::tiles(16);
    let mut raster: BudgetedCache<u32, Vec<u8>> = BudgetedCache::new(64 << 20);
    for (i, t) in tiles.chunks(256 * 256 * 4).enumerate() {
        let _ = raster.insert(i as u32, t.to_vec(), t.len());
    }
    drop(tiles);
    let (mut doc, parse) = time(|| parse_html(html.as_bytes(), None));
    doc.shrink_to_fit();
    // The style crate reads sheets from the document or a loader.
    let load = |_: &str| None;
    let mut context = StyleContext::new(1280.0, 800.0);
    context.loader = Some(&load);
    let sheet = doc.create_element("style");
    let text = doc.create_text(&css);
    let _ = doc.append_child(sheet, text);
    let head = doc.document_element().and_then(|e| doc.first_child(e));
    let _ = doc.append_child(head.unwrap_or(doc.root()), sheet);
    let (styles, style): (StyleMap, _) = time(|| compute_styles(&doc, &context));
    let elements = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .count();
    let nodes = doc.node_count();
    println!(
        "\n== {name}: {elements} elements, {nodes} nodes; HTML {}, CSS {}; parse {}, style {}",
        kb(html.len()),
        kb(css.len()),
        ms(parse),
        ms(style)
    );
    let m = doc.memory_usage();
    println!("   DOM {} = {m:?}", kb(m.total()));
    println!("   styles {}", kb(styles.memory_usage().total()));
    rows.push(Row("live", heap() - base, String::new()));

    let raster_bytes = raster.bytes();
    let (freed, t) = time(|| raster.purge());
    assert_eq!(freed, raster_bytes);
    drop(raster);
    rows.push(Row("caches trimmed (4 MB of tiles)", heap() - base, ms(t)));

    let ((packed, packed_css), t) = time(|| {
        (
            CompressedStr::new(Codec::Dense, &html),
            CompressedStr::new(Codec::Dense, &css),
        )
    });
    let sources = (
        html.len() + css.len(),
        packed.compressed_bytes() + packed_css.compressed_bytes(),
    );
    let html_len = html.len();
    drop((html, css));
    rows.push(Row(
        "+ HTML and CSS source compressed",
        heap() - base,
        ms(t),
    ));
    println!("   sources {} -> {}", kb(sources.0), kb(sources.1));
    let hot = HotBlocks::new(128 << 10);
    let mut at = html_len / 2;
    while packed.get(&hot, at..at).is_err() {
        at += 1;
    }
    let cold = time(|| packed.get(&HotBlocks::new(0), at..at).map(|s| s.len())).1;
    println!("   reading one place in the source: {} cold", ms(cold));

    let before = serialize(&doc, doc.root());
    let columns = dump_columns(&doc).expect("dump");
    let form = [(17, "typed by the user"), (90, "42")];
    let (frozen, freeze_time) = time(|| freeze(&doc, (0.0, 1234.5), &form));
    let frozen = frozen.expect("freeze");
    drop((doc, styles));
    rows.push(Row(
        "+ DOM frozen, styles dropped",
        heap() - base - columns.capacity() - before.capacity(),
        ms(freeze_time),
    ));
    println!(
        "   snapshot {}; the same DOM as store columns with stable ids: {}",
        kb(frozen.len()),
        kb(columns.len())
    );
    let (parsed, t) = time(|| {
        Snapshot::parse(&columns).map(|s| {
            for (tag, _) in s.sections().collect::<Vec<_>>() {
                let mut r = s.section(tag).unwrap();
                if tag == Tag(*b"NODE") {
                    for i in 0..10 {
                        let kind = if i < 5 {
                            Column::DeltaIndex
                        } else {
                            Column::Varint
                        };
                        black_box(r.column(kind).unwrap());
                    }
                } else {
                    black_box(r.text(r.remaining()).unwrap());
                }
            }
        })
    });
    parsed.unwrap();
    println!("   reading those columns back into vectors: {}", ms(t));
    drop(columns);

    let (doc, thaw_time) = time(|| thaw(&frozen));
    let doc = doc.expect("thaw");
    let same =
        before.strip_prefix("<!DOCTYPE html>").unwrap_or(&before) == serialize(&doc, doc.root());
    assert!(same, "the thawed document differs");
    drop(before);
    let (styles, restyle) = time(|| compute_styles(&doc, &context));
    rows.push(Row(
        "thawed (DOM + styles again)",
        heap() - base,
        format!("{} + {} restyle", ms(thaw_time), ms(restyle)),
    ));
    println!("   | state | heap | time |");
    for Row(what, bytes, t) in &rows {
        println!("   | {what} | {} | {t} |", kb(*bytes));
    }
    drop(styles);

    // Repeated strings.
    let ids: Vec<NodeId> = doc.descendants(doc.root()).collect();
    for (what, strings) in [
        (
            "attribute values",
            ids.iter()
                .flat_map(|&n| doc.attrs(n))
                .map(|a| a.value)
                .collect::<Vec<_>>(),
        ),
        (
            "text nodes",
            ids.iter().filter_map(|&n| doc.text(n)).collect(),
        ),
    ] {
        let mut pool = StrPool::new();
        let (_, t) = time(|| strings.iter().for_each(|s| sink(pool.add(s))));
        let s = pool.stats();
        println!(
            "   {what}: {} strings, {} distinct, {} -> {} in {}",
            s.strings,
            s.distinct,
            kb(s.bytes),
            kb(s.kept),
            ms(t)
        );
    }
    let m = doc.memory_usage();
    println!(
        "   lean_dom holds {} for attributes, {} for text",
        kb(m.attributes),
        kb(m.text)
    );

    // The same freeze, driven by the controller in 2 ms steps.
    let tab = Rc::new(Tab {
        doc: RefCell::new(Some(doc)),
        ..Default::default()
    });
    let mut c = PressureController::new(Fixed(MemoryPressure::Critical), PressureConfig::default());
    c.register("tab", ReclaimStage::Freeze, 0, Visibility::Background, &tab);
    let (mut steps, mut freed) = (Vec::new(), 0);
    loop {
        let report = c.tick();
        steps.push(report.elapsed);
        freed += report.freed;
        if !report.pending {
            break;
        }
    }
    steps.sort();
    assert!(tab.doc.borrow().is_none() && !tab.frozen.borrow().is_empty());
    println!(
        "   freeze by the controller: {} steps of 2 ms, median {}, longest {}, {} freed",
        steps.len(),
        ms(steps[steps.len() / 2]),
        ms(steps[steps.len() - 1]),
        kb(freed)
    );

    // Compaction after a page removed two thirds of its content.
    let links: Vec<[u32; 8]> = (0..nodes as u32).map(|i| [i; 8]).collect();
    let mut arena = links.clone();
    let (map, plan) = time(|| compact_ids(nodes as u32, |i| i % 3 == 0));
    let (_, moving) = time(|| {
        map.compact_vec(&mut arena);
        for r in &mut arena {
            for id in r {
                map.rewrite(id);
            }
        }
    });
    println!(
        "   compacting a {} arena with 2/3 holes: {} left; plan {}, move and rewrite {}",
        kb(links.len() * 32),
        kb(arena.capacity() * 32),
        ms(plan),
        ms(moving)
    );
}

// ----- primitives -----

/// Best of 7 runs, in ns per operation.
fn ns(ops: usize, mut f: impl FnMut()) -> f64 {
    (0..7)
        .map(|_| time(&mut f).1.as_secs_f64() * 1e9 / ops as f64)
        .fold(f64::MAX, f64::min)
}

fn primitives() {
    const N: usize = 100_000;
    println!("\n== primitives, ns per operation");
    let mut rng = support::Rng::new(3);
    let trace: Vec<u64> = (0..N).map(|_| rng.zipf(20_000) as u64).collect();
    let urls: Vec<String> = (0..20_000)
        .map(|i| format!("https://cdn.example.com/assets/img/{i}.png"))
        .collect();

    let mut std_map: HashMap<u64, u64> = HashMap::new();
    let mut fast_map: hashbrown::HashMap<u64, u64> = hashbrown::HashMap::new();
    let mut cache: BudgetedCache<u64, u64> = BudgetedCache::new(usize::MAX);
    let mut std_url: HashMap<&str, u64> = HashMap::new();
    let mut url: BudgetedCache<&str, u64> = BudgetedCache::new(usize::MAX);
    for i in 0..20_000 {
        std_map.insert(i, i);
        fast_map.insert(i, i);
        let _ = cache.insert(i, i, 100);
        std_url.insert(&urls[i as usize], i);
        let _ = url.insert(&urls[i as usize], i, 100);
    }
    println!("   | 20000 entries, skewed keys | std HashMap | hashbrown | BudgetedCache |");
    println!(
        "   | get, u64 key | {:.1} | {:.1} | {:.1} |",
        ns(N, || trace.iter().for_each(|k| sink(std_map.get(k)))),
        ns(N, || trace.iter().for_each(|k| sink(fast_map.get(k)))),
        ns(N, || trace.iter().for_each(|k| sink(cache.get(k)))),
    );
    println!(
        "   | get, 45-byte URL key | {:.1} | - | {:.1} |",
        ns(N, || trace
            .iter()
            .for_each(|&k| sink(std_url.get(&*urls[k as usize])))),
        ns(N, || trace
            .iter()
            .for_each(|&k| sink(url.get(&*urls[k as usize])))),
    );
    println!(
        "   | insert, growing from empty | {:.1} | {:.1} | {:.1} |",
        ns(N, || {
            let mut m = HashMap::new();
            (0..N as u64).for_each(|k| sink(m.insert(k, k)));
            black_box(m);
        }),
        ns(N, || {
            let mut m = hashbrown::HashMap::new();
            (0..N as u64).for_each(|k| sink(m.insert(k, k)));
            black_box(m);
        }),
        ns(N, || {
            let mut m = BudgetedCache::new(usize::MAX);
            (0..N as u64).for_each(|k| sink(m.insert(k, k, 0)));
            black_box(m);
        }),
    );
    let mut full: BudgetedCache<u64, u64> =
        BudgetedCache::new(10_000 * (100 + BudgetedCache::<u64, u64>::OVERHEAD));
    let mut k = 0;
    println!(
        "   | insert that evicts, 10000 entries | - | - | {:.1} |",
        ns(N, || for _ in 0..N {
            k += 1;
            let _ = full.insert(k, k, 100);
        })
    );

    let rows = 1_000_000usize;
    let vec: Vec<[u32; 8]> = (0..rows).map(|i| [i as u32; 8]).collect();
    let chunked: ChunkedVec<[u32; 8]> = vec.iter().copied().collect();
    let at: Vec<usize> = (0..N).map(|_| rng.below(rows)).collect();
    println!("   | 1M records of 32 bytes | Vec | ChunkedVec |");
    println!(
        "   | read at random | {:.2} | {:.2} |",
        ns(N, || sink(
            at.iter().fold(0u32, |s, &i| s.wrapping_add(vec[i][3]))
        )),
        ns(N, || sink(
            at.iter().fold(0u32, |s, &i| s.wrapping_add(chunked[i][3]))
        )),
    );
    println!(
        "   | read in order by index | {:.2} | {:.2} |",
        ns(rows, || sink(
            (0..rows).fold(0u32, |s, i| s.wrapping_add(vec[i][3]))
        )),
        ns(rows, || sink(
            (0..rows).fold(0u32, |s, i| s.wrapping_add(chunked[i][3]))
        )),
    );
    let mut worst = [Duration::ZERO; 2];
    let push_vec = ns(rows, || {
        let mut v = Vec::new();
        for i in 0..rows {
            let grows = v.len() == v.capacity();
            let t = grows.then(Instant::now);
            v.push([i as u32; 8]);
            worst[0] = worst[0].max(t.map_or(Duration::ZERO, |t| t.elapsed()));
        }
        black_box(v);
    });
    let push_chunked = ns(rows, || {
        let mut v = ChunkedVec::new();
        for i in 0..rows {
            let t = (i % ChunkedVec::<[u32; 8]>::CHUNK_LEN == 0).then(Instant::now);
            v.push([i as u32; 8]);
            worst[1] = worst[1].max(t.map_or(Duration::ZERO, |t| t.elapsed()));
        }
        black_box(v);
    });
    println!("   | push | {push_vec:.2} | {push_chunked:.2} |");
    println!(
        "   | longest single push | {} | {} |",
        ms(worst[0]),
        ms(worst[1])
    );

    let text = support::article(1500);
    for codec in [Codec::Fast, Codec::Dense] {
        let packed = CompressedBytes::new(codec, text.as_bytes());
        let hot = HotBlocks::new(1 << 20);
        let cold = HotBlocks::new(0);
        let _ = packed.get(&hot, 70_000..70_100);
        println!(
            "   CompressedBytes {codec:?}: 100 bytes from a hot block {:.0} ns, from a cold one {:.0} us",
            ns(1000, || (0..1000).for_each(|_| sink(packed.get(&hot, 70_000..70_100)))),
            ns(1, || sink(packed.get(&cold, 70_000..70_100))) / 1e3,
        );
    }

    let images = Rc::new(Images(ImageStore::default()));
    let mut c = PressureController::new(Fixed(MemoryPressure::None), PressureConfig::default());
    c.register(
        "decoded images",
        ReclaimStage::TrimCaches,
        0,
        Visibility::Background,
        &images,
    );
    println!(
        "   PressureController::tick without pressure: {:.0} ns",
        ns(1000, || { (0..1000).for_each(|_| sink(c.tick())) })
    );
}

fn main() {
    // Parses the user-agent sheet, which stays for the whole process.
    let _ = compute_styles(&parse_html(b"<p>", None), &StyleContext::new(1.0, 1.0));
    println!("lean_mem evidence; heap counted in the allocator");
    page(
        "application page",
        support::big_page(100_000),
        support::css(6_000),
    );
    page("article", support::article(400), support::css(1_500));
    primitives();
}
