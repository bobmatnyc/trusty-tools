#!/usr/bin/env python3
"""Log every HTTP request the viewer probe page makes, and answer 204.

Why: an unreachable remote load looks the same whether the viewer blocked it
or tried it (plan review, fault 4); a listener under our control records each
attempt.
What: binds the address and port given on the command line (no default
address), appends one tab-separated line per request (UTC time, method, path,
user agent) to the log file, and answers `204 No Content` with no body. It
serves no file and keeps no other state. Stop it with Ctrl-C.
Usage: `probe_listener.py --bind ADDRESS --port PORT --log FILE`
Test: `test_make_dashboard.ListenerTests`
"""

from __future__ import annotations

import argparse
import datetime as dt
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def _clean(text: str) -> str:
    """Keep a log field on one line: control characters become spaces."""
    return "".join(ch if ch.isprintable() else " " for ch in text)[:500]


def log_line(when: dt.datetime, method: str, path: str, agent: str) -> str:
    """Return one log line: time, method, path, user agent, tab-separated."""
    stamp = when.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    return "\t".join([stamp, _clean(method), _clean(path), _clean(agent or "-")]) + "\n"


def handler_for(log_path: Path) -> type[BaseHTTPRequestHandler]:
    """Return a request handler class that appends to `log_path`."""

    class ProbeHandler(BaseHTTPRequestHandler):
        server_version = "probe"
        sys_version = ""

        def _record(self) -> None:
            line = log_line(dt.datetime.now(dt.timezone.utc), self.command, self.path,
                            self.headers.get("User-Agent", ""))
            with log_path.open("a", encoding="utf-8") as handle:
                handle.write(line)
            self.send_response(204)
            self.send_header("Cache-Control", "no-store")
            self.end_headers()

        do_GET = _record
        do_HEAD = _record
        do_POST = _record
        do_OPTIONS = _record

        def log_message(self, format: str, *args: object) -> None:  # noqa: A002
            return  # the log file is the only record

    return ProbeHandler


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Log each request and answer 204.")
    parser.add_argument("--bind", required=True, help="address to listen on")
    parser.add_argument("--port", required=True, type=int, help="port to listen on")
    parser.add_argument("--log", required=True, type=Path, help="file the requests are appended to")
    args = parser.parse_args(argv)
    server = ThreadingHTTPServer((args.bind, args.port), handler_for(args.log))
    print(f"probe_listener: listening on {args.bind}:{args.port}, logging to {args.log}")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
