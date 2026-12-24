# Dependency and supply-chain policy

Echo evaluates the complete Windows, Linux, and macOS dependency graph with
Cargo Deny (Echo ships for Windows and Linux; the macOS targets keep GPUI's
macOS-only edges visible). `Cargo.lock` is authoritative for builds,
unexcepted advisories and yanked releases fail the gate, registries and Git
origins are allow-listed, and licenses are checked against `deny.toml`.

Run the dependency gate (`make deny`) with the repository-pinned toolchain:

```powershell
cargo deny --locked --all-features check advisories licenses bans sources
```

The gate deliberately allows duplicate versions as warnings. Resolving every
duplicate can force unrelated upstream major-version migrations and is not a
release blocker by itself. New yanked releases, vulnerabilities, unmaintained
crates, unknown sources, and unapproved licenses remain failures.

## Temporary RustSec exceptions

All exceptions below report **no safe upgrade**. They remain visible in the
repository policy and must be reviewed before each release. An exception must
be removed as soon as its exit condition is available, and `cargo deny` warns
(`unused-ignored-advisory = "warn"`) when an exception no longer matches
anything in the graph. Adding another exception requires an explicit reason
and exit condition in both this file and `deny.toml`.

| Advisory | Locked path | Why it remains | Exit condition |
|---|---|---|---|
| `RUSTSEC-2026-0192` | GPUI `fontdb`/`usvg`/`rustybuzz` -> `ttf-parser 0.25.1` | The rendering stack owns this parser and no safe upgrade exists. | Take upstream's `skrifa` migration after validating that shaping and SVG/font rendering are unchanged. |
| `RUSTSEC-2026-0370` | GPUI accesskit/atspi/oo7 and `notify-rust` -> `zbus 5` -> `zvariant 5` | `zbus 6` absorbed the fix, but GPUI's Linux stack still uses `zbus 5` (ashpd 0.13, accesskit_unix 0.22, atspi, oo7). `notify-rust` 4.19 moved to `zbus 6`; Echo holds it at 4.18 together with its KWin client, because moving them alone would ship a second `zbus` without clearing the advisory. | Move `notify-rust` and Echo's Linux KWin client (`src/utils/kwin.rs`) to `zbus 6` once GPUI's Linux stack does. |
| `RUSTSEC-2026-0371` | `zbus 5` -> `zbus_names 4` | Same `zbus 5` path as `RUSTSEC-2026-0370`. | The same `zbus 6` migration. |
| `RUSTSEC-2026-0372` | `zbus 5` -> `zvariant_derive 5` | Same `zbus 5` path as `RUSTSEC-2026-0370`. | The same `zbus 6` migration. |
| `RUSTSEC-2026-0543` | Echo, `echo-core` and `twitch-irc` -> `chrono 0.4.46` | RustSec classifies `chrono` as unmaintained; no vulnerability is reported and there is no safe upgrade. `twitch-irc` uses its types in the messages Echo receives, so moving Echo alone would not remove it. | `twitch-irc` stops depending on `chrono`; then move Echo's own timestamps to `jiff` or `time`. |

Postcard is the sole persistence writer and primary reader; the abandoned
`bincode` package is absent from the lockfile. The maintained, wire-compatible
`cu-bincode` fork is restricted to bounded, exact-consumption, decode-only
legacy DTOs so existing history and cache snapshots remain readable.

The GPUI fork's image codec trim keeps every format referenced by GPUI's
compiled image and clipboard paths while removing the unused AVIF encoder, DDS,
EXR, HDR, QOI, TGA, Rayon, and their transitive graph.
`cargo tree --locked --target all -i ravif` is empty, and `paste` is no longer
in the lockfile.

Link previews read only a page's head metadata (OpenGraph, Twitter and
description `<meta>` tags and the `<title>`), with Echo's own bounded scanner
(`src/backend/embeds/html_head.rs`) instead of an HTML parser. `scraper` and
its HTML/CSS stack (`html5ever`, `markup5ever`, `selectors`, `cssparser`,
`tendril`, `string_cache`, `phf` 0.14) are not in the lockfile;
`cargo tree --locked --target all -i html5ever` is empty.

Rule patterns run on `regex`. `fancy-regex` (with its own older `bit-set` and
`bit-vec`) is used only in `crates/echo-core/src/rule_pattern.rs`, for patterns
with look-around or a backreference, which `regex` cannot express. It shares
`regex-automata` and `regex-syntax` with `regex`, and every search it runs has
a step limit.

Echo installs rustls's ring provider (`backend::http::ensure_rustls_crypto_provider`)
and enables no crate feature that pulls in AWS-LC: its own `rustls` and
`tokio-rustls` use `ring`, and `twitch-irc` is built with `transport-tcp`
only, because Echo makes the IRC TLS stream itself
(`src/backend/irc/proxy_transport.rs`). GPUI's images load through Echo's own
client (`src/backend/gpui_http.rs`), so ring is the only TLS crypto library in
the build. rustls 0.23.48 deprecates its ring provider only for lacking
post-quantum key exchange; Echo keeps it.
`cargo tree --locked -e features --target all -i aws-lc-rs` (and `-i
aws-lc-sys`) match no package, and neither is in the lockfile.
`cargo tree --locked -e features --target all -i rustls` shows the rustls
features in use.

## Git sources

Echo uses only crates.io plus the small allow-list of upstream Git repositories
in `deny.toml` (`[sources]`). The Git dependencies come from the pinned GPUI
workspace, and the GPUI fork itself is reconstructed from the pinned
`zed-industries/gpui` revision and the patch series described in `docs/GPUI_FORK.md`. Every Git edge
is pinned to an immutable revision in `Cargo.lock`.
