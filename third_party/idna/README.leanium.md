# idna 1.1.0, changed

From the cargo registry (MIT OR Apache-2.0, see `LICENSE-MIT` and
`LICENSE-APACHE`), used by way of `[patch.crates-io]` in the root `Cargo.toml`.
Only `url` uses it, and turns every host of a special scheme into ASCII with one
function of it: `domain_to_ascii_from_cow`.

Why: for a host that is ASCII, the URL standard (section "IDNA") only
makes it lower case and refuses the forbidden code points. The crate also decodes its `xn--` labels and refuses the host if one is
not valid. That is 764 of the 2,783 hosts in `url/` of the web platform tests.
`url` has no way past this call, and the crate has no option for it.

Changed, marked `Leanium:`

| Place | Change |
|---|---|
| `src/lib.rs`, `domain_to_ascii_from_cow` | a host in ASCII goes to the new `lower_cased` |
| `src/lib.rs`, `domain_to_ascii_cow` | calls the one above, so that both agree |
| `src/uts46.rs`, `AsciiDenyList::denies` | new, for `lower_cased` |

A host with any other character goes the old way: `xn--a.ß` is still refused.
The other functions (`domain_to_unicode`, `domain_to_ascii_strict`, `Uts46`) are
as they were.

Left out: `tests`, `benches` and their entries in `Cargo.toml`, `Cargo.lock`,
`Cargo.toml.orig`. Not ours: do not format, lint or count it. When a release of
`url` or `idna` accepts `https://xn--a/` (the tests `hosts_in_ascii_*` tell),
delete this directory and its `[patch.crates-io]` entry.
