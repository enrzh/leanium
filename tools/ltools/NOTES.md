# Notes on Blood 0.0.19, from porting `tools/corpus` and `tools/bench` and from new tools

macOS arm64, December 2026. Blood is pre-alpha; check these again after an update.

## What worked well

- **Compute over byte buffers.** PNG decoding, screenshot scoring and the reports of a 47-page corpus:
  50 to 75 times faster than Python (1.4 s against 71 s; under load 2.6 s against 200 s), with byte-identical
  reports.
- **`std` is enough for tools**: processes, poll, sockets, JSON, deflate, base64, files, CLI. No package
  is linked into the program; only the tests use one (`verify`, from Blood's repository).
- **Checked effects.** `needs { … }` shows which function starts processes or touches files, and
  `fails { … }` which errors can get out. `catch` must cover every case.
- **`derive(cli.Command)`** gives subcommands, defaults, enum values and `--help` from a type.
- **Property tests** (`verify.property`) are short; used for PNG filters, WebSocket frames, HTTP requests.
- **Memory**: scoring those reports peaks at 0.6 to 0.7 GB in one process with three threads; Python's worker
  processes take 2 GB together. A bench run: 30 MB against 58 MB.
- **Build times**: check and build after an edit 0.3 to 0.8 s; from an empty cache 4 to 6 s with
  `blood pkg fetch`; all 51 tests 3 to 9 s. Program: 2.1 MB, one file. The store `.blood/` grows to 200 MB and more.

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

8. **A new `$HOME` cannot build**: `official dependency verify path cannot be verified against repository
   workspace.blood; run blood pkg fetch`, although `.blood/` and `package.lock` are there. `tools/lt` fetches once.
9. **A subcommand's options must be fields of the variant.** A tuple variant with a struct of options is a
   compiler error in the derive, not a message about the type:

       @derive(cli.Command) pub struct Args { @cli.Command(positional: true) dir: str }
       @derive(cli.Command) pub enum Main { Trace(Args) }

       [expand] rejected derive_attr: generator …: encode: malformed at 1347 (Command_for_Args)

   Nested enums work (`Bench { action: bench.Args }`).
10. **`fail` in a block given to an `@inline` function skips what that function does afterwards**, and where that
    is giving back a `linear` value the compiler refuses it (`linear_not_consumed`, reported at the `fail`). The
    block has to return a `Result`, and the caller fails.
11. **`catch { … }` cannot be followed by an operator**: `if f(x) catch { e => fail g(e) } != y {` is a syntax
    error; bind it with `let` first.

12. **Small ones from `ltools.wpt`**: `test` is a keyword everywhere, also as a parameter; `[str; 3]` has no
    `.contains` (a `Vec` has); `try f()?` is refused, it is `try f()` or `try { f()? }`; an arm of `catch` is one
    expression, so `NotFound {} => { n += 1; continue }` does not parse (use `lookup` and `let … else`); a closure
    for `run_workers` cannot return `.Some(x)` built from a captured error (name the type, or return a `str`);
    two byte strings of different length do not fit into one array literal.

## Threads

`std.tasks.run_workers(n) { w => … }` with a `std.sync.Atomic<u64>` as the queue was enough for `wpt run`. The closure
reaches `shareable` services only. An `extern service` can be declared so (`pub shareable extern service`);
`std.sys.Env` is not one. `ltools.proc.Children` is the bundle without it. Children are started and read from
several threads at once without trouble. Finding the 16,000 tests in 24,000 files takes 0.4 s.

## Missing

- An HTTP client without TLS: `pkg/http` brings Blood's own, unaudited, crypto along. `ltools.net` has its
  own small GET and WebSocket client.
- Audited TLS. `snapshot` and `record` fetch over HTTPS and so stay in Python. `gen` stays because its pages
  come from the sequence of Python's `random`; `js` was not ported. (`pkg/regex`
  exists and was not tried.)
- `std.text` pads only into an existing string (`push_pad_start`), there is no function that returns one.
- `killpg` and `getloadavg` need FFI declarations (two symbols in `package.blood`).

## Differences from the deleted Python tools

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
- Repeated the same day on the final state, with `--local-only` in both corpus tools: 47 of 47 classes equal,
  the similarity differs on 2 pages by 0.001, and the reports of Python's pictures are identical byte by byte.
  Python's `corpus.py`, `cpreport.py` and the measuring half of `lbench` were deleted after that.
- Bench again, 16 pages, 3 runs: 15 picture comparisons equal, the other (`wikipedia`) differs by 0.0001 with the
  same flag; Leanium's memory medians within 2 %, except `table-2500` (5 %),
  `paragraphs-100000` (5 %) and `paragraphs-50000` (18 %: single runs of it take either 54 or 67 MB, in both tools); the reports from Python's `results.json` identical byte by byte.
- `stats compare` of one binary with itself (16 pages, 10 runs, load 3 to 6): nothing worse; one field looked worse
  at first and was cleared by the second set of runs. With `--jitless` as B, `example` is reported worse (+6.1 %
  instructions).

## Where it could fit next

- Good: more tools that only read trusted files and local ports, above all slow Python that works on
  pixels, bytes or many files. `refcheck`, `stats` and `trace` came first; profile analysis and generators of test
  data would be next.
- Not: anything in the engine. Blood is pre-alpha, its ownership checker has known gaps, there are no
  audited crypto or TLS packages, and it would add a second toolchain to every build. Rust is better there.
- Small scripts stay shorter in Python: this port has about 1.7 times the lines of what it replaces.
