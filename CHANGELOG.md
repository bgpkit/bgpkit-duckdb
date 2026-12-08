# Changelog

## 0.1.4 - 2026-12-08

### Added

- `bgpkit_now()`: the current UTC instant as a zone-less `TIMESTAMP`, the type `since`
  and `until` take. A relative window no longer needs `now() AT TIME ZONE 'UTC'`:
  `since := bgpkit_now() - INTERVAL 1 HOUR, until := bgpkit_now()`. The one-hour default
  still means most queries need no time arguments at all.

## 0.1.3 - 2026-12-08

### Added

- `proxy` argument on `bgpkit_search` and `bgpkit_read_mrt`: a path-preserving proxy such
  as `https://m.bgpkit.com` fetches `https://origin/path` as `<proxy>/origin/path`. On a
  host with a slow direct path to RIPE the same 4 MB file took 3.0 s direct and 0.32 s
  through the proxy.

## 0.1.2 - 2026-12-08

### Added

- Downloaded MRT files are cached under `$BGPKIT_DUCKDB_CACHE`, else
  `$XDG_CACHE_HOME/bgpkit-duckdb`, else `~/.cache/bgpkit-duckdb`, and reused by later
  queries. A repeated one-hour search over ten files dropped from 7.8 s to 2.4 s here.
- The extension downloads files itself with a bounded client: 10 s to connect, 30 s for a
  response, one attempt. A stalled connection now fails with an error naming the URL
  instead of hanging the query. `BGPKIT_DUCKDB_CACHE=` (empty) disables the cache.

## 0.1.1 - 2026-12-08

### Fixed

- A catalogue page that carries a null `file_id`, which RouteViews RIB rows do before they
  are indexed, failed the whole listing. That broke `bgpkit_search` and `bgpkit_mrt_files`
  for every RIB window. Null ids now surface as SQL NULL.

## 0.1.0 - 2026-12-08

### Added

- `bgpkit_version()`: extension and bundled parser versions.
- `bgpkit_read_mrt(path)`: one row per BGP element from a local or remote MRT file.
- `bgpkit_mrt_files(...)`: the BGPKIT file catalogue as a table, paged from `/v4/mrt/files`.
- `bgpkit_search(...)`: filtered elements from a window of MRT files, parsed in parallel
  across files; `max_files` is a pre-flight guard, not a truncation.

### Notes

- Extension binaries are signed and version locked to the DuckDB that loads them.
  Release tooling lives in `scripts/sign-extension.sh`.
