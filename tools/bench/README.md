# Leanium benchmark harness

Decides whether milestone M1 (see `MILESTONES.md`) is met. Python 3 standard
library only (tested with 3.9), macOS only (`footprint`, `/usr/bin/time -l`).
Everything under `tools/bench/` is independent of the Cargo workspace.

## Setup

```sh
export LEANIUM_BENCH_CHROME="/path/to/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
export LEANIUM_BENCH_LEANIUM=/path/to/target/release/leanium     # or pass --leanium
CARGO_TARGET_DIR=<dir> cargo build -j 4 --release -p lean_shell   # builds the engine
```

There is no built-in Chrome path; without `--chrome` or `LEANIUM_BENCH_CHROME`
the harness stops with an error. Chrome for Testing is recommended (no profile
side effects, fixed version). Every Chrome instance gets a throw-away
`--user-data-dir` (`lbench-prof-*` in the system temp dir), is started in its
own process group, and is killed and deleted in a `finally` block and at exit.

## Commands

```sh
python3 tools/bench/bench.py snapshot https://example.com/ tools/bench/snapshots/example
python3 tools/bench/bench.py serve    tools/bench/snapshots/example      # prints "PORT n"
python3 tools/bench/bench.py gen paragraphs 100000 /tmp/p100k           # paragraphs | table | cards
python3 tools/bench/bench.py run [--pages pages.json] [--runs 5] [--out DIR]
        [--leanium PATH] [--chrome PATH] [--snapshots DIR] [--live]
        [--chrome-js on|off] [--settle 1.5] [--only a,b] [--skip-chrome]
        [--skip-chrome-scaling]
python3 tools/bench/bench.py sheet DIR          # sheet.html: Leanium | Chrome per page
python3 tools/bench/bench.py compare l.png c.png
python3 tools/bench/bench.py js [--runs 5] [--out DIR]
```

`run` writes `DIR/results.json` (all raw runs plus medians), `DIR/results.md`,
`DIR/sheet.html` and `DIR/shots/<page>.{leanium,chrome}.png` (from the last
run). Missing snapshots are created automatically on first use (this is the
only step that needs the network); generated pages are created locally.
`out/`, `snapshots/` and PNGs are git-ignored; never commit results.

### Pages

`pages.json` lists the default set: example.com, news.ycombinator.com,
en.wikipedia.org/wiki/Web_browser and three generated families, each at four
sizes that double (`paragraphs` 12.5k-100k `<p>`, `table` 1.25k-10k rows x 6
cells, `cards` 1.25k-10k cards split between a flex-wrap wall and a 6-column
grid). A page entry is `{"name","url"}` or `{"name","kind":"scaling",
"generator","sizes":[...]}`.

### Snapshot mode (default) and live mode

`snapshot` fetches the HTML with `urllib` (generic User-Agent, gzip decoded),
rewrites every reference (`src`, `href` of stylesheets/icons/preloads,
`srcset`, `poster`, CSS `url()` and `@import` recursively, inline `<style>`
and `style=""`) to `/r/<hash>_<name>` paths, removes `<base>`, `integrity` and
`crossorigin`, and stores a `manifest.json` with content types. Video and audio
are not saved. `serve` holds the whole snapshot in memory and answers from
127.0.0.1 with `Content-Length`, keep-alive and `Cache-Control: no-store`; it
runs as a child process so its CPU use is not in the harness's process. It
counts requests and 404s (reported as warnings).

In snapshot mode Chrome runs with
`--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1` so nothing can reach
the real network. `--live` uses the real URLs and no host blocking.

## What every number means

All times are `perf_counter` wall clock in milliseconds, medians over `--runs`
with `[min-max]`. Each page and browser gets one extra warm-up run first
(recorded as `warmup` in results.json, excluded from the statistics). Runs alternate
Leanium, Chrome, Leanium, Chrome, never concurrently. Viewport: 1280x720,
device scale 1, light colour scheme (Chrome is told `prefers-color-scheme: light`).

**Leanium** (`leanium --headless --screenshot out.png --width 1280 --height 720 --stats URL`):

- `wall` : spawn to process exit with the PNG written (includes process start-up, fetch, all stages, PNG encode).
- `minus encode` : `wall` minus `time_ms.encode` from `--stats`: "pixels in memory".
- `parse+style+layout` : sum of those three stage timings from `--stats`; used for the scaling test because fixed start-up cost hides non-linear behaviour in `wall`.
- `start-up floor` : `wall` for a trivial `data:` page.
- `peak footprint` : "peak memory footprint" from `/usr/bin/time -l` on a separate invocation, i.e. the lifetime maximum of macOS `phys_footprint`. **This is the number the 40/40/120 MB limits are judged on.**
- `max RSS` : "maximum resident set size" from `time -l`, cross-checked against `peak_rss` from `--stats` (same metric, two sources; >10% difference raises a warning). RSS is *not* footprint (it counts file-backed clean pages) and is shown only for the cross-check.

**Chrome** (two separate launches per run):

- *CDP session*: `--remote-debugging-port=0`, port read from `DevToolsActivePort`, WebSocket client in `lbench/ws.py` (masked frames, fragmentation, no Origin header).
  - `launch->DevTools ready` : process spawn until the page target answers = browser cold-start cost.
  - `navigate->load` : `Page.navigate` sent until `Page.loadEventFired` (browser already running, cold renderer).
  - `navigate->screenshot` (pairing B) : `Page.navigate` sent until `Page.captureScreenshot` returned, so it includes a frame and Chrome's PNG encode.
  - `nt_*`, `fcp` : `PerformanceNavigationTiming` values kept in results.json (responseEnd, DOMContentLoaded, load, first-contentful-paint).
  - Memory: after the screenshot, and again after 50% and 100% of `--settle` seconds, the harness lists the processes (ppid tree below the launched pid united with every process whose command line contains the profile directory's unique name; any difference is a warning) and calls `footprint -f bytes -j` with **all pids in one invocation**, using its de-duplicated `total footprint`. A run is flagged if `footprint` did not report a requested pid. `total (peak sample)` is the maximum of the three samples, `total (settled)` the last. `processes` is the number of processes found. `renderer(s) sum` is the de-duplicated footprint of all `--type=renderer` processes together (headless Chrome often keeps a spare renderer; all are counted), `largest renderer` the biggest single one. The sum of per-process `phys_footprint_peak` (a non-de-duplicated upper bound) is kept in results.json as `mem_peaksum_mb`.
- *One-shot*: `chrome --headless=new --screenshot=out.png URL`, spawn to exit (pairing A).

### M1 verdicts

- Memory: median Leanium peak footprint < 40 / 40 / 120 MB.
- Load-to-pixels, **verdict pairing A**: Leanium `wall` / Chrome one-shot wall, both fresh process to PNG on disk; allowed 1.0x (example, Hacker News) and 1.5x (Wikipedia). Pairing B (Leanium `minus encode` / Chrome `navigate->screenshot`) is shown for information: it is stricter for Leanium because Chrome's browser start-up is excluded while Leanium's process start-up is included.
- Scaling: for each generator the ratio of median `parse+style+layout` between consecutive sizes (each size doubles); pass if the worst ratio is < 2.3.
- Rendering: never decided automatically. The table says **HUMAN REVIEW**; use `sheet.html`.

### Screenshot similarity (coarse smoke test, not proof of correct rendering)

`lbench/png.py` decodes PNGs (zlib, filters 0-4, colour types 0/2/3/4/6) and
checks both images are exactly 1280x720. `grid diff` is the mean absolute
colour difference of a 64x36 downscale; `ink diff` is the mean absolute
difference of text-ink coverage (share of pixels that differ from the image's
most common colour by more than 48 luminance levels) over 16x9 regions. Flags:
`blank` (Leanium has no ink but Chrome does), `mostly different` (grid > 0.15 or
ink > 0.08), `similar` (grid < 0.05 and ink < 0.03), otherwise `partly similar`.
Thresholds are arbitrary. A `similar` flag does not mean the page is correct and
a bad flag does not mean it is wrong (anti-aliasing, fonts, a missing image).
It can never produce an M1 pass.

### JS suites

`bench.py js` runs `js/micro.html` (pure JS: fib, loops, strings, sort, Map,
JSON, regexp, typed arrays, closures) and `js/dom.html` (create/append/query/
mutate/remove 100k nodes) in Chrome and writes `js_results.{json,md}`. Pages
report through `window.__benchResult` and the title. Leanium has no JavaScript
yet: the harness probes for it (`--help`, `--stats` keys) and records "not
supported" without computing ratios.

## Known sources of error

- **Placeholder engine.** Until the layout crate lands, Leanium does much less than Chrome; its numbers are not yet meaningful for M1.
- **Chrome runs JavaScript, Leanium does not.** Use `--chrome-js off` to compare without scripts (the one-shot run then uses `scriptEnabled=false`).
- **Memory is not measured identically in time**: Leanium's is a lifetime peak; Chrome's is the max of three samples taken up to `--settle` seconds after load and can miss brief spikes or later growth. Chrome memory depends on spare renderers, headless mode and the machine's core count.
- **Other load on the machine** (other builds, Spotlight, Chrome's own background tasks). The harness records the load average per page and warns when it exceeds half the CPU count. Run on an idle machine for decisions; CPU frequency scaling still adds a few percent.
- **Local snapshot is not the real web**: rewritten URLs, no video, scripts that build URLs dynamically get 404s (Wikipedia's module loader), `integrity` removed, no HTTP compression or TLS in the loop. Cross-browser comparison is fair, absolute load times are not representative of the real network.
- **Chrome's `--screenshot` one-shot** has its own virtual-time/settle behaviour and writes a PNG at its default compression; the CDP numbers use `fromSurface` capture.
- **Leanium's `time -l` run is a second invocation**, so footprint and timing come from different runs of the same command.
- **Small samples** (median of 3-5): quote min/max and treat differences under ~10% as noise.
- **Scaling ratios on tiny times** (below 1 ms) are noisy; the generated sizes are chosen large enough for the real engine, not for the placeholder.
- `footprint` needs the processes to be alive and owned by the same user; a process that exits between `ps` and `footprint` raises an integrity warning for that run.
