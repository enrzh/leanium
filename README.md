# Leanium

Leanium is an independent browser engine, written from the web specifications.
It has two equal goals: low memory and full speed. The engine is Rust, with V8
for JavaScript. It is early (version 0.0.1) and runs on macOS only. See
`MILESTONES.md` for what works, what is partly done and what is missing, and
`ARCHITECTURE.md` for how it is built.

## Build

    cargo build --release -p lean_shell -p lean_window -p lean_decode

On a machine with a shared target directory, use your own:

    CARGO_TARGET_DIR=/Volumes/Predator/Caches/cargo-target/leanium-<name> cargo build -j 3 --release -p lean_shell -p lean_window -p lean_decode

This produces two binaries in `<target>/release/`: `leanium` (headless) and
`leanium-window`. The first build downloads and unpacks V8 through the `v8`
crate; builds with and without the `pointer-compression` feature must not share
a target directory. Tests: `cargo test -p <crate>`.

## Run

Headless: load a page and write a PNG.

    leanium --headless --screenshot out.png [--width N] [--height N] [--scale F]
            [--full-page] [--stats] [--timeout SECONDS] [--no-images]
            [--no-js] [--jitless] [--js-budget-ms N] [--js-console]
            [--screenshot-at load|settled] [--local-only] [--profile DIR] <url>

`<url>` is an http(s) URL, a file path, or a `file:` or `data:` URL.
`--stats` prints per-stage timings and memory; `--no-js` runs no scripts;
`--jitless` runs V8 without machine code; `--local-only` contacts only this
machine (for tests on saved pages); `--profile DIR` keeps cookies and the HTTP
cache there (by default nothing is kept). `leanium --help` is the reference.

Window:

    leanium-window [OPTIONS] [URL]

Options: `--size WxH`, `--scale N`, `--search-url URL`, `--http-cache-mb N`,
`--no-images`, `--console`, `--freeze-after S`, `--discard-after S`,
`--memory-budget MB`, `--raster-threads N`, `--profile DIR`, `--incognito`,
`--clear-data`, `--script FILE`, `--compositor cpu|gpu`, `--offscreen`.
Tabs in the background are frozen and discarded in steps; see "Tab lifecycle"
in `ARCHITECTURE.md`. `--script FILE` drives the browser from a text file
(commands are listed in `crates/lean_window/src/script.rs`) and works with
`--offscreen` without a window. `--compositor gpu` needs a build with the
cargo feature `gpu`. By default the window keeps a profile in the user's data
directory; `--incognito` keeps nothing.

## Tools

`tools/lt` builds and runs the measuring tools (written in Blood; see
`tools/README.md`):

- `tools/lt refcheck record|compare DIR`: does a build draw what an earlier one drew? Uses the 41 pages in `tools/refpages/`.
- `tools/lt stats run|compare`: timings and memory over many runs; is B slower or larger than A?
- `tools/lt bench run|report|sheet|compare|serve`: time and memory against Chrome, and scaling. Needs `LEANIUM_BENCH_CHROME`.
- `tools/lt corpus run|report|list`: about 45 real pages, Leanium against Chrome.
- `tools/lt trace DIR`: stages and requests of one load.
- `python3 tools/bench/bench.py`: makes the benchmark pages and runs the JS suites in Chrome.

## Repository layout

    crates/lean_sys     OS calls, page-backed arrays, memory pressure
    crates/lean_mem     budgeted caches, compression, pressure controller
    crates/lean_dom     arena DOM, HTML parser
    crates/lean_net     HTTP/1.1 and HTTP/2, TLS, cache, cookies, WebSocket, profile
    crates/lean_style   CSS, selectors, cascade
    crates/lean_paint   fonts, images, SVG, display lists, software raster
    crates/lean_layout  box tree and layout
    crates/lean_js      V8 embedding and web APIs
    crates/lean_shell   page loading, security model, `leanium` binary
    crates/lean_window  window, tabs, tiles, `leanium-window` binary
    tools/              lt, bench, corpus, refpages
    ARCHITECTURE.md     design and rules
    MILESTONES.md       status and how to verify
    AGENTS.md           working rules for contributors and agents

## Licence

MIT or Apache-2.0, at your option: `LICENSE-MIT`, `LICENSE-APACHE`. Third-party
dependencies keep their own licences (permissive only; see `ARCHITECTURE.md`).
