"""Parse github-act-runner --trace output into raw exchange records.

The trace prints a "Request started" block and a later "Request finished"
block for each HTTP call. Blocks are paired in order per method and URL.

Usage:
    python3 parse_gar.py OUT.jsonl TRACE.log [TRACE.log ...]
"""

from __future__ import annotations

import re
import sys
from collections import defaultdict, deque
from pathlib import Path

from rawio import Exchange, write_jsonl

BLOCK = re.compile(
    r"Http (?P<method>[A-Z]+) Request (?P<phase>started|finished)(?: (?P<status>\d{3}))? (?P<url>\S+)\n"
    r"Headers: ?\n(?P<headers>.*?)\nBody: `(?P<body>.*?)`\n",
    re.S,
)


def parse_headers(block: str) -> dict[str, str]:
    """Parse "Name: value" lines; continuation lines are appended to the previous value."""
    headers: dict[str, str] = {}
    last = ""
    for line in block.splitlines():
        name, sep, value = line.partition(": ")
        if sep and name and " " not in name:
            headers[name] = value
            last = name
        elif last and line:
            headers[last] += line
    return headers


def parse_trace(text: str, client: str = "github-act-runner") -> list[Exchange]:
    """Return one exchange per finished request; unmatched finishes keep an empty request."""
    pending: dict[tuple[str, str], deque[Exchange]] = defaultdict(deque)
    done: list[Exchange] = []
    for match in BLOCK.finditer(text):
        key = (match["method"], match["url"])
        if match["phase"] == "started":
            pending[key].append(_started(match, client))
            continue
        exchange = pending[key].popleft() if pending[key] else _started(match, client, with_request=False)
        exchange.status = int(match["status"])
        exchange.response_headers = parse_headers(match["headers"])
        exchange.response_body = match["body"] or None
        done.append(exchange)
    for seq, exchange in enumerate(done):
        exchange.seq = seq
    return done


def _started(match: re.Match[str], client: str, with_request: bool = True) -> Exchange:
    exchange = Exchange(client=client, seq=0, method=match["method"], url=match["url"])
    if with_request:
        exchange.request_headers = parse_headers(match["headers"])
        exchange.request_body = match["body"] or None
    return exchange


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    exchanges: list[Exchange] = []
    for name in argv[2:]:
        exchanges.extend(parse_trace(Path(name).read_text(encoding="utf-8", errors="replace")))
    for seq, exchange in enumerate(exchanges):
        exchange.seq = seq
    write_jsonl(Path(argv[1]), exchanges)
    print(f"wrote {len(exchanges)} exchanges")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
