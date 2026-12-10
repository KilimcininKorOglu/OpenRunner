"""Fail when a sensitive value from a raw capture appears in public files.

The check harvests values from raw records (auth headers, JWTs, ids, values
under sensitive keys, account-specific URL parts) plus terms given on the
command line, then searches each target file for every value in plain,
base64, base64url and percent-encoded form. It prints the file and the kind
of value, never the value itself.

Usage:
    python3 leakcheck.py --raw RAW.jsonl [--raw ...] [--term TEXT ...] TARGET [TARGET ...]
"""

from __future__ import annotations

import argparse
import base64
import json
import re
import sys
from pathlib import Path
from urllib.parse import parse_qsl, quote, urlsplit

from rawio import Exchange, read_jsonl
from scrub import KEEP_PATH_SEGMENTS, KEEP_QUERY, KEEP_STRING_KEYS

MIN_LENGTH = 6
MIN_NUMBER = 100_000
JWT_FIND = re.compile(r"[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}")
PUBLIC_WORDS = {"application/json", "Bearer", "OAuth", "true", "false"}


def harvest(exchanges: list[Exchange], terms: list[str]) -> dict[str, str]:
    """Return sensitive value -> kind for every raw exchange."""
    found: dict[str, str] = {term: "term" for term in terms if term}
    for exchange in exchanges:
        _from_url(exchange.url, found)
        _from_headers(exchange.request_headers, found)
        _from_headers(exchange.response_headers, found)
        for body in (exchange.request_body, exchange.response_body, *exchange.websocket_messages):
            _from_body(body, found)
    return {value: kind for value, kind in found.items() if _worth_checking(value)}


def _worth_checking(value: str) -> bool:
    return len(value) >= MIN_LENGTH and value not in PUBLIC_WORDS and value not in KEEP_PATH_SEGMENTS


def _from_url(url: str, found: dict[str, str]) -> None:
    parts = urlsplit(url)
    for segment in parts.path.split("/"):
        if segment:
            found.setdefault(segment, "url-path")
    for key, value in parse_qsl(parts.query):
        if key not in KEEP_QUERY:
            found.setdefault(value, "url-query")


def _from_headers(headers: dict[str, str], found: dict[str, str]) -> None:
    for name, value in headers.items():
        if name.lower() == "authorization":
            found.setdefault(value, "auth-header")
            found.setdefault(value.partition(" ")[2], "auth-token")


def _from_body(body: str | None, found: dict[str, str]) -> None:
    if not body:
        return
    for token in JWT_FIND.findall(body):
        found.setdefault(token, "jwt")
    for key, value in parse_qsl(body):
        if key in ("client_assertion", "client_id"):
            found.setdefault(value, "form")
    try:
        _walk(json.loads(body), "", found)
    except ValueError:
        return


def _walk(value: object, key: str, found: dict[str, str]) -> None:
    if isinstance(value, dict):
        for child_key, child in value.items():
            _walk(child, child_key, found)
    elif isinstance(value, list):
        for item in value:
            _walk(item, key, found)
    elif isinstance(value, str):
        _from_string(value, key, found)
    elif isinstance(value, int) and not isinstance(value, bool) and value >= MIN_NUMBER:
        found.setdefault(str(value), "number")


def _from_string(value: str, key: str, found: dict[str, str]) -> None:
    if value.startswith(("https://", "http://", "wss://")):
        _from_url(value, found)
        return
    nested = value.strip()
    if nested.startswith(("{", "[")):
        _from_body(nested, found)
        return
    if key not in KEEP_STRING_KEYS:
        found.setdefault(value, "json-string")


def encodings(value: str) -> list[str]:
    """Return the forms in which a value may appear in a text file."""
    raw = value.encode("utf-8")
    forms = {
        value,
        base64.b64encode(raw).decode("ascii").rstrip("="),
        base64.urlsafe_b64encode(raw).decode("ascii").rstrip("="),
        quote(value, safe=""),
    }
    return [form for form in forms if form]


def pattern(value: str) -> re.Pattern[str]:
    """Match any encoded form of value as a whole token, not inside a longer word."""
    forms = "|".join(re.escape(form) for form in sorted(encodings(value), key=len, reverse=True))
    return re.compile(rf"(?<![A-Za-z0-9_])(?:{forms})(?![A-Za-z0-9_])")


def check(targets: list[Path], needles: dict[str, str]) -> list[tuple[Path, str]]:
    """Return (file, kind) for every needle found in a target file."""
    compiled = [(pattern(value), kind) for value, kind in needles.items()]
    hits: list[tuple[Path, str]] = []
    for path in targets:
        text = path.read_text(encoding="utf-8", errors="replace")
        hits.extend((path, kind) for regex, kind in compiled if regex.search(text))
    return hits


def load_allow(paths: list[str]) -> set[str]:
    """Read reviewed public values, one per line; blank lines and comments are skipped.

    A comment is a lone "#" or a line that starts with "# ", so a value such as
    the runner's "##[endgroup]" log line can be listed.
    """
    allowed: set[str] = set()
    for name in paths:
        for line in Path(name).read_text(encoding="utf-8").splitlines():
            if line.strip() and line != "#" and not line.startswith("# "):
                allowed.add(line)
    return allowed


def expand(targets: list[str]) -> list[Path]:
    """Expand directories to the files below them."""
    files: list[Path] = []
    for name in targets:
        path = Path(name)
        files.extend(sorted(p for p in path.rglob("*") if p.is_file()) if path.is_dir() else [path])
    return files


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Fail when a raw capture value appears in public files.")
    parser.add_argument("--raw", action="append", required=True, help="raw JSON Lines capture")
    parser.add_argument("--term", action="append", default=[], help="extra sensitive text")
    parser.add_argument("--allow", action="append", default=[], help="file of reviewed public values")
    parser.add_argument("targets", nargs="+", help="files or directories to check")
    args = parser.parse_args(argv[1:])
    exchanges = [e for name in args.raw for e in read_jsonl(Path(name))]
    allowed = load_allow(args.allow)
    needles = {value: kind for value, kind in harvest(exchanges, args.term).items() if value not in allowed}
    files = expand(args.targets)
    hits = check(files, needles)
    for path, kind in sorted(set(hits)):
        print(f"LEAK {kind}: {path}")
    print(f"checked {len(files)} files against {len(needles)} values: {len(hits)} hits")
    return 1 if hits else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
