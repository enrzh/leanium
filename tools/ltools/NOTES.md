# Notes on Blood 0.0.19, from porting `tools/corpus` and `tools/bench`

macOS arm64, December 2026. Blood is pre-alpha; check these again after an update.

## What worked well

- **Compute over byte buffers.** PNG decoding, screenshot scoring and the reports of a 47-page corpus:
  about 50 times faster than Python (1.4 s against 71 s), with byte-identical reports.
- **`std` is enough for tools**: processes, poll, sockets, JSON, deflate, base64, files, CLI. No package
  is linked into the program; only the tests use one (`verify`, from Blood's repository).
- **Checked effects.** `needs { … }` shows which function starts processes or touches files, and
  `fails { … }` which errors can get out. `catch` must cover every case.
- **`derive(cli.Command)`** gives subcommands, defaults, enum values and `--help` from a type.
- **Property tests** (`verify.property`) are short; used for PNG filters, WebSocket frames, HTTP requests.
- **Memory**: scoring those reports peaks at 0.6 to 0.7 GB in one process with three threads; Python's worker
  processes take 2 GB together. A bench run: 30 MB against 58 MB.
- **Build times**: check and build after an edit 0.3 to 0.8 s, all 36 tests 3 to 9 s. Program: 1.8 MB, one file.

## Problems

1. **Only the `entry` of `package.blood` can have capabilities.** A second program in the package passes
   `blood check`, and building it fails with a message that does not say why:

       namespace repro.other
       pub fn main() needs { std.sys.Stdio } { std.sys.Stdio.eprintln("b") }

       $ blood build repro.other.main -o o
       [solve] unsupported generics (repro:repro.other.main)

   Hence one program with subcommands instead of two.
2. **A test may not be called like a function of its namespace**: `fn twice` and `test "twice"` are a
   `duplicate_definition`.
3. **Closures cannot be stored in a variable**, only written directly as an argument. A closure cannot
   declare a concrete `fails` either; ours return a `Result`. A function that calls its closure
   parameter in two places may not be `@inline`.
4. **The borrow checker refuses views kept across loops** (`view_escapes`), also some that are sound. The
   way out is a copy (`.clone()`, `std.text.lines` instead of `lines_views`).
5. **`IoChild.wait_within` looks every 10 ms**, too coarse for timing. `ltools.proc` waits for the pipes to
   close, or polls every 0.5 ms.
6. **No unwinding.** After a trap nothing is cleaned up, so `ltools.guard` runs the work in a child process
   and removes what is left (Chrome, profiles).
7. **The object cache is always in `$HOME/.cache/blood/objs`**, whatever `BLOOD_CACHE_DIR` and
   `XDG_CACHE_HOME` say. Setting `HOME` for the `blood` command moves it.

## Missing

- An HTTP client without TLS: `pkg/http` brings Blood's own, unaudited, crypto along. `ltools.net` has its
  own small GET and WebSocket client.
- Audited TLS. `snapshot` and `record` fetch over HTTPS and so stay in Python. `gen` stays because its pages
  come from the sequence of Python's `random`; `js` was not ported, its text is out of date. (`pkg/regex`
  exists and was not tried.)
- `killpg` and `getloadavg` need FFI declarations (two symbols in `package.blood`).

## Differences from the Python tools

- Chrome's one-shot time is read every 0.5 ms. Python's `Popen.wait(timeout=…)` sleeps up to 50 ms
  between looks, so its values can be that much too high.
- Whole milliseconds are written `324.0` where Python sometimes writes `324`; DevTools errors are quoted as
  JSON instead of a Python dict. Thumbnails have the same pixels but are compressed differently.
- The snapshot server sends no `Date` and `Server` headers.

## Comparison of 2026-12-22 (same engine binary, machine shared, load 5 to 12)

- Corpus, 47 pages: all classes equal. Scores differ on 9 pages, by 0.01 at most in the similarity, because
  the browsers' pictures differ from run to run; rescoring Python's pictures gives byte-identical reports.
- Bench, 16 pages, 3 runs: all picture comparisons equal, memory medians within about 1 %. Alternating runs
  of `hackernews` (18 each): the fastest times agree within 2 %, load to screenshot 78.3 and 79.4 ms.
- **Neither corpus tool passes `--local-only` to Leanium** (both bench tools do), so scripts in a snapshot
  reach the internet. On `pypi` they load a live advertisement, and the height of the page changes with it.
  With the option, 80 of 80 renders were equal. Both tools should get it together.

## Where it could fit next

- Good: more tools that only read trusted files and local ports, above all slow Python that works on
  pixels, bytes or many files (reference-image checks, trace and profile analysis, generators of test data).
- Not: anything in the engine. Blood is pre-alpha, its ownership checker has known gaps, there are no
  audited crypto or TLS packages, and it would add a second toolchain to every build. Rust is better there.
- Small scripts stay shorter in Python: this port has about 1.7 times the lines of what it replaces.
