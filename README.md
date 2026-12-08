# bgpkit-duckdb

A DuckDB extension that reads MRT data (RIB dumps and BGP updates) directly in SQL,
built on [bgpkit-parser](https://github.com/bgpkit/bgpkit-parser).

Status: pre-alpha, working locally. Two functions, `bgpkit_version()` and
`bgpkit_read_mrt(path)`, verified against DuckDB v2.0.1 on linux_amd64. No release is
published yet, so `INSTALL bgpkit` does not work: build from source.

## SQL surface

```sql
LOAD '/absolute/path/to/bgpkit.duckdb_extension';

SELECT bgpkit_version();
-- bgpkit 0.1.0 (bgpkit-parser 0.25.0)

SELECT prefix, peer_asn, as_path
FROM bgpkit_read_mrt('tests/fixtures/bview.slice.gz')
LIMIT 5;
```

`bgpkit_read_mrt(path)` streams one row per BGP element. `path` is passed to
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
make test       # cargo test plus scripts/e2e.sh against the debug extension
```

`scripts/e2e.sh` is the gate that matters: it loads the absolute path of the built
extension into DuckDB v2.0.1, compares `count(*) FROM bgpkit_read_mrt(fixture)` with the
count `bgpkit-parser` itself yields for the same file, and checks the column types and
list semantics.

## Why an extension instead of a pre-processing step

`bgpkit_read_mrt` parses MRT in process, so MRT files become queryable without an
intermediate Parquet conversion step, and `COPY (SELECT ...) TO '...parquet'` turns
any filtered slice into a Parquet artifact in one statement.

## Naming

The extension name is not a namespace. In DuckDB 2.0.1 every function an extension
registers lands in the `main` schema: `duckdb_v2_extension_register_table_function`
delegates to `ExtensionLoader::RegisterFunction`, and `loader_info.extension_schema`
defaults to `main`. Registration uses `OnCreateConflict::ALTER_ON_CONFLICT`, so a
collision on the same name does not raise an error. The later registration wins.

Silent override is the failure mode this project designs against. Therefore:

- Every function is prefixed `bgpkit_`: `bgpkit_read_mrt`, `bgpkit_...`. Settings are
  prefixed the same way.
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
