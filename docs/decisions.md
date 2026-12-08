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
- **No `collector` column on `bgpkit_read_mrt`.** `BgpElem` at the pinned parser
  revision has no `collector` field. A collector name is a property of the file, not of
  the record, and this function takes one path; inventing the column from the path
  would make two rows from different collectors indistinguishable from one that
  guessed. `bgpkit_search` does expose it, because every one of its rows comes from a
  listing row that names the collector for that file URL.
- **Projection pushdown is off.** The DuckDB 2.0.1 C API v2 has no
  `data_chunk_set_size`, so a scan that projects zero columns cannot report a row count
  and `SELECT count(*)` would silently return 0. DuckDB still applies projection above
  the scan; the extension fills all 13 columns per chunk.
- **One worker per `bgpkit_read_mrt` scan.** `GlobalState` is a `Mutex` around the
  element iterator, because the iterator is `Send` but not `Sync`. Splitting one MRT
  file across workers needs a record-offset index, which the parser does not build.
  `bgpkit_search` gets its parallelism by giving each worker its own file and its own
  parser; see below.
- **Streaming, measured.** Peak RSS for `SELECT count(*)` over the 156 KB fixture is
  65,528 kB; over a 100x concatenation (21 MB gzipped, 1,733,100 elements) it is
  94,484 kB. Row count grew 100x, memory grew 1.4x, and none of the growth is
  proportional to the number of elements.

## Parallelism: across files, not across elements

Measured on this host: parsing a 4 MB RIS updates file takes 0.24 s for 390k elements;
downloading the same file takes 4-9 s. Four downloads started together finish 2.25x
faster than four in a row. A scan that parallelised parsing would spend its time
waiting for the network; a scan that parallelises files overlaps the wait.

So the unit of work is the file:

- `GlobalState` is a `Mutex` over the pending file queue plus the filter. The lock is
  held to pop a file and, once per worker, to copy the filter; it is never held while a
  file is parsed or a chunk is written.
- Each worker opens its own `BgpkitParser` and drains it into chunks. One parser per
  worker is a correctness requirement, not a preference: `ElemIterator` is `Send` but
  not `Sync`, and sharing one would need the lock held across the whole parse, which
  serialises the scan and brings the wait back.
- `max_threads` is the `threads` argument and the scan declares
  `OrderPreservation::None`. Without the latter DuckDB requires insertion order and
  serialises the scan behind a partition-data callback.
- DuckDB 2.0.1 does not end the whole scan when one worker returns an empty chunk: a
  zero-row return finishes that pipeline only (`PhysicalTableScan::GetDataInternal`
  returns per call and `PipelineExecutor::FetchFromSource` finalises that executor).
  A worker that finds the queue empty is done while the others keep scanning. This was
  read in the DuckDB source bundled with `libduckdb-sys`, and it is asserted by the e2e
  check that `threads := 1` and `threads := 8` return the same count and the same
  sorted set of `(prefix, peer_asn, timestamp)`.
- Rows from different files interleave, so the scan cannot promise an order. That is
  what the README's `ORDER BY` note is about: a caller who needs an order asks for it
  explicitly and pays for the sort.

## max_files is a pre-flight guard

The listing response carries `total`. Before the first MRT download, the scan compares
it with `max_files` and fails if it is larger, naming the total, the window and the
limit.

The alternative, stopping after `max_files` files, produces a result that looks
complete and is not. A count over 10000 of 20000 files is not an estimate of the
answer; it is the exact answer to a different question, and nothing in the result says
which question was asked. A table function has no way to return "partial", so the
choice is between an error and a wrong number, and the error is the only honest one.

The limit also bounds the damage of a mistyped window: `since := '2026-01-01'` against
today is millions of files, and the guard turns that into one listing request and a
message instead of an accidental multi-gigabyte download.

## What remains sequential

- **The file listing.** Page `n+1` is requested after page `n` is exhausted. A page is
  about 300 kB of JSON for 1000 files; fetching pages in parallel would save
  milliseconds against downloads that take seconds, and it would race the `max_files`
  check against a total that can change between pages.
- **`bgpkit_read_mrt`.** One MRT file is one ordered byte stream and the parser builds
  no record-offset index, so a second worker has nothing to start from. Splitting a
  file would need an index pass and a way to re-enter the stream at an offset.
- **Filtering inside one file.** Elements come out of a pull iterator in record order;
  a worker filtering a file cannot hand half of it to another worker.

## Time and file boundaries

- **`since`/`until` are `TIMESTAMP`, read as UTC.** Every timestamp the extension emits
  is zone-less UTC and the API's window is zone-less UTC too. A `TIMESTAMPTZ` argument
  would be converted through the session time zone, so the same SQL text would mean
  different windows on different machines. DuckDB refuses the implicit
  `TIMESTAMPTZ` -> `TIMESTAMP` cast for an argument, so `now()` is a bind error rather
  than a silent shift; `now() AT TIME ZONE 'UTC'` is the explicit form, and the README
  says so.
- **The window filters elements, not only files.** A five-minute updates file can
  straddle the edge of the window, and a RIB dump's elements carry the dump's own
  timestamp; both are compared against `[since, until]` during the scan.
- **A chunk never mixes files.** `collector` and `file_url` describe a file, so a
  worker stops at a file boundary with the rows it has. The cost is a shorter chunk at
  every file end; the benefit is that the two extra columns cannot be wrong.

## Remote fetches

MRT files are downloaded by the extension rather than handed to the parser as URLs. The
parser's own HTTP path has no timeout and no reuse, so a stalled connection hangs the query
and a repeated window downloads the same bytes again. The fetcher caps connect at 10 s and
response at 30 s, makes one attempt, and caches the bytes under
`$BGPKIT_DUCKDB_CACHE` (default `~/.cache/bgpkit-duckdb`, 5 GB, oldest first eviction).
A failed download names the URL in the error, so a rerun is explicit rather than a silent
retry inside a query.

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
  interleaves peers. `bgpkit_search` takes explicit arguments instead of reading the
  query's filters, because its arguments do more than filter: `max_files` and
  `threads` change what is downloaded, not just what is kept. Teaching it
  `pushdown_filter` for `prefix`/`origin_asn`/`peer_asn` would let `WHERE` clauses prune
  the same way, at the cost of two ways to write the same filter.
- `bgpkit_read_mrt` still has no collector column: the parser has no collector field and
  one path says nothing about provenance. `bgpkit_mrt_files` and `bgpkit_search` do,
  because the listing names the collector for each file.
- A record-offset index for MRT files would let one large RIB file be split across
  workers. The parser does not build one, and a byte-offset index would have to be
  maintained per compression format.
