# WebGL: what it would take (note from before; numbers are estimates)

WebGL 1 has its first stage on macOS on Apple silicon: `prelude_webgl.js`, `lean_paint/src/webgl/`, `lean_sys/src/metal.rs`. It
differs from this note: Metal without `wgpu`, a translator of its own, and one call at a time. WebGL 2 is still open.

1. **Shape.** Like canvas 2D: `getContext('webgl'|'webgl2')` opens a context at the host (`gl_open/gl_draw/gl_close`), calls are encoded into a command buffer that leaves with the end of the script call or at about 1 MB.
2. **Objects** (buffers, textures, programs, ...) are numbers given out in `lean_js`, so that `create*` needs no answer; `v8::Weak` ends them as it does canvases.
3. **Answers.** `readPixels`, `getError`, `getShaderParameter`, `getProgramParameter`, `getUniformLocation`, `checkFramebufferStatus` and `getBufferSubData` flush and wait. Most state is mirrored in `lean_js`, so that `getParameter` does not.
4. **Size of the API.** WebGL 1: about 140 methods and 300 constants; WebGL 2: about 90 methods and 260 constants more; a dozen interfaces, some 25 extensions of which 8 matter. Typed arrays are copied into the buffer.
5. **Backend.** `wgpu` (MIT/Apache-2.0), which `lean_window` has already behind `gpu`: Metal, Vulkan, D3D12. It is not GL: state becomes cached pipelines, and triangle fans, 8-bit indices, `LINE_LOOP`, clip depth and the flipped y axis are emulated. `glow` over system GL is thinner, but GL is deprecated on macOS and its drivers are the larger attack surface.
6. **Shaders.** `naga` (MIT/Apache-2.0) reads desktop GLSL 4.40+ only, not GLSL ES 1.00/3.00. Needed: an own ES front end (lexer, preprocessor, type check, limits of the ES appendix) that writes naga IR; this is the largest part.
7. **Security, shaders.** Never hand page source to a driver; bounds checks of naga on for all arrays; limits on source size, nesting, loops and compile time; reserved names refused.
8. **Security, commands.** Validate at the host: index ranges against buffer sizes, formats, framebuffer completeness, feedback loops; clear all new memory; tainted pictures refused in `texImage2D`; a GPU watchdog and `webglcontextlost`; ideally in a GPU process.
9. **Fingerprinting.** `WEBGL_debug_renderer_info` absent, limits rounded to a few classes.
10. **Memory.** Script side 20-40 KB per context and a buffer of up to 1 MB while drawing; GPU side at 1280x720 about 11 MB (two colour buffers and depth), about 26 MB more with 4x MSAA; the device 20-40 MB once per process. Limit: 8 live contexts, the oldest is lost first; frozen tabs lose theirs.
11. **Effort.** GLSL ES front end 5-6k lines, translation of state 4-5k, bindings 3k, validation 2-3k. Order: WebGL 1 without extensions, then instancing and vertex arrays, then WebGL 2.
12. **Test.** The Khronos conformance suite (MIT) can run in the shell; fuzz the front end and the command decoder.
