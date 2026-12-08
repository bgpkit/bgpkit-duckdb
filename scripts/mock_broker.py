#!/usr/bin/env python3
"""A stand-in for the BGPKIT API, for offline tests.

Serves the two routes `bgpkit_mrt_files` and `bgpkit_search` use:

  GET /v4/mrt/files
      The file listing. Four rows across two pages: the page size is capped at
      2 on purpose, so a client that paginates by the page size it *asked for*
      (1000) instead of the one the response reports loses half the listing.
      Rows are filtered by `collector`, `project` and `data_type`; `since` and
      `until` are accepted and ignored, because the rows describe fixed files.

  GET /fixture/bview.slice.gz
      The MRT fixture, byte for byte. Every listing row points here, so a scan
      parses a real MRT file without touching the network.

Nothing here reads the network or the clock: the same request produces the same
bytes on every run.

Usage:
    scripts/mock_broker.py --fixture tests/fixtures/bview.slice.gz \
        --port 0 --port-file /tmp/port --log /tmp/requests.log
"""

import argparse
import json
import os
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

# Every listing row points at this path on this same server.
FIXTURE_PATH = "/fixture/bview.slice.gz"

# The server caps a page at two rows: enough to need two requests for four
# rows, small enough to keep the test independent of how many fixture rows
# exist.
PAGE_SIZE_CAP = 2

# The listing, in the order the API returns it (newest first).
LISTING = [
    {
        "file_id": 1001,
        "collector": "rrc00",
        "project": "ripe-ris",
        "data_type": "updates",
        "ts_start": "2026-05-12T00:00:00",
        "ts_end": "2026-05-12T00:05:00",
        "first_seen": "2026-05-12T00:06:32",
        "rough_size": 4194304,
        "exact_size": 4361942,
    },
    {
        "file_id": 1002,
        "collector": "rrc00",
        "project": "ripe-ris",
        "data_type": "updates",
        "ts_start": "2026-05-12T00:05:00",
        "ts_end": "2026-05-12T00:10:00",
        "first_seen": "2026-05-12T00:11:40",
        "rough_size": 4194304,
        "exact_size": 4081895,
    },
    {
        "file_id": 1003,
        "collector": "rrc00",
        "project": "ripe-ris",
        "data_type": "updates",
        "ts_start": "2026-05-12T00:10:00",
        "ts_end": "2026-05-12T00:15:00",
        "first_seen": "2026-05-12T00:16:20",
        "rough_size": 4194304,
        "exact_size": 4100331,
    },
    {
        "file_id": 1004,
        "collector": "rrc01",
        "project": "ripe-ris",
        "data_type": "rib",
        "ts_start": "2026-05-12T00:00:00",
        "ts_end": "2026-05-12T00:15:00",
        "first_seen": "2026-05-12T00:20:04",
        "rough_size": 83886848,
        "exact_size": 84219213,
    },
]


class BrokerServer(ThreadingHTTPServer):
    """Carries the fixture and request log alongside the socket."""

    fixture_bytes: bytes
    fixture_delay_ms: int
    fixture_url: str
    log_path: str | None

    def __init__(self, address, handler):
        super().__init__(address, handler)
        self.log_lock = threading.Lock()


class Broker(BaseHTTPRequestHandler):
    server_version = "mock-broker/1"

    def log_message(self, format, *args):  # noqa: A002 - stdlib signature
        """Keep the test output to the assertions, not one line per request."""

    def do_GET(self):  # noqa: N802 - stdlib signature
        request = urlparse(self.path)
        self._log(request)
        if request.path == "/v4/mrt/files":
            self._listing(request)
        elif request.path == FIXTURE_PATH:
            self._fixture()
        else:
            self._send(404, b"not found\n", "text/plain")

    def _log(self, request):
        log_path = self.server.log_path
        if not log_path:
            return
        with self.server.log_lock:
            with open(log_path, "a", encoding="utf-8") as log:
                log.write(self.path + "\n")

    def _listing(self, request):
        query = parse_qs(request.query)
        rows = [
            row
            for row in LISTING
            if all(
                not query.get(key) or row[key] == query[key][0]
                for key in ("collector", "project", "data_type")
            )
        ]
        try:
            page = max(1, int(query.get("page", ["1"])[0]))
            asked = max(0, int(query.get("page_size", ["1000"])[0]))
        except ValueError:
            self._send(400, b'{"error":"page and page_size must be integers"}\n', "application/json")
            return

        page_size = min(asked, PAGE_SIZE_CAP) if asked else 0
        if page_size == 0:
            self._send(400, b'{"error":"page_size must be positive"}\n', "application/json")
            return
        start = (page - 1) * page_size
        window = rows[start : start + page_size]
        body = {
            "total": len(rows),
            "count": len(window),
            "page": page,
            "page_size": page_size,
            "error": None,
            # Each row gets its own URL, all served by the fixture handler, so
            # a scan's file_url column identifies which file a row came from.
            "data": [
                dict(row, url=f"{self.server.fixture_url}?file_id={row['file_id']}")
                for row in window
            ],
        }
        self._send(200, json.dumps(body).encode(), "application/json")

    def _fixture(self):
        if self.server.fixture_delay_ms:
            time.sleep(self.server.fixture_delay_ms / 1000.0)
        self._send(200, self.server.fixture_bytes, "application/gzip")

    def _send(self, status, body, content_type):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main(argv):
    parser = argparse.ArgumentParser(description="Offline stand-in for api.bgpkit.com")
    parser.add_argument("--fixture", required=True, help="MRT fixture to serve")
    parser.add_argument("--port", type=int, default=0, help="0 picks a free port")
    parser.add_argument("--port-file", help="write the bound port here once listening")
    parser.add_argument("--log", help="append every request path to this file")
    parser.add_argument(
        "--fixture-delay-ms",
        type=int,
        default=0,
        help="delay each fixture response, to make parallel scans measurable",
    )
    arguments = parser.parse_args(argv)

    with open(arguments.fixture, "rb") as fixture:
        fixture_bytes = fixture.read()

    server = BrokerServer(("127.0.0.1", arguments.port), Broker)
    server.daemon_threads = True
    server.fixture_bytes = fixture_bytes
    server.fixture_delay_ms = arguments.fixture_delay_ms
    server.log_path = arguments.log
    server.fixture_url = f"http://127.0.0.1:{server.server_address[1]}{FIXTURE_PATH}"

    if arguments.port_file:
        # Written before serve_forever, after bind: a reader that sees the file
        # can connect immediately.
        with open(arguments.port_file, "w", encoding="utf-8") as handle:
            handle.write(f"{server.server_address[1]}\n")
    print(f"mock broker on http://127.0.0.1:{server.server_address[1]}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
