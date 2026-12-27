# Tools

`tools/lt` builds `leanium-tools` (Blood 0.0.19) when its sources changed and runs it.

| Command | What | More |
|---|---|---|
| `tools/lt corpus run\|report\|list` | real pages, Leanium against Chrome | `corpus/README.md` |
| `tools/lt bench run\|report\|sheet\|compare\|serve` | time and memory against Chrome, scaling | `bench/README.md` |
| `tools/lt refcheck record\|compare DIR` | does this build draw what an earlier one drew? | below |
| `tools/lt stats run`, `stats compare A B` | `--stats` over many runs; is B slower or larger than A? | below |
| `tools/lt wpt run DIR`, `wpt compare A B` | Web Platform Tests: how many pass, which failures are new? | `wpt/README.md`, `wpt/BASELINE.md` |
| `tools/lt trace DIR` | stages, late requests and messages of one load | below |
| `python3 tools/bench/bench.py snapshot\|record\|gen\|js` | makes the pages (HTTPS, so Python); JS suites | `bench/README.md` |

`bench` and `corpus` call the Python commands by themselves when a snapshot is missing. All commands find
`tools/` above the current directory or above the program, take the engine from `--leanium` or
`LEANIUM_BENCH_LEANIUM`, and start it with `--local-only`.

`tools/make-app OUTDIR [--bin DIR]` makes `Leanium.app` (macOS, ad hoc signed, icon drawn by the script) from
`leanium-window`, `leanium-watch`, `leanium-page`, `leanium-decode`, `leanium-gpu` and `leanium-call` of a release build. It installs and registers nothing.

`tools/make-update` makes the archives and the signed list for the updater from finished apps; `UPDATES.md` has what is needed once.

## Before merging an engine branch

```sh
tools/lt refcheck compare /Volumes/Predator/Caches/leanium-refs/<date> --leanium NEW   # nothing drawn differently
tools/lt stats compare OLD NEW                                                          # nothing more than 5 % slower
tools/lt wpt run DIR --leanium NEW --filter css/css-grid && tools/lt wpt compare BASELINE DIR   # nothing that passed fails
```

All exit with 1 when the answer is no.

## refcheck

`record DIR` draws the pages of `refpages/` (41 small ones, one topic each) and the bench snapshots five times
and stores the pictures with a `manifest.json` (hashes of the pages, the pictures and the binary). `compare DIR`
draws them again:

| Status | Meaning | Fails |
|---|---|---|
| identical | all renders are the recorded file | |
| same pixels | other PNG bytes, equal pixels | |
| tolerated | within `--max-pixels` or `--max-delta` (both 0 by default) | |
| known unstable | some renders are as recorded; the reference has several pictures too | |
| unstable | some renders are as recorded, others not; the reference was always the same | yes |
| differs | no render is as recorded | yes |
| source changed | the page was edited: record it again | yes |
| failed | no picture, or an answer from outside 127.0.0.1 | yes |

For each difference it prints the changed pixels, the box around them and the largest channel difference, writes
`<page>.new.png` and `<page>.diff.png` (changes in red) next to the references or to `--out`, and everything to
`report.json` (`--json` prints it).

The references say what an engine drew, **not what is right**. The set `2026-12-22` still has gaps that are closed
now: empty frames (`iframes`), no SVG text (`svg-paint`), no canvas (`script-dom`), scroll positions set by scripts
(`sticky`). All four are drawn in the set `2026-12-23c`. An improvement shows up as a difference; look at it and
record again. Text depends on the fonts of the macOS version, which is noted
in the manifest. Generated bench pages are drawn at their smallest size and only the top 720 rows.

The current references are in `/Volumes/Predator/Caches/leanium-refs/2026-12-26a` (11 MB, not in the repository;
a copy of the manifest is `refpages-manifest.json`), drawn from the snapshots in the `tools/bench/snapshots` of the
main checkout. To replace them after an intended change: `tools/lt refcheck record DIR --snapshots SNAPSHOTS`.

A page is a file `refpages/<name>.html`; what it loads belongs in `refpages/assets/`.

## stats

`stats run` starts Leanium `--runs` times (10, after one that does not count) on each page of `bench/pages.json`
under `/usr/bin/time -l` and writes median, minimum, maximum and 95th percentile of every number in `--stats`,
of the wall clock and of what the system counted (`process.instructions`, `process.footprint`, `process.max_rss`)
to `stats.json` and `stats.md`.

`stats compare A B` takes two binaries, which run in turn (A B, B A, …), or two `stats.json`. A field is **worse**
when its median grew by more than the limit (5 % for times, 3 % for memory) and by more than three standard
errors of the medians, taken from the spread of the runs. With two binaries, pages with a worse field run a
second time, and only what is worse again counts. Differences below 0.2 ms, a million instructions or 64 KiB are
ignored. `unclear` means over the limit but not over the noise: on a busy machine the wall clock says little, so
look at `process.instructions`, which varies by about 1 %, or raise `--runs`. Counts are listed when they differ,
not judged. Two saved files do not share the machine's state; prefer two binaries.

## trace

`trace DIR` loads one snapshot (or, with `--path /x.html`, a page in a directory of files) and prints the stages
by size, the script counters that are not zero, the requests sent after the `load` event, and the messages of
`--js-console` by frequency. The engine reports no start times for its stages, scripts and earlier requests, so
there is no full timeline.

## Is anything leaving the machine?

The snapshot server counts the bytes of its answers as Leanium counts `network.wire_bytes`. What Leanium received
beyond that came from another host, and the run fails (`LEAK`, exit 1). In Chrome the addresses of all answers
are checked. Not seen: a request that got no answer, WebSockets, and other processes' frames in Chrome.

## Build

`tools/lt` does this; by hand it is

    cd tools/ltools && export BLOOD_HOME=/Volumes/Predator/Developer/blood PATH="$BLOOD_HOME/bin:$PATH"
    HOME=/Volumes/Predator/Caches/leanium-tools/home blood build -o leanium-tools    # and: blood test

Blood puts its object cache below `$HOME`, hence the other home (`LT_CACHE` moves it). A new home needs
`blood pkg fetch` once. `ltools/NOTES.md` says what was learnt about Blood.
