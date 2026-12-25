# Milestones

Status values: **done** (the code does it and a test or tool shows it),
**partly** (some of it works; the gap is named), **open** (not there, or no
result recorded in this repository). A criterion with a number is not marked
done unless a recorded result exists; the repository records none for the
Leanium side (results go to git-ignored directories), so those are **open**
until `tools/lt bench run` is run and its `results.md` says otherwise.

Checked against the code of 4a72eea on 25 December 2026, by reading. That state
had not been built or tested then, and its V8 snapshots were still those of
ff673ad. A test named here exists; that it passes there is not claimed.

Reference numbers for Chrome (headless, 1280x720, one page, macOS arm64,
Chrome for Testing 158 summed over all processes): example.com 502 MB, Hacker
News 508 MB, Wikipedia "Web browser" 862 MB. These come from an earlier version
of this file and were not re-measured for this update.

## M1: static pages, no JavaScript

| Criterion | Status | Where to look |
|---|---|---|
| `leanium --headless --screenshot out.png <url>` renders example.com, Hacker News and the Wikipedia article recognisably like Chrome (reviewed side by side) | partly | The command exists (`leanium --help`). Review is by eye: `tools/lt bench sheet DIR`, `tools/lt corpus run` (about 45 pages, worst first). Not decided automatically; no review is recorded here. |
| Peak memory under 40 MB (example.com, Hacker News), under 120 MB (Wikipedia) | open | Judged by `tools/lt bench run` (peak footprint); no result in the repository. A run of 22 December with an earlier state was below: 14.3, 15.4 and 21.4 MB. To be repeated. |
| Load-to-pixels at most Chrome's time (example.com, Hacker News), under 1.5x (Wikipedia) | open | Same tool (pairing A); no result in the repository. The run of 22 December met it, with 0.06 to 0.09 of Chrome's time. To be repeated. |
| A 100k-node document parses, styles and lays out in linear time | done | `crates/lean_dom/tests/linear.rs` (100k elements), `crates/lean_style/tests/scale.rs`, `crates/lean_layout/tests/scale.rs`; whole pages: scaling verdict of `tools/lt bench run` (worst doubling ratio under 2.3). |

What renders (evidence: `tools/refpages/`, 41 small pages, one topic each, drawn by `tools/lt refcheck`): block, inline, floats, positioned and sticky boxes,
tables, flex, grid, multi-column, forms, lists, writing modes, backgrounds,
borders, shadows, gradients, filters, masks, clip-path, transforms, container
queries, web fonts, text in many scripts, images, SVG shapes, shadow DOM.
Frames and canvas are drawn, too. Older reference sets still show them empty (`tools/README.md`).

## M2: JavaScript with V8

| Criterion | Status | Where to look |
|---|---|---|
| V8 embedded through the `v8` crate | done | `crates/lean_js/Cargo.toml`; `tests/embedder.rs` |
| DOM core bindings; timers, fetch, events | done | `crates/lean_js/tests/{dom,runtime,web,streams,clock}.rs`; with the shell: `crates/lean_shell/tests/{scripts,streaming}.rs` |
| More than the milestone asked: modules, workers, WebSocket, EventSource, MutationObserver, ResizeObserver, IntersectionObserver, shadow DOM, `crypto.subtle`, canvas 2D commands | done in `lean_js` | `crates/lean_js/tests/{workers,sockets,shadow,crypto,canvas,layout}.rs` |
| Per-tab policy: full JIT, or jitless with a heap cap for background tabs | partly | `JsMode::{Jit,Jitless}` and `max_old_space` exist (`lean_js::JsConfig`), `--jitless` works in the headless binary (`tests/jitless.rs`). The mode is set once per process (`JsConfig` says the first runtime decides for all), so a per-tab switch is not possible as built. The window freezes and discards background tabs instead (`lean_window/src/lifecycle.rs`). `tests/jitless.rs` tests `lean_js`, not the binary. |
| Hacker News and Wikipedia stay within the M1 memory limits plus 25 MB | open | `tools/lt bench run` with scripts on; no result in the repository. The run of 22 December had 31.5 MB for Wikipedia with scripts. To be repeated. |
| JS micro-benchmarks within 1.2x of Chrome with JIT on; DOM-heavy benchmarks at least as fast as Chrome | open | The suites exist (`tools/bench/js/micro.html`, `dom.html`; `crates/lean_js/examples/bench.rs`). `bench.py js` starts Chrome only, so there is no comparison. |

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
| Downloads, file inputs | done | `lean_shell/src/download.rs`, `lean_window/src/downloads.rs`, `lean_shell/src/session/files.rs`; `crates/lean_window/tests/downloads.rs` |
| Find in page, full screen | done | `lean_shell/src/session/find.rs`; `crates/lean_window/tests/{find,fullscreen}.rs`, `crates/lean_shell/tests/fullscreen.rs`. Review findings on both are open, see below. |
| Tabs come back after a crash | done | `leanium-watch`, `lean_window/src/{keep,recover}.rs`; `crates/lean_window/tests/recover.rs` |
| Private window, deleting browsing data | done | `--incognito`, `--clear-data`; `a_private_window_leaves_nothing` in `crates/lean_shell/tests/databases.rs`, `browsing_data_goes_with_two_presses` in `crates/lean_window/tests/browser.rs` |
| Persistent storage | done | Profile on disk keeps cookies with an expiry, HTTP cache, HSTS, protocol memory, V8 code caches (`crates/lean_net/tests/profile.rs`, `lean_shell/tests/profile.rs`). `localStorage` and IndexedDB are kept in the profile, by origin and top-level site (`lean_shell/src/{web_storage,databases}.rs`, `tests/{storage,databases}.rs`); `sessionStorage` lasts as long as its tab. On macOS the window encrypts its own profile with a key from the keychain (`lean_window/src/sealed.rs`); a profile given with `--profile` is not encrypted. |

## M4: the long tail

| Criterion | Status | Where to look |
|---|---|---|
| Media | open | The script side of `<video>` and `<audio>` exists (`lean_js` `prelude_media.js`, `tests/media.rs`), and `poster` is shown. No decoder, no sound, no playback. |
| Canvas | done | 2D: `lean_js` records the commands, `lean_paint` draws them, `lean_shell/src/canvas.rs` connects the two; `crates/lean_shell/tests/canvas.rs`. |
| Nested documents (`<iframe>`) | done | `lean_shell/src/frames.rs`: a frame of another origin has a thread and a script engine of its own, in the same process; `crates/lean_shell/tests/frames*.rs`. Review findings are open, see below. |
| IndexedDB | done | `lean_shell/src/databases.rs`; `crates/lean_js/tests/idb.rs`, `crates/lean_shell/tests/databases.rs` |
| Trusted types, `BroadcastChannel` | done | `crates/lean_shell/tests/{trusted_types,workers}.rs`, `crates/lean_js/tests/trusted.rs` |
| HTTP/3 | partly | In `lean_net` behind the cargo feature `http3`, which is off by default; `crates/lean_net/tests/h3.rs` |
| WebGL | open | `getContext('webgl')` returns null (`crates/lean_js/tests/canvas.rs`). |
| Service workers, shared workers | open | No service workers. `SharedWorker` is a stub that ends with an error event. (Dedicated workers exist.) |
| DevTools protocol | later | No code. `--js-console` and `--stats` are the only inspection tools. Not a criterion, see "Scope". |
| Extensions | later | No code. Not a criterion, see "Scope". |
| Process isolation | open | One process per browser; no mode for more. |
| web-platform-tests in CI | partly | `tools/lt wpt` runs and compares them (`tools/wpt/README.md`; first results in `tools/wpt/BASELINE.md`). There is no CI configuration. |

## Scope

Leanium is a whole browser, engine and window together. Not decided by Enrico,
but **assumed here**: settings, bookmarks and password storage belong to it and are
open; DevTools and extensions come later and are not a criterion.

## Criteria for the whole browser

Every row needs a run of the state it is claimed for. Limits marked with * are
proposals, not agreed.

| Criterion | Status | Decided by |
|---|---|---|
| Nothing gets worse | open for this state | `cargo test`; `tools/lt refcheck compare`; `tools/lt stats compare` (5 % time, 3 % memory); `tools/lt wpt compare` |
| Web platform tests, share of subtests passed | open | `tools/lt wpt run`. 23 December, earlier state: 61.6 % outside of `encoding` (`tools/wpt/BASELINE.md`). Goal 90 %* in every directory run there. Results of another browser over the same checkout are missing, and so are most CSS directories (values, variables, color, nesting, pseudo, multicol, writing modes, media queries) |
| Memory and time of single pages | open | M1 and M2: `tools/lt bench run` |
| Window against window: memory, scrolling, key to frame, no worse than Chrome | open | No tool here yet; `bench.py versus` on the branch `bench-chrome` has not been run |
| JavaScript against Chrome | open | M2; `bench.py js` has to start Leanium as well |
| Real pages load without a crash | open | `tools/lt corpus run`, about 45 pages; the pictures are judged by eye |
| Hostile and random input ends no process | open | `lean_dom/tests/hostile.rs`, `lean_js/tests/{fuzz,limits,security}.rs`, `lean_layout/src/{hostile,random}.rs`, `lean_net/tests/{hostile,random}.rs`. They exist, but see the findings below. No coverage-guided fuzzing |
| A crash ends one tab, not the browser | open | Needs process isolation. Until then `leanium-watch` brings the tabs back (`lean_window/tests/recover.rs`) |
| Process isolation: at most 8 MB more for a Wikipedia tab, 22 MB for the window at rest | open | Sum over all processes. `tools/lt bench run` reads the peak of one Leanium process only and has to be changed first |
| Media, accessibility, dialogs, permissions, page zoom, context menu, printing, spell check | open | No tool yet; a window script (`leanium-window --script`) for most, VoiceOver for accessibility |
| Settings, bookmarks, password storage (assumed, see "Scope") | open | No tool yet |
| Linux and Windows | open | Build and `cargo test` there |

## Open review findings

Faults of this state that reading the code has found. For all but the first there is a
repair on the branch named; none of these is merged, and none has been tested
with this state. The lists are those known on 25 December 2026, not a full audit.

| Finding | Repair |
|---|---|
| A page can end the process: V8 aborts when one call makes an array of more than 2^27 - 1 elements, as `split` does with a string of 134 MB (`lean_js/src/limits.rs`) | none; process isolation confines it |
| While a heap limit is lowered V8 has no callback for a moment; a full heap ends the process then | `wave25-js-heaps` |
| Each callback of a batch has a time budget of its own, so 2,000 hold a page for minutes | `wave25-js-r3` |
| Grid templates with more tracks than `taffy` counts end the process | `wave31-limits` |
| Layout: time that doubles with each level of nested grids and flex containers; gigabytes for repeated line names, nested grids, balanced flex lines and text from style; billions of steps for `rowspan` | `wave31-limits` |
| SVG: definitions that use each other, selectors inside of a drawing, and patterns, masks and filters have no limit on work or memory | `wave31-svg` |
| Fonts: point counts of WOFF2, sizes of glyph pictures and lines of a glyph are not checked before memory or time is spent | `wave31-svg` |
| Parser: attributes and namespaces are compared one by one, copies for `<selectedcontent>` come before the limit, names of ids and classes are kept without a limit | `wave31-dom` |
| Selectors nested in `:is()`, `:not()`, `:has()` are limited one by one, not together | `wave24-anim` |
| Frames: a blob made by a `data:` worker gets the origin of the document, so it can reach the page and its cookies; a removed document can lead its frame again; a failed frame keeps its old origin; blobs and `srcdoc` texts in the histories of frames have no common limit | `wave30-frames` |
| Find in page: script can tell from the pauses of its thread where a word is; matches cut off by a scrolling box are marked outside of it | `wave30-find` |

## Not yet

"No code" means a search of `crates/` finds nothing to run.

| Feature | State |
|---|---|
| Media playback, WebGL, service and shared workers, process isolation | See M4. |
| Dialogs | `alert`, `confirm` and `prompt` only write to the console; `confirm` answers no. No `beforeunload` question. |
| Permission questions | Only for full screen (a click is needed) and for files. `Notification` is always denied. |
| Page zoom, context menu | No code; the `contextmenu` event is sent. |
| Printing | No code; `print()` does nothing. |
| Accessibility tree | No code. |
| Spell check | No code (`spellcheck` is only an attribute name). |
| Settings, bookmarks, password storage | No code. |
| GPU compositing | An experiment, see M3. |
| Linux and Windows builds | No build or test elsewhere than macOS is recorded. `lean_sys` has Linux branches for memory and pressure, the window has Linux and Windows data-directory paths; the window clipboard and the allocator switch are macOS code. |
| DevTools, extensions | No code; later, see "Scope". |

## How to verify

`tools/lt` builds `leanium-tools` on first use (needs Blood, see `tools/README.md`) and runs it. Build the engine first:

    CARGO_TARGET_DIR=/Volumes/Predator/Caches/cargo-target/leanium-<name> cargo build -j 3 --release -p lean_shell -p lean_window -p lean_decode
    cargo test -p <crate>

- `tools/lt refcheck record DIR` then `tools/lt refcheck compare DIR --leanium NEW`: draws the 41 reference pages and the bench snapshots and says whether anything is drawn differently. Exit 1 on a difference.
- `tools/lt stats run`, `tools/lt stats compare OLD NEW`: runs `--stats` many times and says whether NEW is slower (5 %) or larger (3 %) than OLD.
- `tools/lt bench run [--runs 5]`: time and memory of Leanium against Chrome on example.com, Hacker News, Wikipedia and the generated scaling pages; writes `results.md` with the M1 verdicts. Needs `LEANIUM_BENCH_CHROME`. `bench report|sheet|compare|serve` work on its output.
- `tools/lt corpus run`: about 45 real pages, Leanium against Chrome, worst first; crashes and hangs are listed first.
- `tools/lt wpt run DIR [--filter css/css-grid]`, `tools/lt wpt compare BEFORE AFTER`: web platform tests; exit 1 when something that passed does not pass any more. Needs a checkout, see `tools/wpt/README.md`.
- `tools/lt trace DIR`: stages, late requests and console messages of one load.

Details and the meaning of every number: `tools/README.md`, `tools/bench/README.md`, `tools/corpus/README.md`.
