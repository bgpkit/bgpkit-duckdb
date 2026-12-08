#!/usr/bin/env bash
#
# End-to-end gate for the bgpkit DuckDB extension.
#
#   scripts/e2e.sh [debug|release]
#
# Asserts, against a real DuckDB 2.0.1 process:
#   1. LOAD of the absolute path to bgpkit.duckdb_extension succeeds;
#   2. bgpkit_version() returns the documented shape;
#   3. bgpkit_read_mrt's row count equals bgpkit-parser's own element count
#      on the same file (the whole point: the extension must not lose rows);
#   4. the declared columns and DuckDB types are the documented ones;
#   5. as_path behaves as a DuckDB list: len() and [1] work on it.
#
# Nothing here is a proxy for the real thing: every check runs the CLI.

set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
profile=${1:-debug}
case "$profile" in
    debug | release) ;;
    *)
        echo "usage: $0 [debug|release]" >&2
        exit 2
        ;;
esac

duckdb="$root/.tools/duckdb"
extension="$root/build/$profile/bgpkit.duckdb_extension"
fixture="$root/tests/fixtures/bview.slice.gz"
elements=17331

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}
pass() {
    printf 'ok: %s\n' "$*"
}

[[ -x "$duckdb" ]] || fail "no DuckDB CLI at $duckdb (see README, Build)"
[[ -f "$extension" ]] || fail "no $extension; run make $profile first"

query() {
    "$duckdb" -no-agent -unsigned -noheader -list -c "LOAD '$extension'; $1"
}

version=$(query "SELECT bgpkit_version();")
[[ "$version" == bgpkit\ [0-9]* ]] || fail "unexpected version string: $version"
pass "LOAD of absolute path + bgpkit_version() = $version"

# The reference count comes from bgpkit-parser itself, not from a stored expectation.
if [[ "$profile" == release ]]; then
    cargo build -q --release --manifest-path "$root/Cargo.toml" \
        -p bgpkit-duckdb-core --example count_elems
    parser_count=$("$root/target/release/examples/count_elems" "$fixture")
else
    cargo build -q --manifest-path "$root/Cargo.toml" \
        -p bgpkit-duckdb-core --example count_elems
    parser_count=$("$root/target/debug/examples/count_elems" "$fixture")
fi
actual=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture');")
[[ "$actual" == "$parser_count" ]] ||
    fail "bgpkit_read_mrt returned $actual rows, bgpkit-parser yielded $parser_count elements"
[[ "$actual" == "$elements" ]] ||
    fail "fixture now yields $actual elements, expected $elements; update the fixture pin"
pass "bgpkit_read_mrt count $actual == bgpkit-parser count $parser_count == pinned $elements"

read -r -d '' expected_columns <<'EOF' || true
timestamp DOUBLE
elem_type VARCHAR
prefix VARCHAR
peer_ip VARCHAR
peer_asn BIGINT
peer_bgp_id VARCHAR
next_hop VARCHAR
as_path BIGINT[]
origin_asns BIGINT[]
origin VARCHAR
local_pref BIGINT
med BIGINT
communities VARCHAR[]
EOF
columns=$(query "SELECT column_name || ' ' || column_type
    FROM (DESCRIBE SELECT * FROM bgpkit_read_mrt('$fixture'));")
[[ "$columns" == "$expected_columns" ]] || fail "columns changed:
$columns"
pass "13 columns with the documented DuckDB types"

# as_path is a list of ASNs, not a string: core list functions must apply.
empty_paths=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture') WHERE len(as_path) = 0;")
[[ "$empty_paths" == "0" ]] || fail "$empty_paths rows have an empty as_path"
pass "len(as_path) is nonzero on every RIB row"

# 9 of the 17331 rows come from route-server peers whose path does not begin
# with their own ASN; the other 17322 do. This pins list ordering, not policy.
first_as=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture') WHERE as_path[1] = peer_asn;")
[[ "$first_as" == "17322" ]] || fail "as_path[1] = peer_asn on $first_as rows, expected 17322"
pass "as_path[1] = peer_asn on 17322 rows (9 route-server rows differ)"

announcements=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture') WHERE elem_type = 'A';")
[[ "$announcements" == "$elements" ]] || fail "$announcements announcements, expected $elements"
pass "elem_type is 'A' on every RIB row ($announcements rows)"

# Each scan owns its parser: two scans of the same file in one query must not share state.
double=$(query "SELECT (SELECT count(*) FROM bgpkit_read_mrt('$fixture'))
    + (SELECT count(*) FROM bgpkit_read_mrt('$fixture'));")
[[ "$double" == "$((elements * 2))" ]] || fail "two scans returned $double rows, expected $((elements * 2))"
pass "two scans in one query stay independent ($double rows)"

if query "SELECT count(*) FROM bgpkit_read_mrt('/nonexistent/file.gz');" >/dev/null 2>&1; then
    fail "a missing file returned rows instead of an error"
fi
pass "a missing file is an error, not zero rows"

printf 'all checks passed against %s\n' "$extension"
