# tiny-skia-path 0.12.0, changed

From the cargo registry (BSD-3-Clause, see `LICENSE`), used by way of
`[patch.crates-io]` in the root `Cargo.toml`.

Why: `usvg`, `resvg` and our canvas give this crate numbers that a page
chooses, and it calls `unwrap()` on results that those numbers can make `None`.
A panic ends the browser. Four lines are changed, marked `Leanium:`

| Line | Reached by | Instead of the panic |
|---|---|---|
| `src/rect.rs`, `NonZeroRect::bbox_transform` | a pattern, mask or filter on a shape too thin for `x + w > x` | the box as it was |
| `src/size.rs`, `size_scale_f64` (two) | `<image>` in an SVG with sides like 1e-30 and 1e30 | the size to fit into |
| `src/path_geometry.rs`, `find_quad_max_curvature` | a line along `quadraticCurveTo(1e38, ..)` | the start of the curve |

Left out: `Cargo.lock`, `Cargo.toml.orig`. Not ours: do not format, lint or
count it. When a release upstream no longer panics there (the tests
`odd_boxes_do_not_panic` and `random::` in `lean_paint` tell), delete this
directory, the `[patch.crates-io]` entry and `exclude` in the root `Cargo.toml`.
