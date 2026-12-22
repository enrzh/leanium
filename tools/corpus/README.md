# Leanium rendering corpus

Shows which real pages Leanium renders wrongly, and gives a worst-first list to
triage from. macOS only. `tools/lt` builds and runs the program (Blood, see
`tools/README.md`); snapshots are made by `tools/bench/bench.py`. Independent of the Cargo workspace.

## Usage

```sh
export LEANIUM_BENCH_CHROME="/path/to/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
export LEANIUM_BENCH_LEANIUM=/path/to/target/release/leanium          # or --leanium
tools/lt corpus list
tools/lt corpus run [--out DIR] [--only a,b] [--category static,news] \
        [--chrome-js off|on|both] [--leanium-js auto|nojs|both] [--timeout 60] \
        [--wait-idle LOAD] [--ms-runs 3] [--no-chrome] [--refresh] [--full-cap 3000] [--workers 3]
tools/lt corpus report DIR        # re-score and rewrite reports from DIR/raw
```

Output in `DIR` (default `tools/corpus/out`, git-ignored with `snapshots/`):
`report.md`, `report.html` (side-by-side thumbnails, worst first), `report.json`,
`raw/<page>.json` (every run, stderr, stats), `shots/` (full-size PNGs) and
`thumbs/`. Never commit results. Needs the network once per page (snapshot);
a page whose snapshot fails (TLS, 403, timeout) is reported as `snapshot-failed`
and the run goes on. `pages.json` holds the ~45 pages: static documents (3
Wikipedia languages incl. right-to-left Arabic and CJK Japanese, MDN, rustdoc, man
pages, blogs, a W3C spec), table/legacy layouts, news front pages, flex/grid
marketing pages, developer sites, search result pages and client-rendered apps
that are expected to fail without JavaScript.

## What a run does per page

1. Snapshot (`bench.py snapshot`) and serve it from 127.0.0.1; Chrome runs with
   all other hosts unresolvable and Leanium with `--local-only`, so both browsers
   see the same bytes. If an answer came from another host anyway, the run lists
   it as `LEAK` (`leaks` in report.json) and exits with 1.
2. Leanium, one fresh process per invocation, hard timeout `--timeout`
   (process group killed): once at 1280x720 under `/usr/bin/time -l` (peak
   footprint, wall ms, `--stats`, stderr) and once with `--full-page`. If
   `leanium --help` lists `--no-js` the engine also runs a second time in
   each of the two modes (`nojs` is the primary one); today it has no scripts,
   so the single run is the no-JS mode.
3. Chrome (new throw-away profile each time, killed and deleted afterwards): JS
   off (the fair reference for an engine without scripts) and JS on
   (`--chrome-js both`, default). Document height comes from the DevTools
   protocol (`scrollHeight`), screenshots at 1280x720 and full page (clip capped at
   6000 px), one footprint sample of all Chrome processes.
4. After all rendering, scoring in threads (so scoring never disturbs
   timings): metrics, class, a half-scale side-by-side thumbnail.

A crash, panic, signal, hang, non-zero exit or missing PNG is the first thing
the report lists (order: panic, signal, hang, no-output, error-exit), with the
exit code and the last stderr lines.

## Robustness

Every Leanium invocation runs in its own process group under a timeout
(`--timeout`, default 60 s) and is killed on expiry. Crash kinds: `panic`
(`panicked at` / exit 101), `signal` (killed by a signal), `hang`, `error-exit`
(non-zero exit, e.g. a clean fetch error) and `no-output` (exit 0 but no PNG).
The panic, signal, hang and error-exit paths were checked with a fake engine that
panics, hangs, segfaults and exits 2 (`no-output` was not exercised). A Chrome load timeout (`--load-timeout`) is not fatal: whatever is on
screen is captured. Chrome profiles are temporary directories removed at
the end, also after an abort; the run reports leftover Chrome processes.
Snapshots that fail (HTTP 403/404, TLS, 5 minute watchdog) are reported, not fatal.
Sites that block automated fetching are not worked around; swap the page.

## Metrics

- **grid diff / ink diff** (viewport only): the coarse 64x36 colour grid and
  16x9 ink-coverage comparison from `tools/lt bench compare`.
- **structure** (full page, top `--full-cap` rows, default 3000): "ink" is
  every pixel whose RGB differs from the image's most common colour by more
  than 60 (sum of channel differences), so blocks and text both count. The ink
  share per 8 px row band (horizontal projection) and per 16 px column band
  (vertical projection) are blurred by one bin and compared as
  `1 - L1/(sum a + sum b)` (1 = same distribution of ink, 0 = disjoint). The
  structure score is the mean of both. A shorter page is zero-padded, so
  missing content counts as a difference.
- **height L/C**: Leanium `content_height` (from `--stats`) over Chrome's
  `scrollHeight` of the JS-off render; `min/max` of the two is the height score.
- **similarity** = 0.4 structure + 0.3 (1 - grid diff / 0.25, clipped) + 0.3 height
  score. It is a sorting key, not a probability.
- **needs JS**: structure of Chrome JS-off against Chrome JS-on below 0.80, or
  document heights differing by more than 20 percent. Such pages differ from the
  reference partly for a reason that is not a layout gap.

### How pages are classified

First match wins:

| class | rule |
|---|---|
| `crash` | any Leanium run panicked, was killed by a signal, hung, exited non-zero or wrote no PNG |
| `blank` | Leanium image has (almost) no ink (< 0.05 percent) while Chrome's has |
| `layout-broken` | structure < 0.72 or height score < 0.70 |
| `style-differs` | structure fine, but grid diff > 0.05 or ink diff > 0.035 |
| `close` | otherwise |
| `ref-failed`, `snapshot-failed` | no usable Chrome render / no snapshot; not ranked |

The structure score does not separate everything: in the first run a page with
a real multi-column defect (structure 0.74) and a visually near-identical doc
page with a different font (0.76) sat in the same band. Hence the report is a
worst-first list for a human to look at, and the classes are coarse. The
thresholds are constants in `ltools/corpus/score.blood`; they were chosen a priori
and only sanity-checked against one corpus run (no tuning), so treat them as
a triage aid.

Reporting adds one bucket on top: `close-needs-js` is a page that scored `close`
against Chrome with JS off but needs scripts (Chrome JS-off differs from JS-on)
or is a client-rendered app; it matches a partial or empty reference and does not
count as good rendering. The column `vs Chrome JS-on` scores the same Leanium
render against the scripted Chrome.

## Limits of the metrics

- Ink projections only say *where* dark/colourful material is. They cannot see
  text content, glyph shapes, font choice, images versus flat boxes of similar
  colour, or ordering inside a band. Text in another font with the same line
  structure scores `close`; the right words in the wrong place can too.
- Blurred profiles tolerate small shifts (by design, since fonts differ), so
  a 10-20 px offset is invisible; pages with a full-bleed photo or gradient
  background saturate the ink mask and lose discrimination.
- A thin band that is missing (a 40 px navigation bar on apple.com) barely moves
  any score: the page scored 1.00 with its whole top bar absent.
- Only the top 3000 rows are compared (set when the decoder was slow; see `--full-cap`);
  problems further down are seen only through the height score.
- Chrome's full-page shot is capped at 6000 px and rendered with
  `captureBeyondViewport`; `position: fixed`/`sticky` and `vh` units can differ
  between this and Leanium's `--full-page` without being engine bugs.
- Both sides see a frozen snapshot: URLs built by scripts 404, `integrity` is
  stripped, video/audio are not saved, cookies/consent banners and A/B variants
  are whatever the server returned that day. The JS-off reference still contains
  `<noscript>` content, which Chrome renders and Leanium (without scripts) may
  or may not.
- Memory: Leanium is a lifetime peak, Chrome a single post-load sample of all
  processes (a lower bound of its peak). Timing is the minimum of `--ms-runs` runs on a possibly
  busy machine (`--wait-idle` helps). Only the first warning class is shown
  in the table; `raw/` has all of them.
- Class names say what the numbers show, not why. The cause (missing feature)
  is a human judgement from the side-by-side image.
