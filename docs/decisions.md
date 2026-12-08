# Design decisions

## Repository boundary

This extension depends on `bgpkit-parser`; the parser does not depend on the extension.
Keeping the downstream binding out of the upstream repository forces the extension to
use only published API. If the extension ever needs internals, that is a gap in the
parser's public interface, and the fix belongs in the parser.

The two projects also release on different axes. `bgpkit-parser` tracks semantic
versioning, MSRV 1.88, the WASM build, and the npm package. The extension tracks the
DuckDB version and the target platform matrix. Sharing a repository would make each
one wait on the other, and every extension release would add tags and binaries to the
parser's release history, which downstream library users read.

## Parser dependency

`bgpkit-parser` is pinned by git revision, not by crates.io version. A weekly scheduled
workflow runs `cargo update` against the parser and opens a pull request when `main`
moves. CI on that pull request is the compatibility sentinel: a breaking parser change
shows up within a week, and the extension can adopt a parser fix immediately instead of
waiting for a parser release.

## DuckDB dependency

`duckdb-neo` is pinned to an exact version (`=0.20001.0` for DuckDB 2.0.1). Extension
binaries are version locked to the DuckDB version that loads them, so this pin is
bumped deliberately, once per DuckDB release.

## Artifacts and trust

- Source lives here. Build artifacts never do.
- Binaries go to R2 under `ext.bgpkit.com`, one directory per DuckDB version and
  platform, signed with the release key.
- `.well-known/duckdb-extension-repo.json` is served from `bgpkit.com`. The trust root
  and the binaries are on different hosts, so a compromise of either produces a
  fingerprint mismatch.
- The signing key fingerprint is published in the README and on the site, never only
  by the host serving the repository.

## Open questions

- Column set and types for `bgpkit_read_mrt`. Current intent: one row per BGP element
  with `timestamp`, `elem_type`, `prefix`, `peer_ip`, `peer_asn`, `peer_bgp_id`,
  `next_hop`, `as_path VARCHAR[]`, `origin_asns`, `origin`, `local_pref`, `med`,
  `communities`, `collector`.
- Filter pushdown. The parser iterator is pull based, so a streaming table function
  maps cleanly. Which predicates to push (`peer_asn`, `prefix` containment, time
  range) is undecided.
- Memory behavior on large RIBs. The table function must not materialize the file.
- Whether to expose a remote source (`https://data.bgpkit.com/...`), which requires
  the parser's `http`, `gz`, `bz`, and `zstd` features.
