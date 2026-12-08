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

## Implementation notes

- **`timestamp` is `DOUBLE`, not `TIMESTAMP`.** `BgpElem::timestamp` is an `f64` of unix
  seconds. Converting it to `TIMESTAMP` would round and would force a timezone choice;
  DuckDB's `to_timestamp()` is available when a reader wants a time type.
- **`elem_type` is `VARCHAR` with the parser's own letters**, `A` and `W`, exactly as
  `BgpElem`'s `Display` prints them.
- **`as_path` is `BIGINT[]` in wire order.** Segments are flattened in the order they
  appear, AS_SET members keep their stored order rather than being sorted, and
  confederation segments are included. On the fixture, `as_path[1] = peer_asn` for 17322
  of 17331 rows; the 9 exceptions are route-server peers that do not prepend their own
  ASN.
- **No `collector` column.** `BgpElem` at the pinned parser revision has no `collector`
  field. A collector name is a property of the file, not of the record, and this
  function takes one path; inventing the column from the path would make two rows from
  different collectors indistinguishable from one that guessed.
- **Projection pushdown is off.** The DuckDB 2.0.1 C API v2 has no
  `data_chunk_set_size`, so a scan that projects zero columns cannot report a row count
  and `SELECT count(*)` would silently return 0. DuckDB still applies projection above
  the scan; the extension fills all 13 columns per chunk.
- **One worker per scan.** `GlobalState` is a `Mutex` around the element iterator,
  because the iterator is `Send` but not `Sync`. Splitting one MRT file across workers
  needs a record-offset index, which the parser does not build.
- **Streaming, measured.** Peak RSS for `SELECT count(*)` over the 156 KB fixture is
  65,528 kB; over a 100x concatenation (21 MB gzipped, 1,733,100 elements) it is
  94,484 kB. Row count grew 100x, memory grew 1.4x, and none of the growth is
  proportional to the number of elements.

## Known limits

- **AS_SET and AS_CONFED flattening.** `as_path` is a flat `BIGINT[]`. An AS_SET with
  three members becomes three consecutive entries, and confederation segments are
  included as ordinary ASNs. `len(as_path)` therefore counts members, not hops, on
  paths that contain sets. Exposing the segment structure (for example a parallel
  column with the wire form) is not implemented.
- **BMP is untested.** `BgpkitParser::new` dispatches BMP as well as MRT, and the
  function description names only MRT because no BMP fixture has been run through the
  extension yet.

## Open questions

- Filter pushdown. The parser iterator is pull based, so a streaming table function maps
  cleanly, but a `WHERE peer_asn = ?` cannot skip rows inside a record: a RIB record
  interleaves peers. Only `prefix` containment and a time range could prune anything,
  and neither is plumbed yet.
- Whether to expose a collector name as an explicit second argument, for files whose
  provenance is known to the caller.
