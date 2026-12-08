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

-- The API-backed surfaces. DESCRIBE binds without a request; a real query goes to
-- api.bgpkit.com (or to scripts/mock_broker.py, which is what the e2e test uses).
SELECT column_name, column_type FROM (DESCRIBE SELECT * FROM bgpkit_mrt_files());

SELECT column_name, column_type
FROM (DESCRIBE SELECT * FROM bgpkit_search(prefix := '203.0.113.0/24'));

-- Against the live API, one hour of rrc00 updates:
-- SELECT file_id, collector, ts_start, url FROM bgpkit_mrt_files(
--     collector := 'rrc00', project := 'ripe-ris', data_type := 'updates',
--     since := '2026-12-08 15:00:00', until := '2026-12-08 16:00:00');
-- SELECT count(*) FROM bgpkit_search(prefix := '105.208.0.0/12', collector := 'rrc00',
--     since := '2026-12-08 15:00:00', until := '2026-12-08 16:00:00');
