# prelum-cli

Part of [Prelum](https://github.com/typographia/prelum).

Licensed under MIT OR Apache-2.0.

## PDF output

Build with `--features pdf` and select `-T pdf`. Streams are compressed with
deterministic FlateDecode and the header is `%PDF-1.7` by default. The PDF
writer options are:

- `--pdf-compress=on|off` (also `--pdf-compress on|off` and `--no-compress-pdf`)
- `--pdf-version=1.4|1.7|2.0`
- `--pdf-title TEXT`
- `--pdf-author TEXT`
- `--pdf-subject TEXT`
- `--pdf-keywords TEXT`
- `--pdf-creator TEXT`
- `--pdf-language TAG` (a BCP 47-shaped tag such as `en-US`)

Every value flag also accepts the `--flag=value` form. Unknown values are
usage errors (exit status 2). The PDF flags are ignored by the SVG and DVI
targets.

## Persistent report store

`--fixed-point N --store-dir DIR` caches settled report artifacts (`.aux`,
`.toc`, `.bbl`, ...) in a directory-backed, content-addressed keyed store.
Keys include the artifact schema, engine/format version, personality, semantic
CLI options, `SOURCE_DATE_EPOCH` (default `0`, integer), `PRELUM_MACHINE`
(default host OS/architecture), and the source/format/map/replay digests. A
later process in a fresh output directory reads the stored report state without
rewriting the entry and writes byte-identical outputs; changed keys miss and
write separate entries. Corrupt entries fall back to a cold build and are
repaired.

The native store lives in `prelum-cli`; wasm hosts implement
`prelum_input::HostStorage` over a host backend (for example an in-memory map
or JS storage) and use `prelum_input::HostStore` without `std::fs`.
