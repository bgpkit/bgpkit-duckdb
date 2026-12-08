# bgpkit-duckdb

A DuckDB extension that reads MRT data (RIB dumps and BGP updates) directly in SQL,
built on [bgpkit-parser](https://github.com/bgpkit/bgpkit-parser).

Status: pre-alpha. The repository is scaffolded, the table function is not implemented yet.

## Planned usage

Requires DuckDB 2.0.1 or later.

```sql
CREATE EXTENSION REPOSITORY bgpkit.com;
INSTALL bgpkit FROM bgpkit.com;
LOAD bgpkit;

SELECT prefix, peer_asn, as_path
FROM bgpkit_read_mrt('rib.20261201.0000.bz2')
LIMIT 5;
```

Until the first release, build locally:

```sh
make debug
duckdb -unsigned -c "LOAD 'build/debug/bgpkit.duckdb_extension'; SELECT * FROM bgpkit_read_mrt('...');"
```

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
- No scalar AS-path helpers. `as_path` is returned as `VARCHAR[]`, so `len()`,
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
