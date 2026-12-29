# Library builds across platforms

Use stable Rust on an Apple silicon Mac with the standard libraries for all
three targets installed and the dependencies in Cargo.lock cached locally.
With that toolchain first on PATH, run from the workspace root.

```sh
cargo build --offline --locked \
  --target x86_64-unknown-linux-gnu \
  --target x86_64-pc-windows-msvc \
  -p lean_sys -p lean_ipc -p lean_mem -p lean_style \
  --lib --keep-going --target aarch64-apple-darwin
```

Results on 29 December 2026 for the platform changes based on `3ec34f88`.
Each row covers all four libraries named above.

| Cargo target | Baseline in lean_sys | Library build with platform changes |
| --- | --- | --- |
| x86_64-unknown-linux-gnu | 4 errors, macOS Escape imports | Passed with Unix transport |
| x86_64-pc-windows-msvc | 46 errors including Escape, descriptors, poll and getrusage | Passed with frame and control codecs, without Unix transport |
| aarch64-apple-darwin | Host control | Passed with Escape and VideoToolbox |

The library build checks the encoder signature required by the recorder
and call pictures in `lean_shell`. Off macOS opening the encoder returns
`None`. Windows frames own local handles. No helper connection or handle
transfer is provided there. Windows RSS figures are unavailable (zero per
`ProcessMemory`). Job tracking is independent of Unix crash delivery.

## Separate acceptance

The library build runs no tests and links no browser executable. Run the
encoder, frame, job and existing Unix tests separately on applicable hosts.
Unix socket and process integration tests still need Unix. On Apple silicon
compare `metal::drawing::slices_and_levels_can_stand_alone` on the base and
the changed tree with the same GPU. Check that GPU setup succeeds since the
test returns early without it. A baseline failure is unconfirmed here.

## Towards a native window

* Linux needs a build of the remaining crates and binaries with target V8
  and native dependencies, then a link and local window tests with winit
  and softbuffer on X11 and Wayland. Unix IPC alone does not provide the
  macOS sandbox or shared picture mappings.
* Windows needs native support for callers of Unix helper transport, crash
  reporting and shared mappings. Review Unix file operations in
  `lean_window/src/handles.rs`, process status in `page/processes.rs` and
  nix resource measurements in `script.rs`. Verify V8, the MSVC linker and
  Windows SDK separately, then link and exercise the native window.
* Neither target has a native dependency inventory or a window result from
  this check. Keep unavailable fenced operations unavailable. Changes to
  isolation, permissions and profiles require separate work. Use only local
  test pages and no real profiles. Packaging comes after native tests.
