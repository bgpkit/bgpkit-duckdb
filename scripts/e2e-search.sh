#!/usr/bin/env bash
#
# End-to-end gate for bgpkit_mrt_files and bgpkit_search, fully offline.
#
#   scripts/e2e-search.sh [debug|release]
#
# A stdlib HTTP server (scripts/mock_broker.py) stands in for api.bgpkit.com: it
# serves the file listing in pages and serves the MRT fixture those rows point
# at. Nothing here reaches the network.
#
# Asserts:
#   1. the listing exposes every row across two pages, with the documented types;
#   2. the listing really paginated (the broker logged page=1 and page=2);
#   3. collector/project/data_type reach the API;
#   4. an exact prefix search equals the same predicate over bgpkit_read_mrt,
#      times the number of files the scan should have read;
#   5. include_sub and include_super widen the match, computed independently in
#      Python from the fixture's own prefix set;
#   6. origin_asn, peer_asn and elem_type narrow it, again against SQL over
#      bgpkit_read_mrt;
#   7. the time window filters elements, not just files;
#   8. max_files fails before any MRT file is fetched and names total, window
#      and max_files;
#   9. threads=1 and threads=8 return the same multiset of
#      (prefix, peer_asn, timestamp);
#  10. two scans in one query stay independent.
#
# Every expected value comes from a second implementation: SQL over
# bgpkit_read_mrt, or Python's ipaddress module over the fixture's prefixes.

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
broker="$root/scripts/mock_broker.py"
# Pinned by scripts/e2e.sh as well; a new fixture means new expectations here.
elements=17331
fixture_path="/fixture/bview.slice.gz"

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}
pass() {
    printf 'ok: %s\n' "$*"
}

[[ -x "$duckdb" ]] || fail "no DuckDB CLI at $duckdb (see README, Build)"
[[ -f "$extension" ]] || fail "no $extension; run make $profile first"
[[ -f "$fixture" ]] || fail "no fixture at $fixture"

tmp=$(mktemp -d)
# Keep downloads inside the test's temp dir: URLs carry the mock server's random
# port, so a shared cache would grow by one fixture per run.
export BGPKIT_DUCKDB_CACHE="$tmp/cache"
broker_pid=""
cleanup() {
    if [[ -n "$broker_pid" ]]; then
        kill "$broker_pid" 2>/dev/null || true
        wait "$broker_pid" 2>/dev/null || true
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT

python3 "$broker" --fixture "$fixture" --port 0 --port-file "$tmp/port" \
    --log "$tmp/requests.log" --fixture-delay-ms 150 >"$tmp/broker.log" 2>&1 &
broker_pid=$!

for _ in $(seq 1 200); do
    [[ -s "$tmp/port" ]] && break
    sleep 0.05
done
[[ -s "$tmp/port" ]] || {
    cat "$tmp/broker.log" >&2
    fail "the mock broker did not start"
}
port=$(head -n1 "$tmp/port")
api="http://127.0.0.1:$port"
pass "mock broker on $api"

query() {
    "$duckdb" -no-agent -unsigned -noheader -list -c "LOAD '$extension'; $1"
}

fixture_requests() {
    awk -v path="$fixture_path" 'index($0, path) { count += 1 } END { print count + 0 }' \
        "$tmp/requests.log"
}

listing_requests() {
    awk 'index($0, "/v4/mrt/files") { count += 1 } END { print count + 0 }' \
        "$tmp/requests.log"
}

# ---------------------------------------------------------------- the listing

read -r listed ids collectors types <<<"$(
    query "SELECT count(*) || ' ' || count(DISTINCT file_id) || ' ' || count(DISTINCT collector)
        || ' ' || count(DISTINCT data_type) FROM bgpkit_mrt_files(api_url := '$api');"
)"
[[ "$listed" == "4" ]] || fail "bgpkit_mrt_files returned $listed rows, expected 4 (two pages of two)"
[[ "$ids" == "4" ]] || fail "only $ids distinct file_id values, expected 4"
[[ "$collectors" == "2" ]] || fail "$collectors distinct collectors, expected 2"
[[ "$types" == "2" ]] || fail "$types distinct data types, expected 2"
pass "listing returned 4 rows across 2 pages ($collectors collectors, $types data types)"

grep -q '^/v4/mrt/files?.*page=1' "$tmp/requests.log" ||
    fail "the listing never asked for page 1"
grep -q '^/v4/mrt/files?.*page=2' "$tmp/requests.log" ||
    fail "the listing never asked for page 2; it trusted its own page size, not the server's"
pass "pagination followed the page_size the server reported (page=1 and page=2 were requested)"

expected_rows=$(cat <<'EOF'
file_id BIGINT
collector VARCHAR
project VARCHAR
data_type VARCHAR
ts_start TIMESTAMP
ts_end TIMESTAMP
first_seen TIMESTAMP
url VARCHAR
rough_size BIGINT
exact_size BIGINT
EOF
)
rows=$(query "SELECT column_name || ' ' || column_type
    FROM (DESCRIBE SELECT * FROM bgpkit_mrt_files(api_url := '$api'));")
[[ "$rows" == "$expected_rows" ]] || fail "bgpkit_mrt_files columns changed:
$rows"
pass "bgpkit_mrt_files has the 10 documented columns and types"

read -r timestamps <<<"$(
    query "SELECT CAST(min(ts_start) AS VARCHAR) || ' ' || CAST(max(ts_end) AS VARCHAR)
        FROM bgpkit_mrt_files(api_url := '$api');"
)"
[[ "$timestamps" == "2026-05-12 00:00:00 2026-05-12 00:15:00" ]] ||
    fail "timestamps did not round-trip: $timestamps"
pass "ts_start/ts_end parse as zone-less UTC TIMESTAMPs ($timestamps)"

[[ "$(query "SELECT count(*) FROM bgpkit_mrt_files(collector := 'rrc01', api_url := '$api');")" == "1" ]] ||
    fail "collector := 'rrc01' did not narrow the listing to its one RIB row"
[[ "$(query "SELECT count(*) FROM bgpkit_mrt_files(data_type := 'rib', api_url := '$api');")" == "1" ]] ||
    fail "data_type := 'rib' did not narrow the listing"
[[ "$(query "SELECT count(*) FROM bgpkit_mrt_files(project := 'nope', api_url := '$api');")" == "0" ]] ||
    fail "an unknown project returned rows"
pass "collector, project and data_type are forwarded to the API"

# ------------------------------------------------------------- the search scan

expected_search_columns=$(cat <<'EOF'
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
collector VARCHAR
file_url VARCHAR
EOF
)
search_columns=$(query "SELECT column_name || ' ' || column_type
    FROM (DESCRIBE SELECT * FROM bgpkit_search(prefix := '203.0.113.0/24', api_url := '$api'));")
[[ "$search_columns" == "$expected_search_columns" ]] || fail "bgpkit_search columns changed:
$search_columns"
pass "bgpkit_search has 15 columns: the 13 element columns plus collector and file_url"

window="since := '2000-01-01 00:00:00', until := '2100-01-01 00:00:00'"
common="collector := 'rrc00', $window, api_url := '$api'"
files=3

# The most common prefix in the fixture, chosen by SQL, not by hand.
top=$(query "SELECT prefix FROM bgpkit_read_mrt('$fixture')
    GROUP BY prefix ORDER BY count(*) DESC, prefix LIMIT 1;")
[[ -n "$top" ]] || fail "could not pick a prefix from the fixture"
exact_one=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture') WHERE prefix = '$top';")
[[ "$exact_one" -gt 0 ]] || fail "the chosen prefix $top has no rows in the fixture"

exact=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', $common);")
[[ "$exact" == "$((exact_one * files))" ]] ||
    fail "exact search for $top returned $exact, expected $((exact_one * files)) ($exact_one x $files files)"
pass "exact prefix search: $exact rows = $exact_one in one file x $files files"

read -r distinct_urls distinct_collectors <<<"$(
    query "SELECT count(DISTINCT file_url) || ' ' || count(DISTINCT collector)
        FROM bgpkit_search(prefix := '$top', $common);"
)"
[[ "$distinct_urls" == "$files" ]] || fail "the scan read $distinct_urls distinct file URLs, expected $files"
[[ "$distinct_collectors" == "1" ]] || fail "the scan reported $distinct_collectors collectors, expected 1"
pass "collector and file_url describe the file each row came from ($distinct_urls distinct URLs)"

# ------------------------------------------- include_sub / include_super

query "SELECT prefix || ' ' || count(*) FROM bgpkit_read_mrt('$fixture')
    GROUP BY prefix ORDER BY count(*) DESC, prefix;" >"$tmp/prefixes.txt"

read -r sub_prefix sub_expected sub_exact super_prefix super_expected super_exact <<<"$(
    python3 - "$tmp/prefixes.txt" <<'PY'
import ipaddress
import sys

rows = []
with open(sys.argv[1], encoding="utf-8") as handle:
    for line in handle:
        prefix, count = line.split()
        rows.append((ipaddress.ip_network(prefix, strict=False), int(count)))

sub = None
for net, count in rows:
    inside = [
        (other, other_count)
        for other, other_count in rows
        if other.version == net.version and other != net and net.supernet_of(other)
    ]
    if len(inside) < 2:
        continue
    expected = count + sum(other_count for _, other_count in inside)
    candidate = (expected, len(inside), net, count)
    if sub is None or candidate > sub:
        sub = candidate

super_ = None
for net, count in rows:
    covering = [
        (other, other_count)
        for other, other_count in rows
        if other.version == net.version and other != net and other.supernet_of(net)
    ]
    if not covering:
        continue
    expected = count + sum(other_count for _, other_count in covering)
    candidate = (expected, len(covering), net, count)
    if super_ is None or candidate > super_:
        super_ = candidate

if sub is None or super_ is None:
    sys.exit("the fixture has no nested prefixes to test include_sub/include_super")
print(sub[2], sub[0], sub[3], super_[2], super_[0], super_[3])
PY
)"
[[ -n "${sub_prefix:-}" ]] || fail "no include_sub candidate in the fixture"

sub=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$sub_prefix', include_sub := true, $common);")
[[ "$sub" == "$((sub_expected * files))" ]] ||
    fail "include_sub for $sub_prefix returned $sub, expected $((sub_expected * files))"
[[ "$sub" -gt "$((sub_exact * files))" ]] ||
    fail "include_sub for $sub_prefix did not add rows ($sub vs exact $((sub_exact * files)))"
pass "include_sub: $sub_prefix adds more specifics ($((sub_exact * files)) exact, $sub with sub-prefixes)"

super=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$super_prefix', include_super := true, $common);")
[[ "$super" == "$((super_expected * files))" ]] ||
    fail "include_super for $super_prefix returned $super, expected $((super_expected * files))"
[[ "$super" -gt "$((super_exact * files))" ]] ||
    fail "include_super for $super_prefix did not add rows ($super vs exact $((super_exact * files)))"
pass "include_super: $super_prefix adds covering prefixes ($((super_exact * files)) exact, $super with super-prefixes)"

# Both flags together must not lose rows against include_super alone.
both=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$super_prefix', include_super := true,
    include_sub := true, $common);")
[[ "$both" -ge "$super" ]] || fail "include_super + include_sub returned $both, less than include_super alone ($super)"
pass "include_super and include_sub combine without losing rows ($both rows)"

# ------------------------------------------------- origin_asn and peer_asn

origin=$(query "SELECT origin_asns[1] FROM bgpkit_read_mrt('$fixture')
    WHERE prefix = '$top' AND origin_asns IS NOT NULL LIMIT 1;")
[[ -n "$origin" ]] || fail "no origin ASN on $top in the fixture"
origin_one=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture')
    WHERE prefix = '$top' AND list_contains(origin_asns, $origin);")
origin_rows=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', origin_asn := $origin, $common);")
[[ "$origin_rows" == "$((origin_one * files))" ]] ||
    fail "origin_asn := $origin returned $origin_rows, expected $((origin_one * files))"
pass "origin_asn: $origin keeps $origin_rows rows (list membership, not the first element)"

absent=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', origin_asn := 4294967295, $common);")
[[ "$absent" == "0" ]] || fail "an impossible origin ASN returned $absent rows"
pass "an origin ASN nobody announces returns 0 rows"

peer=$(query "SELECT peer_asn FROM bgpkit_read_mrt('$fixture')
    WHERE prefix = '$top' ORDER BY peer_asn LIMIT 1;")
peer_one=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture')
    WHERE prefix = '$top' AND peer_asn = $peer;")
peer_rows=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', peer_asn := $peer, $common);")
[[ "$peer_rows" == "$((peer_one * files))" ]] ||
    fail "peer_asn := $peer returned $peer_rows, expected $((peer_one * files))"
[[ "$peer_rows" -lt "$exact" ]] || fail "peer_asn := $peer did not narrow the result"
pass "peer_asn: $peer keeps $peer_rows of $exact rows"

# --------------------------------------------------------------- elem_type

announces=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', elem_type := 'A', $common);")
[[ "$announces" == "$exact" ]] || fail "elem_type := 'A' returned $announces, expected $exact"
withdrawals=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', elem_type := 'W', $common);")
[[ "$withdrawals" == "0" ]] || fail "elem_type := 'W' returned $withdrawals rows from a RIB slice"
if query "SELECT count(*) FROM bgpkit_search(prefix := '$top', elem_type := 'X', $common);" >/dev/null 2>&1; then
    fail "elem_type := 'X' was accepted"
fi
pass "elem_type 'A' keeps every row, 'W' keeps none in a RIB, 'X' is rejected"

# ------------------------------------------------------- the element window

read -r lo hi <<<"$(
    query "SELECT CAST(epoch(to_timestamp(min(timestamp))) AS BIGINT) || ' '
        || CAST(epoch(to_timestamp(min(timestamp))) + 1800 AS BIGINT)
        FROM bgpkit_read_mrt('$fixture');"
)"
# The extension reads TIMESTAMP arguments as zone-less UTC, so the literals
# are produced in UTC rather than in the CLI's session timezone.
lo_text=$(query "SELECT strftime(to_timestamp($lo) AT TIME ZONE 'UTC', '%Y-%m-%d %H:%M:%S');")
hi_text=$(query "SELECT strftime(to_timestamp($hi) AT TIME ZONE 'UTC', '%Y-%m-%d %H:%M:%S');")
window_one=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture')
    WHERE timestamp >= $lo AND timestamp <= $hi;")
window_rows=$(query "SELECT count(*) FROM bgpkit_search(collector := 'rrc00',
    since := '$lo_text', until := '$hi_text', api_url := '$api');")
[[ "$window_rows" == "$((window_one * files))" ]] ||
    fail "the element window returned $window_rows, expected $((window_one * files)) of $((elements * files))"
[[ "$window_rows" -lt "$((elements * files))" ]] ||
    fail "the 30 minute window kept every element; it cannot be testing a cut"
pass "the window trims elements inside a file ($window_rows of $((elements * files)) rows)"

# ------------------------------------------------------------- the filters together

combined_one=$(query "SELECT count(*) FROM bgpkit_read_mrt('$fixture')
    WHERE prefix = '$top' AND peer_asn = $peer AND list_contains(origin_asns, $origin);")
combined=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', peer_asn := $peer,
    origin_asn := $origin, elem_type := 'A', $common);")
[[ "$combined" == "$((combined_one * files))" ]] ||
    fail "combined filters returned $combined, expected $((combined_one * files))"
pass "prefix + peer_asn + origin_asn + elem_type combine ($combined rows)"

# ------------------------------------------------------------- max_files guard

before=$(fixture_requests)
listings_before=$(listing_requests)
if error_output=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top', collector := 'rrc00',
    $window, max_files := 1, api_url := '$api');" 2>&1); then
    fail "max_files := 1 did not stop the scan"
fi
after=$(fixture_requests)
listings_after=$(listing_requests)
[[ "$before" == "$after" ]] ||
    fail "the max_files check downloaded $((after - before)) MRT files before failing"
# The refusal must be decided from page 1: paginating the listing first would
# hit the API once per 1000 files for a window that cannot run.
[[ $((listings_after - listings_before)) -le 1 ]] ||
    fail "the max_files check made $((listings_after - listings_before)) listing requests; one page is enough"
grep -q 'total 3' <<<"$error_output" || fail "the max_files error does not name the total:
$error_output"
grep -q 'max_files 1' <<<"$error_output" || fail "the max_files error does not name max_files:
$error_output"
grep -q '2000-01-01T00:00:00Z to 2100-01-01T00:00:00Z' <<<"$error_output" ||
    fail "the max_files error does not name the window:
$error_output"
pass "max_files is a pre-flight guard: it fails before any download, naming total, window and limit"

# ------------------------------------------------------------ thread invariance

hash_query="SELECT md5(string_agg(prefix || '|' || CAST(peer_asn AS VARCHAR) || '|'
    || CAST(timestamp AS VARCHAR), ',' ORDER BY prefix, peer_asn, timestamp))
    FROM bgpkit_search(prefix := '$sub_prefix', include_sub := true, %s)"

one=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$sub_prefix', include_sub := true,
    threads := 1, $common);")
eight=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$sub_prefix', include_sub := true,
    threads := 8, $common);")
[[ "$one" == "$eight" ]] || fail "threads=1 returned $one rows, threads=8 returned $eight"
[[ "$one" == "$((sub_expected * files))" ]] ||
    fail "the parallel scan returned $one rows, expected $((sub_expected * files))"

hash_one=$(query "$(printf "$hash_query" "threads := 1, $common")")
hash_eight=$(query "$(printf "$hash_query" "threads := 8, $common")")
[[ "$hash_one" == "$hash_eight" ]] ||
    fail "threads=1 and threads=8 disagree on the sorted row set ($hash_one vs $hash_eight)"
[[ -n "$hash_one" ]] || fail "the row hash is empty"
pass "threads=1 and threads=8 agree on count ($one) and on the sorted (prefix, peer_asn, timestamp) set"

double=$(query "SELECT (SELECT count(*) FROM bgpkit_search(prefix := '$top', $common))
    + (SELECT count(*) FROM bgpkit_search(prefix := '$top', threads := 1, $common));")
[[ "$double" == "$((exact * 2))" ]] || fail "two scans in one query returned $double rows, expected $((exact * 2))"
pass "two scans in one query stay independent ($double rows)"

# --------------------------------------------------------------- error mapping

if output=$(query "SELECT count(*) FROM bgpkit_search(prefix := '$top',
    api_url := 'http://127.0.0.1:1');" 2>&1); then
    fail "an unreachable api_url returned rows"
fi
grep -q 'http://127.0.0.1:1/v4/mrt/files' <<<"$output" ||
    fail "the HTTP error does not name the URL it failed on:
$output"
pass "an unreachable API is an error that names the URL"

printf 'all search checks passed against %s\n' "$extension"
