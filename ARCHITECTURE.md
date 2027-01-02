# Leanium architecture

Leanium is an independent browser engine with two equal goals: low memory and
full speed. Rust for everything that touches untrusted input (parsing, DOM, style,
layout, paint, network); proven C/C++ components where rewriting makes no sense
(V8 for JavaScript, system or FFmpeg codecs for media, optionally Skia GPU).
Today that is V8, and on macOS the decoders of the system for AVIF, sound and
H.264. FFmpeg and Skia are not in the build.

It is written from the web specifications and from first principles. No code
from other browser projects is copied in. Third-party code enters only as a
normal dependency with a permissive licence (MIT, Apache-2.0, BSD, ISC, Zlib;
MPL-2.0 is accepted for unmodified dependencies such as `cssparser`/`selectors`).

## Crates

Fourteen crates in one workspace. Dependencies point one way only; a crate never
reaches back. (`lean_mem` lists `lean_dom`, `lean_style`, `lean_layout` and
`lean_paint` only as dev-dependencies, for tests.)

| Crate | Owns | Main entry points | Depends on |
|---|---|---|---|
| `lean_sys` | The small OS calls, and the only `unsafe` outside the V8 FFI: freeing heap pages, memory figures, OS memory-pressure signal, page-backed arrays, decoders and sound output of macOS, fences for helper processes | `release_free_memory`, `memory`, `OsPressure`, `PageVec`, `PageString`; optional `MiMalloc` (feature `mimalloc`, off) | libc |
| `lean_mem` | Compaction and compression: budgeted caches, compressed text, pressure controller, snapshot container, string pool | `BudgetedCache`, `CompressedStr`, `PressureController`, `Reclaimable`, `SnapshotWriter`, `StrPool`, `ChunkedVec` | `lean_sys` |
| `lean_ipc` | What the browser and its helper processes say to each other: messages with limits, starting and ending a process | `helper`, `control`, `want`, `scene`, `media` | `lean_sys` |
| `lean_dom` | Arena DOM (32-byte nodes, interned atoms), HTML parsing, serialisation, shadow trees, mutation log | `Document`, `NodeId`, `Atom`, `parse_html`, `HtmlParser`, `ParseLimits` | `lean_sys`, `html5ever` |
| `lean_net` | Blocking network layer: HTTP/1.1 and HTTP/2, TLS, cache, cookies, WebSocket, persistent profile | `Client`, `Request`, `fetch`, `fetch_many`, `fetch_streaming`, `Profile`, `AddressPolicy` | `lean_mem`, `lean_sys` |
| `lean_style` | CSS parsing, selectors, cascade, computed styles, incremental restyle | `compute_styles`, `StyleMap`, `ComputedStyle`, `StyleMap::restyle`, `StylesheetLoader` | `lean_dom`, `lean_sys` |
| `lean_paint` | Fonts and shaping, image decoding, SVG, canvas 2D surfaces, display lists, software rasteriser | `FontContext`, `ImageStore`, `DisplayList`, `render`, `render_region`, `Rasterizer`, `encode_png` | `lean_mem`, `lean_sys` |
| `lean_layout` | Box tree, block/inline/flex/grid/table/multicol layout, hit testing, incremental update, display list recording | `layout_document`, `LayoutResult::display_list`, `LayoutResult` update and hit-test methods | `lean_dom`, `lean_style`, `lean_paint`, `lean_sys` |
| `lean_js` | V8 embedding: DOM and web-platform bindings, event loop, modules, workers, WebSocket, canvas commands, startup snapshots, code cache | `JsRuntime`, `JsConfig`, `JsHost` (what the runtime needs from its embedder) | `lean_dom`, `lean_sys`, `v8` |
| `lean_decode` | AVIF, sound (files, AAC in packets) and H.264 by the decoders of the system, each in a fenced process (`leanium-decode`), with a share for each page (`seats.rs`); no fence, no medium | `decode_avif`, `audio::Decoder`, `aac::Decoder`, `video::Decoder`, `end_idle`, `memory` | `lean_ipc`, `lean_sys` |
| `lean_call` | The network of `RTCPeerConnection` in one fenced process for each document that has a connection (`leanium-call`): ICE, STUN and TURN, DTLS, data channels, by `str0m` | `client::Calls`, `words::{Order, News}`, `serve` | `lean_ipc`, `lean_sys`, `str0m` |
| `lean_gpu` | WebGL in one fenced process for all pages (`leanium-gpu`), and the way there from the browser and from page processes | `Context`, `relay::Relay`, `far`, `serve` | `lean_ipc`, `lean_paint`, `lean_sys` |
| `lean_update` | Newer versions of the app: the signed list, fetching, unpacking, code signature, the swap and the way back | `Source`, `look::Look`, `swap::begin`, `place::Room` | `lean_sys` |
| `lean_shell` | Page loading and the security model; the headless `leanium` binary; live page sessions | `PageLoader::load`, `capture`, `stats_json`, `security`, `session::PageSession`, `relieve` | all of the above except `lean_window` |
| `lean_window` | The window: tabs, input, scrolling, tiles, raster threads, tab lifecycle; the `leanium-window`, `leanium-watch` and `leanium-page` binaries | `Browser`, `Options`, `TabState` | `lean_shell` and the crates under it |

`lean_js` does not depend on style, layout or network: what it needs from them
(geometry, requests, storage estimates) it asks of the embedder through `JsHost`.
`lean_shell` is where the pieces meet.

## Load pipeline

    URL -> lean_net (fetch, streaming body)
        -> lean_dom HtmlParser (parsed while the bytes arrive)
           + lean_shell scan (sub-resources requested ahead of the parser)
           + lean_js (scripts run where they stand in the document)
        -> lean_style (cascade, computed styles; incremental after changes)
        -> lean_layout (box tree, layout, display list per visible area)
        -> lean_paint (software raster to RGBA)
        -> PNG (headless) or tiles in a window

Steps, with where each is:

1. Document fetch (`lean_shell::security::navigate`) streams the body into the
   parser (`arrive.rs`, `feed.rs`). Style sheets, scripts and module preloads
   are requested as soon as their elements are seen (`loading.rs`). While the
   parser waits, `scan.rs` reads ahead in the unparsed text for style sheets
   and scripts; its result is used only if the parser finds the same element
   and no policy has appeared that the request was not checked against.
   Connections and images are warmed early (`warm.rs`, `Client::preconnect_for`).
2. Sub-resources are fetched in parallel on a bounded thread pool (`pool.rs`).
   Scripts run in the page's `JsRuntime`; `document.write` feeds the same parser.
3. `lean_style::compute_styles` builds the `StyleMap`. Later changes (DOM
   mutations from scripts, other viewport size, media queries and sheets that
   come and go) go through `StyleMap::restyle` and `lean_layout`'s update path,
   driven by the mutation log (`incremental.rs`); a frame with several tasks
   costs one style and layout pass, and none if nothing visible changed.
4. `lean_layout::layout_document` lays out the page. It keeps no glyphs: lines
   store text ranges, and visible lines are shaped again when painted.
   `LayoutResult::display_list` records any visible rectangle without another layout.
5. Headless: `lean_shell::capture` rasterises and writes a PNG. Window:
   each page is a `lean_shell::session::PageSession` on a thread of its own
   (`lean_window::page`). It records display lists in bands, one per row of
   tiles (`scene.rs`). Raster threads (`raster.rs`, one by default) paint tiles
   from immutable display lists; the UI thread composes frames from tiles
   (`tiles.rs`) and never waits for the page, so scrolling goes on while scripts run.
   `position: fixed` boxes are painted as a separate layer (`fixed.rs`).
   Tiles off screen are kept LZ4-packed.
6. Script engine (`lean_js`): one V8 isolate per page, and one for each frame
   of another origin (`lean_shell::frames`), one wrapper per node,
   wrappers of detached trees freed by a collection pass (`collect.rs`). Startup
   uses a snapshot of the context made once and embedded in the binary, one per
   mode (JIT, jitless; `snapshot.rs`). V8 code caches of scripts seen twice are
   stored in the profile (`lean_shell::codestore`, partitioned by top-level
   site). Dedicated workers run in a runtime and thread of their own and reach
   the outside only through the page (`workers.rs`, `lean_shell::minder`).
   Each page has limits on heap, timers, nodes and array buffers (`limits.rs`)
   and a watchdog for scripts that hang.

## Memory design

Measured on another Rust engine before this project started: a DOM node of 872
bytes, a GC table that doubled to 59 MB, 24 MB of freed-but-retained heap at
idle, and per-append work that scanned all siblings. Leanium avoids each by design.
The rules are the target; the notes say what the code does today.

1. Small, dense nodes. `lean_dom` nodes live in one arena, addressed by a
   `NodeId(NonZeroU32)`. The fixed part of a node is 32 bytes, pinned by a
   compile-time assertion and a test. Rare data sits in side tables keyed by `NodeId`.
2. Interned names and strings. Tag names, attribute names and class names are
   `Atom(u32)`. Text is stored once, in shared byte arenas.
3. Shared computed styles. Equal styles are the same `Rc` allocation; a style
   has four groups that are shared on their own.
4. No quadratic work. Insert, remove and style invalidation are O(changed
   nodes). Tests run 100k-node cases (`lean_dom/tests/linear.rs`,
   `lean_style/tests/scale.rs`, `lean_layout/tests/scale.rs`).
5. Bounded growth. Caches have explicit byte budgets (`BudgetedCache`; fonts,
   glyphs, decoded images, canvases, the HTTP cache). `lean_mem::ChunkedVec`
   (chunked growth) exists; no other crate uses it yet.
6. Give memory back.
   - Page-backed arenas: `lean_sys::PageVec` and `PageString` own whole pages
     and unmap them when dropped or shrunk. `lean_dom`, the tables of
     `lean_style`, the arenas of `lean_layout`, response bodies in `lean_net`
     and raster tiles use them. Source: `lean_mem` crate docs say a 100k-element
     document held 10 MB and left 12.7 MB behind with the system allocator,
     under 0.5 MB with `PageVec`.
   - Allocator switch: on macOS, `lean_js::use_lean_malloc` (called first in
     both binaries) restarts the process once with `MallocSpaceEfficient=1`,
     because the system `malloc` otherwise keeps freed blocks of 8 KB and up.
     `lean_sys::release_free_memory` asks the allocator for its free pages.
     A `mimalloc` feature exists in `lean_sys`; nothing in the workspace enables it.
   - V8 gives memory it frees back to the system, and the V8 heap uses
     pointer compression (default feature, limits the heap to 4 GB).
7. Compaction and compression (`lean_mem`). Implemented: compressed style
   sheet sources (`CompressedStr`), packed tiles, and the pressure ladder below.
   A frozen page has the arrays of its document packed
   (`lean_shell::session::freeze`, `lean_sys::FrozenArenas`) and keeps its script
   heap. The snapshot container (`SnapshotWriter`, `tree`) exists in `lean_mem`,
   but `lean_shell` and `lean_window` do not use it.
8. Processes only where they are needed: see the next section.

### Processes

By default all pages are in the process of the window, each on a thread of its
own. Three kinds of helper process exist. They have a socket to the browser as
their only connection and put up a fence of the macOS sandbox before they take
anything (`lean_sys::fence`). What they send is checked and bounded by `lean_ipc`.

- `leanium-page` (experiment, `leanium-window --page-processes`): the document,
  its scripts, layout and raster of one page. It has no network, no profile
  and no cookies. The browser fetches for it and applies the rules of the
  security layer itself (`lean_ipc::want`, `lean_window::page::remote`). The browser also
  asks the font service of the system for it (`lean_paint::ask_through`), names the time zone (`TZ`), which
  the process cannot look up behind its fence, and keeps its compiled scripts (`lean_shell::far::Keeper`). It links no
  AppKit (`lean_window/build.rs`): each would cost memory in every process. It has the
  connections of WebSockets, starts the decoders and opens the loudspeakers for it
  (`lean_window::page::help`, `lean_shell::far`), and asks the user: lists, files,
  dialogs, downloads, find, printing (`remote/desk.rs`). Frames of the same site
  live in the process of the page, each with a record of its own in the browser
  (`security::Documents`), which its requests, sockets, dialogs and downloads are
  judged by. Frames of another site have a process for each site (`remote/far.rs`,
  `far_page`, `lean_ipc::far_frame`): the browser puts their pictures below what
  covers them in the page, gives them input, and writes the origin on letters
  between the processes. What is typed after a press waits in the browser until the
  processes have said where that went (`remote/far/keyboard.rs`). Such a frame can have others in it, also one of the site of
  the page, up to four deep (`remote/far/nest.rs`). Whether it may fill the screen is judged in the
  browser for all that is around it, and Esc needs no process (`remote/far/screen.rs`). A page shares its limits for requests, sockets,
  loudspeakers and decoders with these frames. Scrollbars of boxes and the
  controls of players go to the window as marks (`lean_ipc::favor::Marks`). When a tab in the background
  has stopped, the processes of its frames end if nothing is lost with them (`remote/far/turns.rs`). Fixed and sticky boxes are pictures of their own
  (`pads.rs`, `lean_ipc::pad`, `remote/pads.rs`), which become the layers of the scene. The list is at the top
  of `remote.rs`. Whether pages get processes is said by `--page-processes` or
  `--one-process`, else by the settings, else by `PAGE_PROCESSES` in
  `lean_window/src/settings.rs`, which is off. A page that the
  browser leaves has 200 ms for its last words, while the window goes on (`remote/bye.rs`). Service
  workers are judged by the browser (`lean_shell::far::Attendant`, `lean_ipc::serve`), and the script of
  each one runs in a `leanium-page` of its own (`lean_window/src/page/service.rs`,
  `lean_shell/src/service/engine.rs`). `BroadcastChannel` and `navigator.locks` (`lean_js::LockBook`) go through the browser
  (`lean_shell::far::Caster`). Cookies for scripts, `localStorage`, `sessionStorage` and databases stay with the
  browser (`lean_ipc::store`, `lean_shell::far::Keeper`): the process names a document by its
  number, and origin and partition come from the browser's record of that. Answers that are read as
  they come arrive in pieces, at most 1 MB ahead of the script (`lean_window/src/page/flows.rs`,
  `streams.rs`). The process starts while the document is fetched (`page/ahead.rs`). The browser holds pictures of rows only until
  they are tiles, and asks again for rows that come into view (`scene.rs`). Icons are drawn in the page process
  (`lean_ipc::icon`), and a page whose process has ended is loaded again by itself once (`browser/lost.rs`). None of that is built yet. *Merged with wave38
  and wave39, not built yet; nor is wave40.*
- `leanium-decode` (`lean_decode`): AVIF, sound and H.264. Each film and each sound
  has a process of its own; pictures share one only within one site on pages
  of one site. If the process or its fence cannot be had, the medium fails;
  nothing falls back to decoding in the process of the page. *Merged with
  wave37, not built yet*: in the last built state (0b04684b) these decoders run in
  the process that shows the page.
- `leanium-call` (`lean_call`, only with `RTCPeerConnection`): one for a document, from its first connection to its last. Its fence
  leaves it UDP and nothing else (`lean_sys::confine_call`): no TCP, no file, no name server, no other process. Servers (TURN) by TCP and TLS are
  dialled by the browser, which carries bytes without a look (`lean_call::streams`, `lean_net::ByteStream`). The browser looks up
  the names of servers and checks every word of script on the way there (`lean_call::words`). What script sees of an address
  of this machine is a random name ending in `.local`. In the browser, script reaches it by `lean_js::calls` and `lean_shell/src/calls.rs`;
  for a page process it is the browser that has it, see below. Sound does not touch script: `lean_shell/src/call_media.rs` makes
  packets of Opus of a track with the encoder of the system (`lean_sys::aac::OpusEncoder`, only our own sound), and what comes goes through
  `jitter.rs` to the fenced decoder and on to tracks. Pictures (`call_pictures.rs`) go out in H.264 of VideoToolbox (`lean_sys::encode`),
  in up to three qualities as the network allows, and come in H.264 or VP8 through the same fenced decoder. *Not built yet.*
- **The screen** (`lean_sys/src/capture/screen.rs`): a page may ask after a click, and the picker of macOS is the question. What the user
  chooses there is all that can be seen, for one time; the program never asks for the right to see all. Its sign is on the tab.
- Camera and microphone (not a process): `lean_sys::capture` has the devices, one thread for each that is on, and turns on nothing
  for a page (its `Job`) that the window has not allowed (`lean_window/src/browser/capture.rs`: the question, the sign on the tab,
  the end). `lean_shell/src/tracks.rs` carries what they give to players (`live_play.rs`) and Web Audio; script sees numbers
  (`lean_js::capture`). Tests make devices up (`capture::make_up`). *Not built yet.*
- **Media in page processes** (`lean_ipc::studio`, `lean_shell/src/far/studios.rs` in the browser, `far/studio.rs` in the page): tracks,
  connections, encoders and lines of sound are at the browser, the same as those of a page in its process, and what the page process says is what script
  would say to them. The page has only tracks that the browser feeds, while a player or Web Audio wants them; pictures come in memory that only the
  browser writes (`lean_sys::SheetPen`), two places for a track, and a page that is slow gets fewer. Only the document of the tab may use devices.
- `leanium-gpu` (`lean_gpu`, only with WebGL): one for all pages, from the first context until some seconds after the last. It translates
  shaders, keeps the state of all contexts and draws, each on a thread of its own. The device is opened before the fence, which
  then leaves only the compiler service of the system (`lean_sys::confine_gpu`): no file, no network, no other process. Pages
  of the browser's process and page processes, whose orders the browser passes on (`lean_gpu::relay`), go through one gate there (`own.rs`, `record.rs`):
  it knows which objects a context has, and limits data and what is under way. Answers have to fit their questions (`office.rs`), else the process
  ends, as it does when a context gives no sign of life for 12 seconds. Then all contexts are lost and the browser goes on.
  Pictures come back in memory that both see (`lean_sys::Sheet`) and are copied once, into the canvas; an `IOSurface` would need
  a Mach port, which the socket cannot carry. *Not built yet.*

### Tab lifecycle and pressure

`lean_window::lifecycle` defines four states:

| State | Dropped | On return |
|---|---|---|
| active | nothing | |
| hidden | tiles, display lists, decoded images; timers slowed, no animations | picture shown at once, painted again meanwhile |
| frozen | also parsed sheets and unused script memory; the document is packed; no script runs. Styles and layout only if memory is short | what was dropped is made again |
| discarded | the page; address, history, scroll position, form values are kept | page loaded again |

Hidden becomes frozen after `--freeze-after` (default 30 s) and discarded after
`--discard-after` (default 3600 s). Pages that load, play something, or hold
typed text are not frozen or discarded.
A page in a process of its own goes the same way (`page/remote/rest.rs`, `resting.rs`,
`lean_ipc::rest`): its process is told to freeze, and ended when the tab is discarded.
What such processes hold is read from the system and counts for `--memory-budget`; with
more than three of them a frozen tab is discarded after ten minutes. *Not built yet.*
Pressure: `lean_sys::OsPressure` reads the OS signal (macOS memorystatus, Linux
pressure information) and the footprint; `--memory-budget MB` adds a limit.
`lean_shell::relieve` then trims, in order: network (idle connections, DNS,
in-memory responses when critical), fonts, images, layout caches, script heap,
allocator. The browser freezes and then discards the tabs unused for longest.
`lean_mem::PressureController` (three stages: trim caches, compress, freeze) is
only named in a comment in `lean_shell`; the window works from `OsPressure`
and its own tab states.

## Speed rules (equal in weight to the memory rules)

1. JavaScript runs on V8 with its JIT; `--jitless` selects the no-JIT mode.
   Hot getters take a quick path that answers from the call frame (`quick.rs`);
   there is one wrapper per node and string caches for names and values.
2. Everything is incremental where it was built to be: restyle, layout update,
   tile stamps (an unchanged band keeps its tiles across layouts).
3. Parallel where it pays: sub-resource fetching on a bounded pool, page
   thread, UI thread and raster thread(s) separate. `lean_style` matches selectors
   on up to eight threads in documents of 12,000 nodes and more.
4. GPU compositing exists only as an experiment (`lean_window` feature `gpu`,
   `--compositor gpu`). Software raster is the path in use.
5. Cache-friendly data: arenas, indices instead of pointers.
6. Several crates carry benchmarks (`examples/`) or timed tests. `tools/lt` compares whole-page
   load time and memory against Chrome (`bench`), checks that a change draws
   the same pictures (`refcheck`) and that it is not slower or larger (`stats`).
   A change that slows a tracked benchmark by more than 5% needs a reason in the
   commit message (`stats compare` uses 5% for times, 3% for memory).
7. When memory and speed conflict, the default favours the foreground tab's
   speed and the background tabs' memory.

## Security layer

The rules of the web live in `lean_shell::security`; `lean_net` provides the
mechanisms. Every request but the document itself goes through one gate
(`security::fetch`).

- Origins and sites, referrer policies (`origin.rs`).
- Content Security Policy Level 3 and Subresource Integrity (`csp.rs`,
  `integrity.rs`); `lean_js` asks the host before it runs or inserts content.
- Mixed content: on a secure page, images from named hosts are fetched over
  https instead; other insecure sub-resources are refused.
  `upgrade-insecure-requests` upgrades all of them.
- With `--page-processes` the browser judges requests by the headers of the
  document that asks, that of the tab or of a frame in it, and by the policies of its
  `<meta>` elements once the page process has
  told of them (`security/meta.rs`): they are added, never taken back. A page
  process that is taken over before that never tells, and what a request is for,
  its nonce and its integrity stay its word.
- CORS with preflights, tainting, MIME type checks, cookie rules (`SameSite`).
- Private-network rule: requests of pages and sockets carry an `AddressPolicy`; a page may
  not reach an address on a more private network than its own
  (`AddressSpace`), checked after name resolution and for reused connections.
- Partitioning: the response cache (memory and disk), the blob store and HSTS
  recording are keyed by the top-level site. Connections, TLS tickets and the
  DNS cache are shared on purpose (see the `lean_net` docs).
- Hostile servers: header and decode limits, redirect-loop guard, HTTP/2 flood
  limits, timeouts (`lean_net/tests/hostile.rs`).
- Profile: `--profile DIR` keeps cookies and the HTTP cache on disk with `0700`/`0600`
  permissions, CRC-checked files, one writer at a time. `Profile::open_with_key`
  encrypts every file. On macOS the window does that for the profile in the
  user's data directory, with a key from the keychain (`lean_window::sealed`).
  A profile given with `--profile` is not encrypted. The headless
  binary keeps nothing without `--profile`. The window keeps a profile in the
  user's data directory unless `--incognito` is given. The separate test driver
  `leanium-driver` has no default profile. Only it includes the script interpreter,
  offscreen loop and stand-ins. It is excluded from app and update packages.
- Untrusted input: no `unsafe` outside `lean_sys` and the V8 FFI; parse errors
  are values; `lean_dom` and `lean_js` have hostile-input tests and a fuzz test.

Merged with wave37 and *not built yet*:

- Known HSTS hosts are asked over https before policies, origin, CORS and
  cookies are judged (09ce29af).
- An insecure origin cannot set a cookie beside a `Secure` one (761aa95a); all
  lines of `Cache-Control` count (ed77c5ed); at most two content encodings, with
  the limits holding between them (14013be3).
- WebAssembly memories count for the limit of the page (6a7bfe84), and so do the
  texts of the variables of an element (109ac94d).
- With `--page-processes`, a page process gets the sandbox of its tab (9790efb7)
  and of opaque responses only what they are for (4528362d).

### Windows that pages open

`window.open` gives a page a handle on the tab, and that tab an `opener` (`browser/contact.rs`). The link lasts while
pages lead from one to the next, as they do when somebody signs in with the account of another site. It ends when the
user enters an address, when the opener is replaced, and at a page that `Cross-Origin-Opener-Policy` isolates,
and stays ended if nothing comes of that load (204, stopped). From one page with `same-origin-allow-popups` to another
of its origin with the same policy, only the link with the opener of the tab ends on arrival, not those with its own
popups; any other change of policy, also to none, ends all. Messages
are JSON of at most 16 KB and need an exact target origin; `*` is dropped. Only an opener, and a window that was
opened empty, has a `location`. A window with a size comes to the front.

## Extensions

Built and tried as a whole with small extensions made for it: `an_extension_works_as_a_whole_and_after_a_restart` and the
others in `crates/lean_window/tests/extensions.rs`, in one process and with page processes. Extensions that others
have written are not part of the tests; uBlock Origin Lite was once fetched from the real store and turned on by
hand. Over a thousand of its rules cannot be used here, and what it blocks was not looked at. An extension with manifest version 3 comes from the Chrome Web Store (its address
or ID), or from a folder, `.zip` or `.crx` that the user picks or drops, all in `about:settings`. It is off until the user
has read and allowed what it may do.

- `lean_window::ext` reads and keeps them. `ext::host::Host` holds what they ask for and hear, and knows no
  window: it takes JSON that pages have sent, weighs each word, as page processes are not trusted, and gives back
  `Order`s, which `browser/extend.rs` carries out. Ordinary windows share one host and private ones another; an
  extension is in private windows only if the user lets it.
- `ext::market` fetches from the store only after the user's click, without cookies, over https, and up to a limit of
  size. What comes has to be signed as the extension that was meant. The tests use a store of their own on this machine.
- Script (`lean_shell/src/session/world.js`) has the interfaces in a world of its own in pages and frames. The
  browser says which document speaks and what address it has, not the page. A right that is not granted does not work.
- The background is a hidden page that ends after 30 seconds of rest and wakes for what it listens to.
- The popup below the button and the side panel are pages in the window (`browser/panes.rs`), notifications are cards on
  the page (`browser/notices.rs`), as the system does not tell of clicks on its own.
- Requests: `lean_shell::blocker` refuses by `declarativeNetRequest` rules and tells `webRequest` what it saw.
  Blocking is there only for `onAuthRequired` (`lean_net::login`): Basic, on allowed hosts, never for a proxy.
- Shortcuts go by the key, and by its place where the keyboard has other letters.
- Kept in the profile: storage, rules, registered scripts, and what the user has allowed. One that wants more when it is
  read again, also a background it did not have, is off until that is allowed
  (`a_background_that_comes_later_has_to_be_allowed`). Sites and interfaces are kept apart. An old list had them in one, where
  names could have come without being read; of those only harmless ones still count, and the user is asked once for the rest
  (`an_old_list_with_names_among_its_sites_allows_none_of_them`).

Rights that work: `storage`, `unlimitedStorage`, `tabs`, `activeTab`, `scripting`, `alarms`, `contextMenus`,
`webNavigation`, `webRequest`, `webRequestAuthProvider`, `declarativeNetRequest`, `idle`, `notifications`,
`offscreen`, `sidePanel`, `clipboardRead`, `clipboardWrite`. The settings name others that an extension wants.
Also there without a right: `runtime`, `i18n`, `action`, `commands`, `permissions`, `windows`, `extension` and
`management.getSelf`.

Not there: `nativeMessaging`, `cookies`, `downloads`, `history`, `bookmarks`, `identity`, `debugger`, `proxy`, `privacy`,
`userScripts`, `tabGroups`, `sessions`, `topSites`, `tts`, `devtools`, updates of extensions, `tabs.duplicate`, `move`, `group`,
`goBack` and `goForward`, `webRequest` that blocks or changes (but for `onAuthRequired`), Digest logins, and logins for
WebSockets. In `declarativeNetRequest` there is no redirect, no change of headers, no `regexFilter`, and no condition on
methods or tabs. There, but without effect, so that extensions do not fail: colors of the badge, `action.enable` and
`disable`, and listeners for headers in `webRequest`, `runtime.onMessageExternal`, `onSuspend` and
`onUpdateAvailable`, and `webNavigation.onErrorOccurred`, `onCreatedNavigationTarget` and `onHistoryStateUpdated`.
`action.openPopup` is refused, `setIcon` takes paths only, and alarms end with the browser.

The settings (`settings.rs`, `.css`, `.js`) are one page with a list of parts at the side; a form brings the user back to
the part that it was sent from.

## Media

`<video>`, `<audio>` and `new Audio()` play on macOS (`lean_shell::media`): MP3, AAC,
WAV and FLAC, and H.264 in MP4. A file is fetched through the same gate as every
sub-resource, in ranges, and only a window of it is kept. The tables of an MP4
are read by our own code (`mp4.rs`); the player thread drives the pictures by the
clock of the sound (`film.rs`). `controls` are drawn by the window (`controls.rs`).
The headless binary and the tests use a clock in place of the sound output.

Web Audio is in `lean_js::audio` (its interfaces in `prelude_audio.js`) *(not built yet)*. Each context
computes on a thread of its own, which starts when the context first runs (after the user has done
something), and waits without waking up while nothing can be heard. `lean_shell::web_audio` lends it a
loudspeaker and the decoders, and takes the sound of players to it. There is no `AudioWorklet`, and
`HRTF` sounds like `equalpower`.

`MediaSource` (*merged with wave37, not built yet*): script appends fragmented
MP4, `fmp4.rs` takes samples out of it, `mse.rs` keeps them within a limit, and
`mse_play.rs` plays them. WebM (`matroska.rs`) goes the same way, also as a file (`webm.rs`), with VP9, AV1 and
Opus. There is no DRM.

*(wave67, not built yet)* Ogg with Opus and Vorbis (`ogg.rs`) is read like a file of WebM, and `decodeAudioData`
takes both (`clips.rs`). VP8, which the system does not know, has a decoder of ours in `leanium-decode`
(`lean_decode/src/vp8.rs`). HTTP Live Streaming plays without script: `playlists.rs` reads the lists, `ts.rs`
pieces of MPEG-TS and plain AAC, and the thread of `hls.rs` loads pieces ahead into the stock of `mse_play.rs`,
in the quality that the connection allows. It asks for every list, key and piece through the gate, with the
request of the element. What the page plays goes to the browser when it changes (`session/stage.rs`,
`lean_ipc::stage`), which shows it in the system's list of what plays and takes the media keys
(`lean_window/src/browser/stage.rs`, `lean_sys::stage`); of a private window the system hears nothing. A film
can have a small window above all others, one for the program, after a click and until its page is gone: the
page sends one small picture at a time (`small.rs`), and the browser checks its size and whose it is.

WebGL 1 and 2 are an experiment that is off (`--webgl`, or the box in the settings), and only on
Apple silicon. They run in `leanium-gpu`, see above, never in the process of the browser or of a page. `lean_sys/src/shader` makes text for Metal of shaders,
with limits on its size, its variables and its loops; only what it made reaches `lean_sys::metal`, which
counts memory and work and compiles on threads of its own. `lean_paint/src/webgl` has the rules of GL.
A site whose work hung or failed loses its contexts and gets no other until the browser ends. After three crashes or hangs
within ten minutes nobody gets one.

Workers of a page have canvases of their own (`lean_js/src/worker_canvas.rs`, `lean_shell/src/worker_canvas.rs`), made on their
thread with the first one. What they draw for a `<canvas>` of the page comes as messages between the preludes, a frame at a time.

What a page may not do by itself goes through `PermissionAsk`: the page process passes a wish on, and the
browser checks the origin and whether the tab is in front. The clipboard, notifications and the location need
the word of the user, once for each site; only then is CoreLocation asked, in the browser (`lean_sys::locate`),
which asks the user itself the first time. `navigator.wakeLock` needs no question and ends with the tab in front.

## Updates

*(Not built yet, and absent from every build without `LEANIUM_UPDATE_ADDRESS`, `LEANIUM_UPDATE_KEY` and
`LEANIUM_UPDATE_TEAM`; what has to be done before the first one is in `tools/UPDATES.md`.)* The user is asked
once whether Leanium may look for a newer version, once a day. The list of versions is signed (Ed25519), counts for a
limited time, and none counts that is older than one seen before. The archive has to have the length and SHA-256 of the list, holds plain files and
folders only, and the app in it the Developer ID of the team. It waits in a folder beside the app. The next
window that starts while no other one holds the app (a shared lock on its `Info.plist`) exchanges the two by one
rename, so that all programs change together, and becomes the new one. `leanium-watch` of the old app looks on:
if the new version crashes or is killed before it has run for ten seconds, the old one comes back and that version is not tried again. If the user quits it or logs out before that, it is no failed start, and it is watched again the next time.

## Not there yet

WebGL by default, service and shared workers, permission questions (full screen needs a
click, notifications are denied), page zoom, context menu, accessibility tree,
spell check, DevTools, Linux and Windows builds (the
repository records builds and tests on macOS only; `lean_sys` has Linux branches
for memory and pressure, the window has Linux and Windows data-directory paths,
the clipboard and the allocator switch are macOS code), pages in processes of
their own by default. HTTP/3 and GPU compositing are behind cargo features that are
off by default. A page can still end the process it is in; `MILESTONES.md` has
the findings, and the evidence for each feature.

Hosts: a host is read in one place, `url::Host::parse_cow`, which every crate gets
through `url` (there is one version of it; nothing else parses the host of a URL,
and nothing decodes Punycode). A host in ASCII only becomes lower case, as the URL standard has it;
for that, `idna` is a changed copy in `third_party/idna`, because the one of the
registry refuses 764 of the 2,783 hosts in `url/` of the web platform tests. The
window shows every host as the parser writes it, in Punycode, so also `bücher.de`:
no name can look like another one, and no rule about mixed scripts is needed.

## Engineering rules

- A thread that is started for a page runs its work in `lean_sys::same_job`, so that a crash in it names the right tab.
- Each change keeps `cargo test -p <crate>` green and adds tests for new behaviour.
- No `unsafe` outside `lean_sys` and the `lean_js` FFI (`ffi.rs`).
- No panics on untrusted input: parse errors become values.
- Public items have doc comments. Commit messages: `area: what changed`.
- Parallel work: one agent per crate folder. Use your own target dir
  (`CARGO_TARGET_DIR=/Volumes/Predator/Caches/cargo-target/leanium-<crate>`).
  Only the coordinator edits the root `Cargo.toml`, `ARCHITECTURE.md` and
  `MILESTONES.md`.
