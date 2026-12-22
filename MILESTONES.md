# Milestones

Reference numbers (headless, 1280x720, one page, macOS arm64, Chrome for
Testing 158 summed over all processes): example.com 502 MB, Hacker News 508 MB,
Wikipedia "Web browser" 862 MB.

## M1: static pages, no JavaScript
Exit criteria, all measured by `tools/bench`:
- `leanium --headless --screenshot out.png <url>` renders example.com, Hacker
  News and the Wikipedia article so that text, colours, boxes and images are
  recognisably the same as Chrome's screenshot (reviewed side by side).
- Peak memory: under 40 MB for example.com and Hacker News, under 120 MB for Wikipedia.
- Load-to-pixels: at most Chrome's time for example.com and Hacker News, under
  1.5x for Wikipedia, same page from a warm network.
- A 100k-node document parses, styles and lays out in linear time.

## M2: JavaScript with V8
- V8 embedded through the `v8` crate; DOM core bindings; timers, fetch, events.
- Per-tab policy: full JIT, or jitless with a heap cap for background tabs.
- Hacker News and Wikipedia stay within the M1 memory limits plus 25 MB.
- JS micro-benchmarks within 1.2x of Chrome with JIT on; DOM-heavy benchmarks
  (create/append/query 100k nodes) at least as fast as Chrome.

## M3: a usable window
- Window, input, scrolling, navigation, tabs; GPU compositing; 60 fps scrolling
  on the milestone pages, input-to-frame latency no worse than Chrome.
- Forms, cookies, persistent storage, HTTP cache.

## M4: the long tail
- Media, canvas, WebGL, service workers, DevTools protocol, extensions,
  optional process isolation, web-platform-tests in CI.
