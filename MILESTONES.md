# Milestones

Status values: **done** (the code does it and a test or tool shows it),
**partly** (some of it works; the gap is named), **open** (not there, or no
result recorded in this repository). A criterion with a number is not marked
done unless a recorded result exists; the repository records none for the
Leanium side (results go to git-ignored directories), so those are **open**
until `tools/lt bench run` is run and its `results.md` says otherwise.

## State of this branch

Three states are told apart here, all of 25 December 2026:

| State | Commit | What is known |
|---|---|---|
| join46 | 0b04684b | **Built and tested**, see below. |
| join47 | cf1b4463 | join46 and wave37 (security, network, decoder processes, `MediaSource`). **Merged, not built.** Marked "not built yet" in this file. |
| wave38-docs | this file | On top of cf1b4463: `place-content`, ellipsis, a document for a picture in a frame. **Not built.** |

Tests of join46 (`cargo test --release -p <crate>`, logs in
`/Volumes/Predator/Caches/tmp/leanium/join46/`). The first run began on ecc36bb2, before
the last eight commits; the parts that had failures were run again with the
repairs. So the crates in the first two rows, `lean_js` and most tests of
`lean_net` and `lean_shell` were not run on the final commit:

| Crate | Passed | Failed | Log |
|---|---:|---:|---|
| `lean_sys`, `lean_mem`, `lean_dom` | 52, 42, 144 | 0 | `test-*.log` |
| `lean_layout`, `lean_paint`, `lean_ipc` | 361, 335, 29 | 0 | `test-*.log` |
| `lean_js` | 554 | 0 | `test-lean_js.log` |
| `lean_net` | 366 | 1 | `test-lean_net.log`: `preconnect_parks_connections_that_requests_then_use`; `--test pool` alone passed later, 22 of 22 (`test2-net_pool.log`) |
| `lean_style` | 283 | 0 | `test2-lean_style.log`; 2 failures in the first run |
| `lean_shell` | 739 | 1 | `test-lean_shell.log`: `the_parts_of_a_bar`; its library, animation, session and media tests passed after the repair, 275 (`test2-shell_lib.log`) |
| `lean_window` | 194 | 1 | `test2-lean_window.log`: `a_page_is_shown_from_its_own_process`; passed after the repair in 0b04684b (`test3-pp.log`) |

`tools/lt refcheck` against
the references of 24 December: 47 of 48 pages identical, `multicol` differs
(`refcheck-w46/report.json`).

What the tables below say was read in the code of cf1b4463. A test named there
exists; the runs above say whether it passed.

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
| 60 fps scrolling on the milestone pages; input-to-frame latency no worse than Chrome | open | Frame times are measured (`lean_window/src/stats.rs`, `leanium-driver --script` with `glide`, `--offscreen`); no comparison with Chrome is recorded. |
| Forms | done | `crates/lean_shell/src/session/forms.rs`, `tests/session.rs` |
| Cookies | done | `lean_net` `MemoryCookieJar` and `Profile::cookie_jar`; `crates/lean_net/tests/cookies.rs` |
| HTTP cache | done | memory and disk tiers, partitioned by site: `crates/lean_net/tests/{cache,cachemode,cachepass}.rs` |
| Downloads, file inputs | done | `lean_shell/src/download.rs`, `lean_window/src/downloads.rs`, `lean_shell/src/session/files.rs`; `crates/lean_window/tests/downloads.rs` |
| Find in page, full screen | done | `lean_shell/src/session/find.rs`; `crates/lean_window/tests/{find,fullscreen}.rs`, `crates/lean_shell/tests/fullscreen.rs`. |
| Dialogs, `beforeunload` | done | `lean_shell/src/dialogs.rs`, `lean_window/src/browser/{dialogs,leave}.rs`; `crates/lean_window/tests/dialogs.rs` |
| Settings, bookmarks | done | `lean_window/src/{settings,bookmarks,import}.rs`: search engine, start page, tabs to open again; bookmarks with import of an exported file |
| Printing | partly | "Save as PDF", on A4, at most 40 sheets, text as pictures: `lean_shell/src/{pdf,session/print}.rs`; `crates/lean_shell/tests/print.rs`. No printer. |
| An app to start | done | `tools/make-app` makes `Leanium.app`, signed ad hoc. Not notarized, no updates. |
| Tabs come back after a crash | done | `leanium-watch`, `lean_window/src/{keep,recover}.rs`; `crates/lean_window/tests/recover.rs` |
| Private window, deleting browsing data | done | `--incognito`, `--clear-data`; `a_private_window_leaves_nothing` in `crates/lean_shell/tests/databases.rs`, `browsing_data_goes_with_two_presses` in `crates/lean_window/tests/browser.rs` |
| Persistent storage | done | Profile on disk keeps cookies with an expiry, HTTP cache, HSTS, protocol memory, V8 code caches (`crates/lean_net/tests/profile.rs`, `lean_shell/tests/profile.rs`). `localStorage` and IndexedDB are kept in the profile, by origin and top-level site (`lean_shell/src/{web_storage,databases}.rs`, `tests/{storage,databases}.rs`); `sessionStorage` lasts as long as its tab. On macOS the window encrypts its own profile with a key from the keychain (`lean_window/src/sealed.rs`); a profile given with `--profile` is not encrypted. |

## M4: the long tail

| Criterion | Status | Where to look |
|---|---|---|
| Audio and video files | partly | MP3, AAC, WAV, FLAC, and H.264 in MP4, on macOS, with `controls`: `lean_shell/src/{media,film,mp4,controls}.rs`; `crates/lean_shell/tests/media.rs`, `crates/lean_window/tests/media.rs` (built and tested in join46). No WebM, VP9, AV1 film, Opus, HLS or DRM. |
| `MediaSource` | partly, not built yet | H.264 and AAC in fragmented MP4: `lean_shell/src/{mse,mse_play,fmp4}.rs`, `lean_sys/src/aac.rs` (8f1c58ad, fa01e118, af87594a, d227d04e). |
| Decoders of the system in fenced processes | not built yet | `lean_decode`, `leanium-decode`; `crates/lean_decode/tests/decode.rs` (9ab8e9f7, c411f481, 7b82e9e6). In join46 they still run in the process of the page. |
| Canvas | done | 2D: `lean_js` records the commands, `lean_paint` draws them, `lean_shell/src/canvas.rs` connects the two; `crates/lean_shell/tests/canvas.rs`. |
| Nested documents (`<iframe>`) | done | `lean_shell/src/frames.rs`: a frame of another origin has a thread and a script engine of its own, in the same process; `crates/lean_shell/tests/frames*.rs`. |
| IndexedDB | done | `lean_shell/src/databases.rs`; `crates/lean_js/tests/idb.rs`, `crates/lean_shell/tests/databases.rs` |
| Trusted types, `BroadcastChannel` | done | `crates/lean_shell/tests/{trusted_types,workers}.rs`, `crates/lean_js/tests/trusted.rs` |
| HTTP/3 | partly | In `lean_net` behind the cargo feature `http3`, which is off by default; `crates/lean_net/tests/h3.rs` |
| WebGL | experiment, off by default | Without `--webgl` or the setting `getContext('webgl')` returns null (`crates/lean_shell/tests/webgl_off.rs`). With it `leanium-gpu` draws both versions, also for `OffscreenCanvas` and in workers, a fenced process (`lean_gpu`, not built yet), also for page processes: `crates/lean_gpu/tests/gpu.rs`, `crates/lean_shell/tests/webgl.rs`, `crates/lean_window/tests/page_webgl.rs`. |
| Service workers, shared workers | partly | Service workers: `lean_shell/src/service.rs`. `SharedWorker` (`service/shared.rs`, `lean_shell/tests/shared_workers.rs`, `lean_window/tests/page_shared_workers.rs`): one for the documents of an origin in a partition, not for `data:` URLs and not from `about:` documents. |
| DevTools protocol | later | No code. `--js-console` and `--stats` are the only inspection tools. Not a criterion, see "Scope". |
| Extensions | partly | Manifest version 3 from the Chrome Web Store, a folder, `.zip` or `.crx`, off until allowed: `lean_window/src/ext`, see "Extensions" in `ARCHITECTURE.md` for what works and what does not. As a whole (content script, background, popup, storage, messages, restart, store, drop): `crates/lean_window/tests/extensions.rs`; single interfaces: `crates/lean_shell/tests/extensions.rs`. The tests use extensions made for them; of others only uBlock Origin Lite was installed once, from the real store. No `nativeMessaging`, no updates. Not a criterion, see "Scope". |
| Process isolation | partly | `leanium-window --page-processes`, an experiment that is off by default: a page in a fenced process without network and profile (`leanium-page`, `lean_ipc`; `crates/lean_window/tests/page_{process,ui,sockets,media,frames}.rs`). Frames of other sites have processes of their own. Cookies for scripts, storage, databases and answers in parts and also last words, `BroadcastChannel` and service workers are written but not built (`page_{storage,streams,ends,services}.rs`), as are long pages, icons and what a crashed page says (`page_gaps.rs`), see "Processes" in `ARCHITECTURE.md`. By default all pages share one process. |
| web-platform-tests in CI | partly | `tools/lt wpt` runs and compares them (`tools/wpt/README.md`; first results in `tools/wpt/BASELINE.md`). There is no CI configuration. |

## Scope

Leanium is a whole browser, engine and window together. Not decided by Enrico,
but **assumed here**: settings, bookmarks and password storage belong to it, of
which password storage is open; DevTools and extensions are not a criterion.

## Criteria for the whole browser

Every row needs a run of the state it is claimed for. Limits marked with * are
proposals, not agreed.

| Criterion | Status | Decided by |
|---|---|---|
| Nothing gets worse | open for this state | `cargo test`; `tools/lt refcheck compare`; `tools/lt stats compare` (5 % time, 3 % memory); `tools/lt wpt compare` |
| Web platform tests, share of subtests passed | open | `tools/lt wpt run`. 23 December, earlier state: 61.6 % outside of `encoding` (`tools/wpt/BASELINE.md`). Goal 90 %* in every directory run there. 25 December, a state before join46 (binary 1d45a24a), only `custom-elements`, `shadow-dom`, four CSS directories and parts of `web-animations` and `dom`: 28,785 of 32,605, 88.3 % (`join44fix/f/summary.md`). The two runs cover other directories and cannot be compared. No run of join46. Results of another browser over the same checkout are missing |
| Memory and time of single pages | open | M1 and M2: `tools/lt bench run` |
| Window against window: memory, scrolling, key to frame, no worse than Chrome | open | No tool here yet; `bench.py versus` on the branch `bench-chrome` has not been run |
| JavaScript against Chrome | open | M2; `bench.py js` has to start Leanium as well |
| Real pages load without a crash | open | `tools/lt corpus run`, about 45 pages; the pictures are judged by eye |
| Hostile and random input ends no process | open | `lean_dom/tests/hostile.rs`, `lean_js/tests/{fuzz,limits,security}.rs`, `lean_layout/src/{hostile,random}.rs`, `lean_net/tests/{hostile,random}.rs`. They exist, but see the findings below. No coverage-guided fuzzing |
| A crash ends one tab, not the browser | open | Needs process isolation by default. Until then `leanium-watch` brings the tabs back (`lean_window/tests/recover.rs`) |
| Process isolation: at most 8 MB more for a Wikipedia tab, 22 MB for the window at rest | open | Sum over all processes. `tools/lt bench run` reads the peak of one Leanium process only and has to be changed first |
| Accessibility, permissions, page zoom, context menu, spell check | open | No tool yet; a window script (`leanium-driver --script`) for most, VoiceOver for accessibility |
| Password storage (assumed, see "Scope") | open | No tool yet |
| Linux and Windows | open | Build and `cargo test` there |

## Review findings

Faults that reading the code has found, with the lists known on 25 December
2026, not a full audit. The repairs of the earlier list are all merged and in
the built state join46: `wave24-anim`, `wave25-js-heaps`, `wave25-js-r3`,
`wave30-find`, `wave30-frames`, `wave31-dom`, `wave31-limits`, `wave31-svg`. Those of
wave37 (`ARCHITECTURE.md`, "Security layer") are merged and not built.

Open:

| Finding | Repair |
|---|---|
| A page can end the process: V8 aborts when one call makes an array of more than 2^27 - 1 elements, as `split` does with a string of 134 MB (`lean_js/src/limits.rs`) | none; process isolation confines it |
| The optimizing compilers of V8 work on the thread of the page (dba6bf08, e540f5b3), because a compiler thread that finds the heap limit reached ends the process. This costs the page their time; how much is not recorded | `wave36-v8` (d5b950ac) lets them have their threads again. Not merged. Tried on top of join46, `a_page_cannot_raise_its_limit` of `lean_js/tests/limits.rs` failed in 7 of the first 8 runs (`join46/v8.out`) |
| Hosts in ASCII with an invalid `xn--` label are refused | `wave45-idna` accepts them, see `ARCHITECTURE.md`, "Hosts"; not built when written |

## Not yet

"No code" means a search of `crates/` finds nothing to run.

| Feature | State |
|---|---|
| WebGL by default, service and shared workers, other media formats, process isolation by default | See M4. |
| Permission questions | Only for full screen (a click is needed) and for files. `Notification` is always denied. |
| Page zoom | Cmd +, -, 0 from 25 to 500 %, kept by host; **done**: `lean_window/tests/zoom_menu.rs`, 13 of 13 passed on 2 January 2027 (4 about this, 7 about the context menu, 2 about addresses and new tabs), `src/zoom.rs`. Frames of other sites in page processes stop at 8 device pixels for each of the page. |
| Trackpad | Pinch zoom from 1 to 5 times without a new layout, sharp parts at rest, `visualViewport`, `touch-action`; pull beyond the end; swipe back and forward with a picture; **done**: `lean_window/tests/pinch.rs`, 12 of 12 passed on 2 January 2027. Sticky parts and frames of other sites in page processes stay blurred when magnified. |
| Context menu | Links, pictures, videos, selected text, fields and the page itself, in English and German; a picture is copied as such or by its address; where there is no room for all entries the wheel and the keys scroll them. **done**: 7 of the tests in `lean_window/tests/zoom_menu.rs`, all passed on 2 January 2027. No menu in frames of other sites in page processes. |
| Printing | Only as a PDF file, see M3. |
| Accessibility tree | No code. |
| Spell check | No code (`spellcheck` is only an attribute name). |
| Password storage | Saved in encrypted profiles after a question in the bar, offered on the same origin, filled after a click or a key; **done**: `lean_window/tests/passwords.rs`, 15 of 15 passed on 2 January 2027 (2 of them about addresses). New ones are made for a field that wants one, from the system's random numbers; `about:passwords` lists, shows, copies, changes and deletes them, marks weak and reused ones, reads the CSV files of Chrome, Safari, Firefox and Bitwarden and writes one; **done**: `lean_window/tests/vault.rs`, 6 of 6 passed on 2 January 2027. In frames only after a choice from the list, which names the whole origin of the frame. `about:passwords` and the question in the bar are in English only. |
| GPU compositing | An experiment, see M3. |
| Linux and Windows builds | No build or test elsewhere than macOS is recorded. `lean_sys` has Linux branches for memory and pressure, the window has Linux and Windows data-directory paths; the window clipboard and the allocator switch are macOS code. |
| DevTools | A panel (F12, written, not verified for this file); no protocol, see M4. |
| Extensions | In part, see M4: no `nativeMessaging`, `cookies` or `downloads`, no updates of them. |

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
