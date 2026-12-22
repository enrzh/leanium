# Leanium architecture

Leanium is an independent browser engine with two equal goals: low memory and
full speed. Rust for everything that touches untrusted input (parsing, DOM, style,
layout, paint, network); proven C/C++ components where rewriting makes no sense
(V8 for JavaScript, system or FFmpeg codecs for media, optionally Skia GPU).

It is written from the web specifications and from first principles. No code
from other browser projects is copied in. Third-party code enters only as a
normal dependency with a permissive licence (MIT, Apache-2.0, BSD, ISC, Zlib;
MPL-2.0 is accepted for unmodified dependencies such as `cssparser`/`selectors`).

## Pipeline

    URL -> lean_net (fetch) -> lean_dom (HTML parse, arena DOM)
        -> lean_style (CSS parse, cascade, computed styles)
        -> lean_layout (box tree, block/inline/flex/grid, text shaping)   [milestone 1, wave 2]
        -> lean_paint (display list -> pixels)
        -> lean_shell (headless CLI, later a window)                      [wave 2]
    lean_js (V8 binding, DOM bindings, event loop)                        [milestone 2]

Dependencies point one way only, left to right. A crate never reaches back.

## Memory rules (these are the point of the project)

Measured on another Rust engine before this project started: a DOM node of 872
bytes, a GC table that doubled to 59 MB, 24 MB of freed-but-retained heap at
idle, and per-append work that scanned all siblings. Leanium avoids each by design:

1. Small, dense nodes. `lean_dom` nodes live in one arena, addressed by a
   `NodeId(NonZeroU32)`. Target: 32 bytes for the fixed part of a node. Tree links are
   `u32`. Rare data (attributes beyond class/id, listeners, shadow roots) sits
   in side tables keyed by `NodeId`. A `size_of` test pins the size.
2. Interned names and strings. Tag names, attribute names, class names and
   CSS identifiers are `Atom(u32)`. Text is stored once, in a shared byte arena.
3. Shared computed styles. Elements with equal computed values share one
   `Rc<ComputedStyle>`; inherited and non-inherited groups are split so that
   siblings share the inherited half.
4. No quadratic work. Insert, remove and style invalidation are O(changed
   nodes). Every such path has a test that runs 100k operations.
5. Bounded growth. Large vectors grow in chunks, not by doubling, once they
   pass 1 MB. Caches have explicit byte budgets and an eviction policy.
6. Give memory back. After load and when idle, release freed pages to the OS.
7. Compaction and compression (`lean_mem`). Data that is not needed right now
   is kept small: background tabs are frozen and their state stored compressed;
   decoded images, raster tiles and shaped-text caches are discarded and
   rebuilt on demand; large text and stylesheet sources are held compressed
   once parsed; arenas are compacted after load so holes return to the OS. A
   memory-pressure signal drives this in levels (trim caches, then compress,
   then freeze), and the foreground tab is never slowed by it.
8. One process per browser by default; process isolation is a later, opt-in
   mode, because it is the largest single memory cost in other browsers.

## Speed rules (equal in weight to the memory rules)

1. JavaScript runs on V8 with its full JIT pipeline for foreground tabs. The
   binding layer between V8 and the DOM is designed for speed: integer atoms,
   no string copies for attribute and tag lookups, wrapper objects cached per node.
2. Everything is incremental. A DOM change invalidates only the affected
   styles, boxes and display-list ranges; nothing re-walks the whole document
   per mutation or per frame.
3. Parallel where it pays: sub-resource fetching and decoding off the main
   thread, style computation and tile raster across a thread pool, without
   holding duplicate copies of data.
4. GPU compositing and raster for the window build; software raster stays as
   the fallback and for headless.
5. Cache-friendly data: arenas, indices instead of pointers, struct-of-arrays
   for hot loops. The memory rules and the speed rules reinforce each other here.
6. Every crate carries benchmarks (`cargo bench` or timed tests) for its hot
   paths, and `tools/bench` compares whole-page load time, memory and a JS suite
   against Chrome. A change that slows a tracked benchmark by more than 5%
   needs a reason in the commit message.
7. When memory and speed conflict, the default favours the foreground tab's
   speed and the background tabs' memory; the policy is configurable per tab.

## Crate contracts for milestone 1, wave 1

Each crate owns its public types. Later crates are written against what the
earlier ones export, so keep the public surface small and documented.

- `lean_dom`: `Document`, `NodeId`, `NodeKind`, `Atom`; tree navigation
  (`parent`, `first_child`, `last_child`, `next_sibling`, `prev_sibling`,
  `children`, `descendants`), mutation (`create_element`, `create_text`,
  `append_child`, `insert_before`, `remove`), element data (`tag`, `attr`,
  `attrs`, `id`, `classes`), `text`. `parse_html(bytes, encoding_hint) ->
  Document` via `html5ever`. Implements what `selectors::Element` needs through
  a thin `ElementRef<'a>` wrapper (or exposes enough for `lean_style` to do it).
- `lean_net`: blocking `fetch(&Request) -> Result<Response, NetError>` for
  `http`, `https`, `file` and `data` URLs; redirects, gzip/brotli/deflate,
  timeouts, a response size limit, and a small in-memory cache with a byte budget.
- `lean_style`: CSS parsing with `cssparser`, selector matching with
  `selectors`, a user-agent sheet, the cascade (origin, specificity, order,
  `!important`, inheritance, `var()`), and `ComputedStyle` for the properties
  layout and paint need. Output: `StyleMap` giving `Rc<ComputedStyle>` per
  element `NodeId`.
- `lean_paint`: a `DisplayList` (fill rect, rounded rect, border, text run,
  image, clip, opacity layer, transform) and a software rasteriser to RGBA
  with `tiny-skia`; PNG encode. Text runs carry glyph ids and positions; font
  loading and glyph outlines are owned here.

## Crate contracts for milestone 1, wave 2

- `lean_layout`: builds the box tree from `Document` + `StyleMap` (anonymous
  boxes, `display: contents`, pseudo-elements, list markers), lays it out
  (block and inline formatting contexts with line breaking, floats, positioned
  boxes, tables, flex, grid, replaced elements) and emits a `lean_paint::DisplayList`
  in correct paint order. Measures text through `lean_paint::FontContext`.
  Exposes the document size for scrolling and hit-testing data for later.
- `lean_shell`: the `leanium` binary. Loads a URL (document, stylesheets,
  images, in parallel off the main thread), runs the pipeline and writes a
  PNG. `--stats` prints per-stage timings and memory.

## Engineering rules

- Each change keeps `cargo test -p <crate>` green and adds tests for new behaviour.
- No `unsafe` outside `lean_js` FFI and documented, tested arena internals.
- No panics on untrusted input: parse errors become values.
- Public items have doc comments. Commit messages: `area: what changed`.
- Parallel work: one agent per crate folder. Use your own target dir
  (`CARGO_TARGET_DIR=/Volumes/Predator/Caches/cargo-target/leanium-<crate>`).
  Only the coordinator edits the root `Cargo.toml`, `ARCHITECTURE.md` and
  `MILESTONES.md`.
