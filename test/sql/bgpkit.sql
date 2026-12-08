-- SQL surface of the bgpkit extension, run from the repository root:
--
--   .tools/duckdb -no-agent -unsigned -f test/sql/bgpkit.sql
--
-- The Makefile target `make sql` does exactly that. Every statement here is
-- also asserted in scripts/e2e.sh, which is what CI gates on.

LOAD 'build/debug/bgpkit.duckdb_extension';

SELECT bgpkit_version();

SELECT column_name, column_type
FROM (DESCRIBE SELECT * FROM bgpkit_read_mrt('tests/fixtures/bview.slice.gz'));

SELECT count(*) AS elements FROM bgpkit_read_mrt('tests/fixtures/bview.slice.gz');

SELECT timestamp, elem_type, prefix, peer_ip, peer_asn, as_path
FROM bgpkit_read_mrt('tests/fixtures/bview.slice.gz')
LIMIT 5;

-- as_path is a list, so core list functions apply: no scalar AS-path helpers.
SELECT peer_asn, len(as_path) AS path_len, as_path
FROM bgpkit_read_mrt('tests/fixtures/bview.slice.gz')
WHERE elem_type = 'A' AND len(as_path) >= 4
LIMIT 5;
