# Milestones

Status values: **done** (the code does it and a test or tool shows it),
**partly** (some of it works; the gap is named), **open** (not there, or no
result recorded in this repository). A criterion with a number is not marked
done unless a recorded result exists; the repository records none for the
Leanium side (results go to git-ignored directories), so those are **open**
until `tools/lt bench run` is run and its `results.md` says otherwise.

Reference numbers for Chrome (headless, 1280x720, one page, macOS arm64,
Chrome for Testing 158 summed over all processes): example.com 502 MB, Hacker
News 508 MB, Wikipedia "Web browser" 862 MB. These come from an earlier version
of this file and were not re-measured for this update.

## M1: static pages, no JavaScript

| Criterion | Status | Where to look |
|---|---|---|
| `leanium --headless --screenshot out.png <url>` renders example.com, Hacker News and the Wikipedia article recognisably like Chrome (reviewed side by side) | partly | The command exists (`leanium --help`). Review is by eye: `tools/lt bench sheet DIR`, `tools/lt corpus run` (about 45 pages, worst first). Not decided automatically; no review is recorded here. |
| Peak memory under 40 MB (example.com, Hacker News), under 120 MB (Wikipedia) | open | Judged by `tools/lt bench run` (peak footprint); no result in the repository. |
| Load-to-pixels at most Chrome's time (example.com, Hacker News), under 1.5x (Wikipedia) | open | Same tool (pairing A); no result in the repository. |
| A 100k-node document parses, styles and lays out in linear time | done | `crates/lean_dom/tests/linear.rs` (100k elements), `crates/lean_style/tests/scale.rs`, `crates/lean_layout/tests/scale.rs`; whole pages: scaling verdict of `tools/lt bench run` (worst doubling ratio under 2.3). |

What renders (evidence: `tools/refpages/`, 41 small pages, one topic each, drawn by `tools/lt refcheck`): block, inline, floats, positioned and sticky boxes,
tables, flex, grid, multi-column, forms, lists, writing modes, backgrounds,
borders, shadows, gradients, filters, masks, clip-path, transforms, container
queries, web fonts, text in many scripts, images, SVG shapes, shadow DOM.
Known gaps recorded there: empty `<iframe>` frames and canvas.

## M2: JavaScript with V8

| Criterion | Status | Where to look |
|---|---|---|
| V8 embedded through the `v8` crate | done | `crates/lean_js/Cargo.toml`; `tests/embedder.rs` |
| DOM core bindings; timers, fetch, events | done | `crates/lean_js/tests/{dom,runtime,web,streams,clock}.rs`; with the shell: `crates/lean_shell/tests/{scripts,streaming}.rs` |
| More than the milestone asked: modules, workers, WebSocket, EventSource, MutationObserver, ResizeObserver, IntersectionObserver, shadow DOM, `crypto.subtle`, canvas 2D commands | done in `lean_js` | `crates/lean_js/tests/{workers,sockets,shadow,crypto,canvas,layout}.rs` |
| Per-tab policy: full JIT, or jitless with a heap cap for background tabs | partly | `JsMode::{Jit,Jitless}` and `max_old_space` exist (`lean_js::JsConfig`), `--jitless` works in the headless binary (`tests/jitless.rs`). The mode is set once per process (`JsConfig` says the first runtime decides for all), so a per-tab switch is not possible as built. The window freezes and discards background tabs instead (`lean_window/src/lifecycle.rs`). `tests/jitless.rs` tests `lean_js`, not the binary. |
| Hacker News and Wikipedia stay within the M1 memory limits plus 25 MB | open | `tools/lt bench run` with scripts on; no result recorded. |
| JS micro-benchmarks within 1.2x of Chrome with JIT on; DOM-heavy benchmarks at least as fast as Chrome | open | The suites exist (`tools/bench/js/micro.html`, `dom.html`; `crates/lean_js/examples/bench.rs`). `bench.py js` still reports Leanium as "not supported yet", so no comparison is recorded. |

## M3: a usable window

| Criterion | Status | Where to look |
|---|---|---|
| Window, input, scrolling, navigation, tabs | done | `leanium-window` (`--help`); `crates/lean_window/tests/{browser,window}.rs` (`window.rs` is skipped where no window can open); address bar, history, tab strip in `lean_window/src/{urlbar,history,ui}.rs` |
| Tab lifecycle: hidden, frozen, discarded, memory budget | done | `lean_window/src/lifecycle.rs`; script commands `freeze-tabs`, `discard-tabs`, `expect-tab` (`lean_window/src/script.rs`); `crates/lean_shell/src/session/freeze_tests.rs` |
| GPU compositing | open | Only an experiment behind the cargo feature `gpu` (`--compositor gpu`, `lean_window/src/gpu.rs`). Software tiles on raster threads are what runs. |
| 60 fps scrolling on the milestone pages; input-to-frame latency no worse than Chrome | open | Frame times are measured (`lean_window/src/stats.rs`, `--script` with `glide`, `--offscreen`); no comparison with Chrome is recorded. |
| Forms | done | `crates/lean_shell/src/session/forms.rs`, `tests/session.rs` |
| Cookies | done | `lean_net` `MemoryCookieJar` and `Profile::cookie_jar`; `crates/lean_net/tests/cookies.rs` |
| HTTP cache | done | memory and disk tiers, partitioned by site: `crates/lean_net/tests/{cache,cachemode,cachepass}.rs` |
| Persistent storage | partly | Profile on disk keeps cookies with an expiry, HTTP cache, HSTS, protocol memory, V8 code caches (`crates/lean_net/tests/profile.rs`, `lean_shell/tests/profile.rs`). `localStorage` and `sessionStorage` exist but live only in the page's memory (no host hook to store them). Profile encryption exists in `lean_net` and is not switched on by either binary. |

## M4: the long tail

| Criterion | Status | Where to look |
|---|---|---|
| Media | open | `<video>`, `<audio>` are boxes of default size; only `poster` is loaded. No decoder, no playback. |
| Canvas | partly | Script side: `lean_js` records 2D commands. Raster side: `lean_paint` draws them into surfaces (`crates/lean_paint/tests/canvas.rs`). `lean_shell` does not connect the two, so `getContext` returns null in pages. |
| WebGL | open | `getContext('webgl')` returns null (`crates/lean_js/tests/canvas.rs`). |
| Service workers | open | No code. (Dedicated workers exist.) |
| DevTools protocol | open | No code. `--js-console` and `--stats` are the only inspection tools. |
| Extensions | open | No code. |
| Optional process isolation | open | One process per browser; no mode for more. |
| web-platform-tests in CI | open | No CI configuration and no WPT runner in the repository. Tests are `cargo test` plus `tools/lt refcheck`. |

## Not yet

Checked against the code on this branch. "No code" means a search of `crates/` finds nothing to run.

| Feature | State |
|---|---|
| iframes | Box only (300x150 replaced element, 1 px border from the user-agent sheet); no nested document. Design note in the `lean_dom` crate docs. `tools/refpages/iframes.html` records the gap. |
| Canvas display | See M4: commands and surfaces exist, not connected. |
| Media elements | See M4. |
| IndexedDB | No code. |
| WebGL | No code. |
| Extensions | No code. |
| Printing | No code. |
| Accessibility tree | No code. |
| Linux and Windows builds | No build or test elsewhere than macOS is recorded. `lean_sys` has Linux branches for memory and pressure, the window has Linux and Windows data-directory paths; the window clipboard and the allocator switch are macOS code. |
| Spell check | No code (`spellcheck` is only an attribute name). |
| Downloads interface | No code; the shell counts bytes downloaded for statistics only. |
| DevTools | No code. |
| Also | Service workers, HTTP/3 (note in `lean_net` docs), GPU raster, persistent `localStorage`, encrypted profiles in use. |

## How to verify

`tools/lt` builds `leanium-tools` on first use (needs Blood, see `tools/README.md`) and runs it. Build the engine first:

    CARGO_TARGET_DIR=/Volumes/Predator/Caches/cargo-target/leanium-<name> cargo build -j 3 --release -p lean_shell -p lean_window
    cargo test -p <crate>

- `tools/lt refcheck record DIR` then `tools/lt refcheck compare DIR --leanium NEW`: draws the 41 reference pages and the bench snapshots and says whether anything is drawn differently. Exit 1 on a difference.
- `tools/lt stats run`, `tools/lt stats compare OLD NEW`: runs `--stats` many times and says whether NEW is slower (5 %) or larger (3 %) than OLD.
- `tools/lt bench run [--runs 5]`: time and memory of Leanium against Chrome on example.com, Hacker News, Wikipedia and the generated scaling pages; writes `results.md` with the M1 verdicts. Needs `LEANIUM_BENCH_CHROME`. `bench report|sheet|compare|serve` work on its output.
- `tools/lt corpus run`: about 45 real pages, Leanium against Chrome, worst first; crashes and hangs are listed first.
- `tools/lt trace DIR`: stages, late requests and console messages of one load.

Details and the meaning of every number: `tools/README.md`, `tools/bench/README.md`, `tools/corpus/README.md`.
