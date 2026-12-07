"""Shared raw record format for captured HTTP exchanges.

Raw files hold live tokens and real account data. They stay in a private
directory outside every git working tree and are never committed.
"""

from __future__ import annotations

import json
import os
import tempfile
from dataclasses import asdict, dataclass, field
from pathlib import Path


@dataclass
class Exchange:
    """One HTTP request with its response, as seen by a capture client."""

    client: str
    seq: int
    method: str
    url: str
    request_headers: dict[str, str] = field(default_factory=dict)
    request_body: str | None = None
    status: int | None = None
    response_headers: dict[str, str] = field(default_factory=dict)
    response_body: str | None = None
    websocket_messages: list[str] = field(default_factory=list)


def atomic_write_text(path: Path, text: str, mode: int = 0o600) -> None:
    """Write text to path through a synced temporary file and an atomic rename."""
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=path.parent, prefix=".tmp-", suffix=path.suffix)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_name, mode)
        os.replace(tmp_name, path)
    except BaseException:
        os.unlink(tmp_name)
        raise


def write_jsonl(path: Path, exchanges: list[Exchange]) -> None:
    """Write exchanges as JSON Lines with owner-only permissions."""
    lines = [json.dumps(asdict(item), ensure_ascii=False) for item in exchanges]
    atomic_write_text(path, "\n".join(lines) + "\n" if lines else "")


def read_jsonl(path: Path) -> list[Exchange]:
    """Read exchanges written by write_jsonl or by the mitmproxy exporter."""
    exchanges: list[Exchange] = []
    with path.open(encoding="utf-8") as handle:
        for number, line in enumerate(handle, start=1):
            if not line.strip():
                continue
            try:
                exchanges.append(Exchange(**json.loads(line)))
            except (TypeError, ValueError) as exc:
                raise ValueError(f"{path}:{number}: invalid exchange record: {exc}") from exc
    return exchanges
