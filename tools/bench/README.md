# Leanium benchmark harness

Decides whether milestone M1 (see `MILESTONES.md`) is met. macOS only (`footprint`,
`/usr/bin/time -l`). `tools/lt` builds and runs the program (Blood, see `tools/README.md`);
`bench.py` makes the pages (Python 3 standard library, tested with 3.9). Everything under `tools/bench/` is independent of the Cargo workspace.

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
own process group, and is killed and deleted at the end, also after an abort.

## Commands

```sh
python3 tools/bench/bench.py snapshot https://example.com/ tools/bench/snapshots/example
python3 tools/bench/bench.py record   tools/bench/snapshots/wikipedia tools/bench/snapshots/wikipedia-js
python3 tools/bench/bench.py gen paragraphs 100000 /tmp/p100k           # paragraphs | table | cards
python3 tools/bench/bench.py js [--runs 5] [--out DIR]

tools/lt bench run [--pages pages.json] [--runs 5] [--out DIR]
        [--leanium PATH] [--chrome PATH] [--snapshots DIR] [--live]
        [--chrome-js on|off|both] [--leanium-js auto|default|nojs|both]
        [--wait-idle LOAD [--wait-idle-timeout 300]] [--settle 1.5] [--only a,b]
        [--skip-chrome] [--skip-chrome-scaling]
tools/lt bench report DIR         # rewrites the reports of DIR/results.json
tools/lt bench sheet DIR          # sheet.html: Leanium | Chrome per page
tools/lt bench compare l.png c.png
tools/lt bench serve DIR [--port N]      # a snapshot on 127.0.0.1; prints "PORT n"
```

`run` writes `DIR/results.json` (all raw runs plus medians), `DIR/results.md`,
`DIR/sheet.html` and `DIR/shots/<page>.{leanium,chrome}.png` (from the last
run). Missing snapshots are created automatically on first use (this is the
only step that needs the network); generated pages are created locally.
`out/`, `snapshots/` and PNGs are git-ignored; never commit results.

### Noise control and script modes

- `--wait-idle LOAD`: before each measured page (and before every measured run
  of it) wait until the 1-minute load average is below LOAD, polling every 2 s, at most
  `--wait-idle-timeout` seconds (default 300); on timeout the measurement
  proceeds and a warning is recorded. The 1-minute load average decays slowly,
  so a busy machine can cost a minute or two per wait; pick LOAD above what
  one benchmark process itself causes (about 2 on a 12-CPU machine is a
  reasonable start). The waited time is stored per page (`idle` in results.json).
- `--chrome-js both` adds a JS-off Chrome row ("(Chrome JS off)") under every
  JS-on row in the memory and time tables; the verdicts keep using the JS-on
  run. Chrome's one-shot `--screenshot` writes no PNG when
  scripts are disabled, so the JS-off rows have no pairing-A time (n/a); use
  the CDP columns there.
- `--leanium-js`: `auto` (default) runs Leanium a second time with `--no-js`
  ("(Leanium --no-js)" rows) only if `leanium --help` lists that flag. `default` never passes it, `nojs` always does, `both`
  needs the flag.
- The results header states what the engine can do. It is derived from the
  binary at run time (`--help` flags and the stage/counter
  names in `--stats` of a trivial page), not written by hand.

### Pages

`pages.json` lists the default set: example.com, news.ycombinator.com,
en.wikipedia.org/wiki/Web_browser, the same page with the modules its scripts
load (`wikipedia-js`, see `record` below) and three generated families, each at four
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

`record` copies a snapshot, makes the references of its scripts to their own
origin local, opens it in Leanium and stores what the scripts load on the way
(Wikipedia's module loader: about 1 MB of scripts). A page with `"record":
"<name>"` in `pages.json` is made like that from the snapshot `<name>`. Without
it such requests fail, for both browsers, and a page that looks heavy on
scripts runs hardly any. What Chrome asks for but Leanium did not is a 404.

In snapshot mode nothing can reach the real network: Chrome runs with
`--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`, Leanium with
`--local-only` if `--help` lists it. Without that flag (binaries before
2026-12-22) Leanium fetches what scripts name by absolute URL from the
internet and its times contain that; a warning says so. If an answer came from
another host, the run lists it as `LEAK` and exits with 1 after writing its
reports (`leaks`, and `elsewhere_bytes` per run, in results.json); such results
must not be compared. `--live` uses the real URLs and no host blocking.

## What every number means

All times are wall clock in milliseconds, medians over `--runs`
with `[min-max]` (except the scaling criterion, below, which uses the minimum). Each page and browser gets one extra warm-up run first
(recorded as `warmup` in results.json, excluded from the statistics). Runs alternate
Leanium, Chrome, Leanium, Chrome, never concurrently. Viewport: 1280x720,
device scale 1, light colour scheme (Chrome is told `prefers-color-scheme: light`).

**Leanium** (`leanium --headless --screenshot out.png --width 1280 --height 720 --stats URL`):

- `wall` : spawn to process exit with the PNG written (includes process start-up, fetch, all stages, PNG encode).
- `at load` : the same with `--screenshot-at load`: the picture is taken once the `load` event has been handled, with the tasks due by then and one animation frame. Everything before `load` is the same work. The plain rows are `settled`: timers, frames and requests after `load` run first, within limits. Waits in which nothing is on its way are skipped by putting the page's clock forward, so `settled` contains work, not sleep.
- `minus encode` : `wall` minus `time_ms.encode` from `--stats`: "pixels in memory".
- `parse+style+layout` : sum of those three stage timings from `--stats`; used for the scaling test because fixed start-up cost hides non-linear behaviour in `wall`.
- `start-up floor` : `wall` for a trivial `data:` page.
- `peak footprint` : "peak memory footprint" from `/usr/bin/time -l` on a separate invocation, i.e. the lifetime maximum of macOS `phys_footprint`. **This is the number the 40/40/120 MB limits are judged on.**
- `max RSS` : "maximum resident set size" from `time -l`, cross-checked against `peak_rss` from `--stats` (same metric, two sources; >10% difference raises a warning). RSS is *not* footprint (it counts file-backed clean pages) and is shown only for the cross-check.

**Chrome** (two separate launches per run):

- *CDP session*: `--remote-debugging-port=0`, port read from `DevToolsActivePort`, own WebSocket client (`ltools/net.blood`).
  - `launch->DevTools ready` : process spawn until the page target answers = browser cold-start cost.
  - `navigate->load` : `Page.navigate` sent until `Page.loadEventFired` (browser already running, cold renderer).
  - `navigate->screenshot` (pairing B) : `Page.navigate` sent until `Page.captureScreenshot` returned, so it includes a frame and Chrome's PNG encode.
  - `nt_*`, `fcp` : `PerformanceNavigationTiming` values kept in results.json (responseEnd, DOMContentLoaded, load, first-contentful-paint).
  - Memory: after the screenshot, and again after 50% and 100% of `--settle` seconds, the harness lists the processes (ppid tree below the launched pid united with every process whose command line contains the profile directory's unique name; any difference is a warning) and calls `footprint -f bytes -j` with **all pids in one invocation**, using its de-duplicated `total footprint`. A run is flagged if `footprint` did not report a requested pid. `total (peak sample)` is the maximum of the three samples, `total (settled)` the last. `processes` is the number of processes found. `renderer(s) sum` is the de-duplicated footprint of all `--type=renderer` processes together (headless Chrome often keeps a spare renderer; all are counted), `largest renderer` the biggest single one. The sum of per-process `phys_footprint_peak` (a non-de-duplicated upper bound) is kept in results.json as `mem_peaksum_mb`.
- *One-shot*: `chrome --headless=new --screenshot=out.png URL`, spawn to exit (pairing A).

### M1 verdicts

- Memory: median Leanium peak footprint < 40 / 40 / 120 MB.
- Load-to-pixels, **verdict pairing A**: Leanium `wall` / Chrome one-shot wall, both fresh process to PNG on disk; allowed 1.0x (example, Hacker News) and 1.5x (Wikipedia). Pairing B (Leanium `at load`, `minus encode` / Chrome `navigate->screenshot`, whose screenshot is requested right after `load`) is shown for information, with the `settled` ratio in brackets: it is stricter for Leanium because Chrome's browser start-up is excluded while Leanium's process start-up is included.
- Scaling: for each generator the ratio of the **minimum over `--runs` runs** of `parse+style+layout` between consecutive sizes (each size doubles; normalised to one doubling); pass if the worst ratio is < 2.3. The minimum is the standard estimator for timings under noise: interference (other load, frequency scaling, page cache) only ever adds time, so the fastest run is the closest to the true cost, while the median still carries the noise of a shared machine. Use at least 5 runs; the wall-clock columns elsewhere stay medians.
- Rendering: never decided automatically. The table says **HUMAN REVIEW**; use `sheet.html`.

### Screenshot similarity (coarse smoke test, not proof of correct rendering)

`ltools/png.blood` decodes PNGs (zlib, filters 0-4, colour types 0/2/3/4/6) and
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
report through `window.__benchResult` and the title. The command does not start
Leanium: it runs scripts, but headless it has no way to read that value yet, so
no ratios are computed. `cargo run --release -p lean_js --example bench` times
the script engine alone.

### Rendering corpus

`tools/lt corpus` (see its README) shares the snapshots, the server, the Chrome
session and the picture code, and adds projection-profile scores to the coarse
grid score described above.

## Known sources of error

- **Engine maturity.** Leanium does less than Chrome (some JavaScript interfaces and CSS features are missing); numbers describe the engine as it is, and a fast run of an engine that skips features is not evidence of M1. The results header lists the detected capabilities.
- **Scripts are not the same work.** A page can take another path in each browser. Use `--chrome-js both` and the `--no-js` rows to see rendering alone. Leanium fires `load` before it fetches images, Chrome after; both pictures contain them.
- **Memory is not measured identically in time**: Leanium's is a lifetime peak; Chrome's is the max of three samples taken up to `--settle` seconds after load and can miss brief spikes or later growth. Chrome memory depends on spare renderers, headless mode and the machine's core count.
- **Other load on the machine** (other builds, Spotlight, Chrome's own background tasks). The harness records the load average per page and warns when it exceeds half the CPU count; `--wait-idle` waits for quiet. Run on an idle machine for decisions; CPU frequency scaling still adds a few percent.
- **Local snapshot is not the real web**: rewritten URLs, no video, scripts that build URLs dynamically get 404s (Wikipedia's module loader), `integrity` removed, no HTTP compression or TLS in the loop. Cross-browser comparison is fair, absolute load times are not representative of the real network.
- **Chrome's `--screenshot` one-shot** has its own virtual-time/settle behaviour and writes a PNG at its default compression; the CDP numbers use `fromSurface` capture.
- **Leanium's `time -l` run is a second invocation**, so footprint and timing come from different runs of the same command.
- **Small samples** (median of 3-5): quote min/max and treat differences under ~10% as noise.
- **Scaling ratios on tiny times** (below 1 ms) are noisy; the generated sizes are chosen large enough for the real engine, not for a toy engine.
- `footprint` needs the processes to be alive and owned by the same user; a process that exits between `ps` and `footprint` raises an integrity warning for that run.
