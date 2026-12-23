# Web Platform Tests

How much of the web platform works, measured with the tests all browsers share
(<https://github.com/web-platform-tests/wpt>, 3-clause BSD). They are not in this repository. After one
checkout everything runs offline: the server listens on 127.0.0.1 and Leanium runs with `--local-only`.

```sh
export LEANIUM_BENCH_LEANIUM=/path/to/release/leanium                  # or --leanium
tools/lt wpt run DIR [--filter dom/nodes,url] [--jobs 4] [--timeout 10] [--pictures]
tools/lt wpt compare BEFORE AFTER      # exit 1 when something that passed does not pass any more
tools/lt wpt report DIR                # write summary.md again
tools/lt wpt list [--filter PATH]      # what would run, and what cannot and why
```

`BASELINE.md` is the summary of the first run, with a list of what to do first: the directories, and the most frequent causes of failure in each.

## Setup, once

The checkout (about 320 MB) and the Python environment of its server:

```sh
cd /Volumes/Predator/Caches
git clone --depth 1 --filter=blob:none --no-checkout https://github.com/web-platform-tests/wpt wpt
cd wpt
# the tests
git sparse-checkout set --cone dom html/syntax html/dom css/CSS2 css/css-flexbox css/css-grid css/css-cascade \
    css/selectors css/css-shadow shadow-dom fetch/api/basic url encoding IndexedDB websockets
# the harness, the server (it reads a list in docs/) and files the tests use
git sparse-checkout add resources common tools docs css/support css/reference fonts images media interfaces \
    fetch/api/resources html/resources html/semantics/resources wai-aria/scripts xhr/resources loading/resources \
    fetch/connection-pool/resources preload/resources web-animations/resources fullscreen/api \
    visual-viewport/resources storage/buckets/resources html/semantics/interestfor/resources \
    html/semantics/scripting-1/the-template-element/resources html/infrastructure/urls/terminology-0/resources \
    html/browsers/browsing-the-web/remote-context-helper/resources \
    html/browsers/browsing-the-web/back-forward-cache/resources html/interaction/focus/the-autofocus-attribute/resources \
    css/css-sizing/contain-intrinsic-size quirks/reference
git -c core.hooksPath=/dev/null checkout

cd ..
export UV_CACHE_DIR=/Volumes/Predator/Caches/uv
uv venv --python 3.12 wpt-venv
uv pip install --python wpt-venv/bin/python --only-binary :all: -r wpt/tools/serve/requirements.txt
```

`css/css-scoping` is called `css/css-shadow` now. More tests: `git sparse-checkout add css/css-tables`, then
`--filter css/css-tables`. Other places: `--wpt DIR`, `--venv DIR`. A newer checkout has other tests and other
expectations: record a new baseline with the old engine before comparing.

## The merge gate

```sh
tools/lt wpt run /Volumes/Predator/Caches/leanium-wpt/BRANCH --leanium NEW --filter css/css-grid,css/css-flexbox
tools/lt wpt compare /Volumes/Predator/Caches/leanium-wpt/2026-12-23 /Volumes/Predator/Caches/leanium-wpt/BRANCH
```

Everything takes more than two hours, most of it for `encoding`, whose form tests wait for 30 s each; so give a filter.
A run of a part compares with a whole one: tests that are in one of the two only are counted, not judged. Worse is
what passed and now fails, times out or is missing; a subtest that is new and fails is not. Run what is reported
once more (`--filter` takes single files) before believing it: some tests depend on time.

## What happens

- **Finding tests** (`ltools/wpt/discover.blood`): by the rules of WPT's manifest (names, `testharness.js`,
  `rel=match`, `// META:` lines, variants, `<meta name=fuzzy>`), without running anything of the checkout.
- **Serving** (`serve.py`): WPT's own `wpt serve`, so `.py` handlers, `.sub.` files, `.headers`, `.any.js` wrappers
  and WebSockets work. Its host is `localhost` and the other site is `127.0.0.1`, the only two names
  `--local-only` finds; `/etc/hosts` stays as it is. Ports are free ones; in results they appear as
  `{{ports[http][0]}}`. Python runs with `-I`. The handlers are code from the checkout: do not point it at a
  checkout you do not trust.
- **testharness.js tests**: `testharnessreport.js`, WPT's hook for this, is replaced by ours, which writes every
  result to the console, and `--js-console` brings it out. Headless Leanium draws a page 300 ms after its last change
  and does not wait for timers of more than 500 ms. While a test is unfinished after `load`, the reporter therefore
  keeps a request open to a port that never answers (a new one every second, as the engine loses patience after 1.5 s).
- **Reftests**: test and reference at 800x600, equal pixel by pixel or within the test's fuzzy range. One
  `match` reference has to fit and no `mismatch` one may. `--pictures` keeps test, reference and difference.
- **Crash tests** pass when the engine ends normally.
- Every page has a process of its own, killed after twice its time and 10 s. Results are appended as they come
  (`DIR/parts/`), so a run that was stopped goes on; another binary or timeout starts anew. Nothing keeps two
  runs out of the same directory: give each its own.

`results.json`: `meta`, `skipped` (`[path, why]`) and `tests`, sorted by URL: `test`, `type`, `status` (`OK`, `ERROR`,
`TIMEOUT` or `CRASH`; `PASS` or `FAIL` for reftests), `message`, `ms`, `missing` (what the server answered with 404) and
`subtests`: `["name", "PASS"]` or `["name", "FAIL", "message"]`.

## What does not run, and why

| What | Needs |
|---|---|
| `.https.`, `.h2.`, `?wss`, `?wpt_flags=h2`, `?wpt_flags=websocket-h3` | trust in WPT's certificate authority, `--ca-file tools/certs/cacert.pem` |
| `.sub.` files with `{{domains[www]}}` and the like | names: `--host-map NAME=IP`, or `*.localhost` as this machine |
| shared and service workers, shadow realms | the engine has none |
| visual, manual and print tests | a person or paper |

These do run, and fail for want of a feature rather than of a hook: those that need more than ten animation frames after `load`. `reftest-wait` is not known to the engine: the picture
is taken when the page has settled, and `TestRendered` is never fired.

Tests that name `testdriver.js` run with `leanium --test-input`, and the server gives them `tools/wpt/testdriver-vendor.js` instead of the empty file of the checkout:
`click`, `send_keys`, `action_sequence` (so `bless`, `Actions` and user activation) are real input from the top page and its frames of the same origin. Everything else
(other windows, permissions, cookies, virtual devices, accessibility names) rejects at once with "... is not implemented by testdriver-vendor.js", and the test fails instead of waiting.
