# bgpkit-duckdb

A DuckDB extension that reads MRT data (RIB dumps and BGP updates) directly in SQL,
built on [bgpkit-parser](https://github.com/bgpkit/bgpkit-parser).

Status: 0.1.0 is published for DuckDB v2.0.1 on linux_amd64, osx_arm64 and osx_amd64.
Four functions,
`bgpkit_version()`, `bgpkit_read_mrt(path)`, `bgpkit_mrt_files(...)` and
`bgpkit_search(...)`. Other platforms and DuckDB versions need a build from source.

## Install

```sql
-- DuckDB 2.0.1 or later
CREATE EXTENSION REPOSITORY bgpkit.com;
INSTALL AND LOAD bgpkit FROM bgpkit.com;

SELECT bgpkit_version();
```

The repository is served from `duckdb.bgpkit.com`; the statement only names
`bgpkit.com`. An extension installed from a repository loads with the repository named,
so the load form is `INSTALL AND LOAD ... FROM bgpkit.com`. Install page, signing key
fingerprint and the direct download: <https://bgpkit.com/duckdb/>.

Installed extensions are cached per DuckDB version under `~/.duckdb/extensions`; after a
new release, run `INSTALL bgpkit FROM bgpkit.com` again to replace the cached copy.

## SQL surface

```sql
LOAD '/absolute/path/to/bgpkit.duckdb_extension';  -- build-from-source layout

SELECT bgpkit_version();
-- bgpkit 0.1.0 (bgpkit-parser 0.25.0)

SELECT prefix, peer_asn, as_path
FROM bgpkit_read_mrt('tests/fixtures/bview.slice.gz')
LIMIT 5;

SELECT file_id, collector, ts_start, exact_size, url
FROM bgpkit_mrt_files(collector := 'rrc00', project := 'ripe-ris',
                      data_type := 'updates',
                      since := '2026-12-08 15:00:00', until := '2026-12-08 16:00:00');

SELECT timestamp, elem_type, peer_asn, as_path
FROM bgpkit_search(prefix := '105.208.0.0/12', collector := 'rrc00',
                   since := '2026-12-08 15:00:00', until := '2026-12-08 16:00:00')
ORDER BY timestamp;
```

### `bgpkit_read_mrt(path)`

Streams one row per BGP element. `path` is passed to
`bgpkit_parser::BgpkitParser::new`, so a local file is read in process and decompressed
(`.gz`, `.bz2`, `.zst`) on the fly, and an `http(s)://` URL is fetched by the same
parser. Both the local and the HTTP path were exercised on the fixture (the HTTP one
against a local server, `SELECT count(*)` = 17331 either way).

| column | DuckDB type | source |
|---|---|---|
| timestamp | DOUBLE | `BgpElem::timestamp`, unix seconds |
| elem_type | VARCHAR | `A` announce, `W` withdraw |
| prefix | VARCHAR | CIDR text |
| peer_ip | VARCHAR | collector peer address |
| peer_asn | BIGINT | 32-bit ASN |
| peer_bgp_id | VARCHAR | router ID, NULL when the record carries no OPEN or peer table entry |
| next_hop | VARCHAR | NULL when absent |
| as_path | BIGINT[] | ASNs in path order, AS_SET members in stored order, confederation segments included |
| origin_asns | BIGINT[] | NULL when absent |
| origin | VARCHAR | `IGP`, `EGP`, `INCOMPLETE`, NULL when absent |
| local_pref | BIGINT | NULL when absent |
| med | BIGINT | NULL when absent |
| communities | VARCHAR[] | standard, extended, large and IPv6 extended, as text |

Both list columns are DuckDB `LIST` values, so `len(as_path)`, `as_path[1]` and
`list_contains()` apply. There is no `bgpkit_as_path_length()` or string conversion
helper: see Naming.

`as_path` is flat: an AS_SET with three members contributes three entries, so
`len(as_path)` on a path that contains a set counts members, not hops. The wire form
that distinguishes sequences from sets is not exposed yet; see docs/decisions.md.

### `bgpkit_mrt_files(...)`

The file listing of the BGPKIT API (`GET /v4/mrt/files`) as a table. Every argument is
named-only and optional.

| argument | type | default |
|---|---|---|
| `collector` | VARCHAR | NULL, every collector |
| `project` | VARCHAR | NULL, every project |
| `data_type` | VARCHAR | NULL, both `updates` and `rib` |
| `since` | TIMESTAMP | one hour before `until` |
| `until` | TIMESTAMP | now |
| `api_url` | VARCHAR | `https://api.bgpkit.com` |

| column | DuckDB type |
|---|---|
| file_id | BIGINT |
| collector | VARCHAR |
| project | VARCHAR |
| data_type | VARCHAR |
| ts_start | TIMESTAMP |
| ts_end | TIMESTAMP |
| first_seen | TIMESTAMP |
| url | VARCHAR |
| rough_size | BIGINT |
| exact_size | BIGINT |

`since`/`until` are zone-less UTC, the same convention as every timestamp this
extension emits. DuckDB's `now()` is a `TIMESTAMPTZ` and is not implicitly cast to a
`TIMESTAMP` here, so it is rejected rather than silently shifted: write `now() AT TIME
ZONE 'UTC'` when you mean the current UTC instant, as in
`since := now() AT TIME ZONE 'UTC' - INTERVAL 1 HOUR`.

Pages are requested with `page_size=1000` and streamed: page `n+1` is fetched only
when page `n` is exhausted. Pagination follows the `page_size` the response reports,
not the one that was asked for, because a server may cap it.

### `bgpkit_search(...)`

Filtered BGP elements from a window of MRT files. The API has no element-level search,
so the scan lists the files for the window through the same client and parses each one
with `bgpkit-parser`.

| argument | type | default |
|---|---|---|
| `prefix` | VARCHAR | NULL, every prefix |
| `origin_asn` | BIGINT | NULL |
| `peer_asn` | BIGINT | NULL |
| `elem_type` | VARCHAR | NULL, both `A` and `W` |
| `collector` | VARCHAR | NULL |
| `since` | TIMESTAMP | one hour before `until` |
| `until` | TIMESTAMP | now |
| `data_type` | VARCHAR | `updates` |
| `include_super` | BOOLEAN | `false` |
| `include_sub` | BOOLEAN | `false` |
| `max_files` | BIGINT | `10000` |
| `api_url` | VARCHAR | `https://api.bgpkit.com` |
| `threads` | BIGINT | `8` |

The output is the 13 `bgpkit_read_mrt` columns in the same order and types, followed by
`collector` VARCHAR and `file_url` VARCHAR. Filtering happens inside the scan: only
matching elements are ever written to a vector.

Semantics:

- `prefix` matches exactly by default, comparing networks rather than wire bytes.
  `include_sub := true` also matches more-specific prefixes inside it; `include_super
  := true` also matches shorter prefixes that cover it. An AS path is not consulted:
  a /24 inside a /16 matches even when the /16 itself is not announced.
- `origin_asn` matches any member of `origin_asns`, not just the last one. A withdraw
  carries no origin and therefore never matches an origin filter.
- `peer_asn` matches the element's peer, not the origin.
- `elem_type` is `A` or `W` (case-insensitive); anything else is an error.
- `since`/`until` filter which files are listed *and* which elements are kept: a file
  can straddle the edge of the window.
- `max_files` is a pre-flight guard. If the API reports more files than this, the scan
  fails before the first MRT download, naming the total, the window and the limit. It
  never truncates: a result that silently covers part of the window is worse than an
  error.
- `threads` is the number of workers DuckDB may run. Each worker owns one file at a
  time and its own parser.

**Ordering.** The scan declares `OrderPreservation::None` so workers can run in
parallel: rows arrive in file-completion order, and two runs of the same query can
return them in different orders. Add `ORDER BY` when the order matters, and expect it
to sort the whole result:

```sql
SELECT * FROM bgpkit_search(prefix := '105.208.0.0/12', collector := 'rrc00')
ORDER BY timestamp, peer_asn;
```

`count(*)`, aggregates and `ORDER BY` are unaffected by the scan's order; only the
literal row order of an unordered `SELECT *` is.

## Cost, measured

On this host (linux_amd64, DuckDB v2.0.1), 2026-12-08:

| step | measured | note |
|---|---|---|
| parse a 4 MB RIS updates file | 0.24 s | 390k elements, one core, in process |
| download the same file | 4-9 s | network bound, so the scan is I/O bound |
| four downloads, sequential vs four at once | 2.25x faster | overlapping downloads pay |
| `bgpkit_search`, 3 fixture files, 150 ms per file, `threads := 1` | 1.12 s | `scripts/e2e-search.sh` setup |
| the same query, `threads := 8` | 0.44 s | 2.6x; 51993 rows either way |
| `bgpkit_search`, live rrc00, 12 files, one hour, `threads := 1` | 13 s, 16 s, 88 s | 1 matching row, three runs |
| the same query, `threads := 8` | 6.3 s, 8.3 s, 11 s | 1 matching row, three runs |

The live numbers are three runs of the smoke test below. Downloads dominate, which is
the reason the parallelism is across files and not across elements; the spread comes
from one slow file, which a single worker pays for in full and eight workers hide
behind the other eleven. The mock numbers are reproducible on any day; the live ones
move with the network.

## Live smoke test

Not part of CI and not wired into any make target: it needs the network and it depends
on what the collectors published today. One hour, one collector, one prefix taken from
the fixture:

```sh
./.tools/duckdb -no-agent -unsigned -noheader -list -c "
LOAD 'build/release/bgpkit.duckdb_extension';
SELECT count(*) FROM bgpkit_search(prefix := '105.208.0.0/12', collector := 'rrc00',
    since := '2026-12-08 15:00:00', until := '2026-12-08 16:00:00');"
```

On 2026-12-08 that listed 12 files for `rrc00`/`ripe-ris`/`updates` and returned 1
element in 6.3 s at the default `threads := 8`; two later runs took 8.3 s and 10.7 s,
while `threads := 1` took 13 s, 16 s and, when one download stalled, 88 s.

## Build

Requires a Rust toolchain (1.88+) and the DuckDB v2.0.1 CLI. The extension binary is
locked to the exact DuckDB version and platform it was built for, so v1.3.2 (the distro
binary) refuses to load it:

```
Invalid Input Error: Failed to load '.../bgpkit.duckdb_extension', The file was built
specifically for DuckDB version 'v2.0.1' and can only be loaded with that version of
DuckDB. (this version of DuckDB is 'v1.3.2')
```

Put the v2.0.1 CLI at `.tools/duckdb` (gitignored) or pass `DUCKDB=/path/to/duckdb`:

```sh
mkdir -p .tools && cd .tools
curl -sSL -o duckdb.tar.gz \
  https://github.com/duckdb/duckdb/releases/download/v2.0.1/duckdb-cli-linux-amd64.tar.gz
tar -xzf duckdb.tar.gz && rm duckdb.tar.gz && cd ..
```

Then:

```sh
make debug      # cargo build, then append the C_STRUCT_UNSTABLE metadata footer
make release    # same, with LTO
make sql        # run test/sql/bgpkit.sql through the CLI
make check      # cargo fmt --check and clippy -D warnings
make test       # cargo test plus both e2e scripts against the debug extension
```

`scripts/e2e.sh` is the gate that matters for the reader: it loads the absolute path of
the built extension into DuckDB v2.0.1, compares `count(*) FROM
bgpkit_read_mrt(fixture)` with the count `bgpkit-parser` itself yields for the same
file, and checks the column types and list semantics.

`scripts/e2e-search.sh` is the gate for the two new functions, and it is fully offline:
`scripts/mock_broker.py` serves the file listing in pages and serves the fixture those
rows point at, both from `127.0.0.1`. It asserts the listing and its pagination, an
exact prefix count against SQL over `bgpkit_read_mrt`, the `include_sub` and
`include_super` differences (expected counts computed in Python from the fixture's own
prefix set), `origin_asn`, `peer_asn`, `elem_type`, the element-level window, the
`max_files` pre-flight error, and that `threads := 1` and `threads := 8` return the same
sorted set of `(prefix, peer_asn, timestamp)`. `make test-release` runs it too.

## Why an extension instead of a pre-processing step

`bgpkit_read_mrt` parses MRT in process, so MRT files become queryable without an
intermediate Parquet conversion step, and `COPY (SELECT ...) TO '...parquet'` turns
any filtered slice into a Parquet artifact in one statement. `bgpkit_search` removes
the manual step in front of that: it finds the files for a window, downloads them in
parallel and filters while parsing, so a one-line SQL query replaces a download loop.

## Naming

The extension name is not a namespace. In DuckDB 2.0.1 every function an extension
registers lands in the `main` schema: `duckdb_v2_extension_register_table_function`
delegates to `ExtensionLoader::RegisterFunction`, and `loader_info.extension_schema`
defaults to `main`. Registration uses `OnCreateConflict::ALTER_ON_CONFLICT`, so a
collision on the same name does not raise an error. The later registration wins.

Silent override is the failure mode this project designs against. Therefore:

- Every function is prefixed `bgpkit_`: `bgpkit_read_mrt`, `bgpkit_mrt_files`,
  `bgpkit_search`. Settings are prefixed the same way.
- No scalar AS-path helpers. `as_path` is returned as `BIGINT[]`, so `len()`,
  list indexing, and `list_contains()` from core DuckDB cover what other extensions
  provide as string functions. This keeps the name surface disjoint from the
  `bgp` community extension, which owns `bgp_path_length` and friends.
- No aliases and no `CREATE MACRO` forwarding. An alias adds a second name to
  collide on, and if it is overridden the error message points at the wrong
  implementation.
- If DuckDB exposes dedicated extension schemas through the C API, functions can
  move to `bgpkit.*` and the current names stay as compatibility aliases. The C++
  loader has `UseDedicatedSchemaForExtension`; the v2 C API does not expose it yet.

## Release and trust

- Extension binaries are built per DuckDB version and platform and published to R2
  at `ext.bgpkit.com`.
- The trust root, `.well-known/duckdb-extension-repo.json`, is served from
  `bgpkit.com`, a different host from the binaries. Compromise of either side
  produces a fingerprint mismatch.
- The signing key fingerprint is published in this README and on `bgpkit.com`, not
  only by the host that serves the repository.
- Tags are `vX.Y.Z` in this repository. They are unrelated to `bgpkit-parser` tags.

## Related

- [bgpkit-parser](https://github.com/bgpkit/bgpkit-parser): MRT/BGP/BMP parsing library
- [monocle](https://github.com/bgpkit/monocle): CLI built on the same parser
- `bgp` community extension: AS-path string helpers, a different scope

## License

MIT
