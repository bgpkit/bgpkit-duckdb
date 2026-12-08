# Changelog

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
