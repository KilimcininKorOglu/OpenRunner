"""Turn a `docker_sequence.sh` directory into Docker fixtures.

    uv run python docker_parse.py DIRECTORY OUTPUT_DIRECTORY

`exchanges.jsonl` holds one HTTP exchange per line, in the order the client
sent the requests: the request (method, path, query, the headers in
`KEEP_HEADERS`, body) and the response (status, the same headers, body). A
JSON body is kept as JSON, a stream of JSON values as `{"stream": [...]}`,
other text as `{"text": ...}`, and the bytes after a
`101 Switching Protocols` answer as base64 per direction.

`commands.jsonl` holds one docker command per line: its arguments, standard
output, standard error and exit code.
"""

import base64
import json
import os
import sys
from collections import defaultdict
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit

KEEP_HEADERS = ("api-version", "connection", "content-type", "upgrade")


class Recording:
    """The bytes of each connection per direction, and where in the
    recording each request byte arrived."""

    def __init__(self, path: Path) -> None:
        self.requests: dict[int, bytes] = defaultdict(bytes)
        self.responses: dict[int, bytes] = defaultdict(bytes)
        self.arrivals: dict[int, list[tuple[int, int]]] = defaultdict(list)
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines()):
            entry = json.loads(line)
            data = base64.b64decode(entry["data"])
            connection = entry["conn"]
            if entry["dir"] == "request":
                self.arrivals[connection].append((len(self.requests[connection]), number))
                self.requests[connection] += data
            else:
                self.responses[connection] += data

    def line_of(self, connection: int, offset: int) -> int:
        """The recording line that holds the request byte at `offset`."""
        return max(number for start, number in self.arrivals[connection] if start <= offset)


def split_head(data: bytes) -> tuple[str, dict[str, str], bytes]:
    """The start line, the headers with lower-case names, and the rest."""
    head, separator, rest = data.partition(b"\r\n\r\n")
    if not separator:
        raise ValueError("an HTTP message has no end of headers")
    lines = head.decode("latin-1").split("\r\n")
    headers = {}
    for line in lines[1:]:
        name, _, value = line.partition(":")
        headers[name.strip().lower()] = value.strip()
    return lines[0], headers, rest


def kept(headers: dict[str, str]) -> dict[str, str]:
    return {name: headers[name] for name in KEEP_HEADERS if name in headers}


def dechunk(data: bytes) -> tuple[bytes, bytes]:
    """A chunked body and the bytes after it."""
    body = b""
    while True:
        size_line, separator, data = data.partition(b"\r\n")
        if not separator:
            raise ValueError("a chunked body ends before its last chunk")
        size = int(size_line.split(b";")[0], 16)
        if size == 0:
            _, _, data = data.partition(b"\r\n")
            return body, data
        body += data[:size]
        data = data[size + 2 :]


def split_body(headers: dict[str, str], data: bytes, until_end: bool) -> tuple[bytes, bytes]:
    """The body the headers announce and the bytes after it."""
    if headers.get("transfer-encoding", "").lower() == "chunked":
        return dechunk(data)
    if "content-length" in headers:
        length = int(headers["content-length"])
        return data[:length], data[length:]
    if until_end:
        return data, b""
    return b"", data


def decode_body(body: bytes) -> object:
    """JSON, a stream of JSON values, text, or nothing."""
    if not body:
        return None
    text = body.decode("utf-8")
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        pass
    try:
        return {"stream": [json.loads(line) for line in text.splitlines() if line.strip()]}
    except json.JSONDecodeError:
        return {"text": text}


def parse_request(data: bytes) -> tuple[dict, bytes]:
    start, headers, rest = split_head(data)
    method, target, _ = start.split(" ", 2)
    url = urlsplit(target)
    body, rest = split_body(headers, rest, until_end=False)
    request = {
        "method": method,
        "path": url.path,
        "query": parse_qsl(url.query, keep_blank_values=True),
        "headers": kept(headers),
        "body": decode_body(body),
    }
    return request, rest


def parse_response(data: bytes, method: str) -> tuple[dict, bytes]:
    start, headers, rest = split_head(data)
    status = int(start.split(" ", 2)[1])
    response: dict = {"status": status, "headers": kept(headers)}
    if status == 101:
        response["upgraded"] = base64.b64encode(rest).decode("ascii")
        return response, b""
    if method == "HEAD" or status in (204, 304):
        response["body"] = None
        return response, rest
    body, rest = split_body(headers, rest, until_end=True)
    response["body"] = decode_body(body)
    return response, rest


def exchanges(recording: Recording, connection: int) -> list[tuple[int, dict]]:
    """The exchanges of one connection, each with the recording line where
    its request began."""
    request_bytes = recording.requests[connection]
    response_bytes = recording.responses[connection]
    total = len(request_bytes)
    found = []
    while request_bytes:
        line = recording.line_of(connection, total - len(request_bytes))
        request, request_bytes = parse_request(request_bytes)
        response, response_bytes = parse_response(response_bytes, request["method"])
        if "upgraded" in response:
            request["upgraded"] = base64.b64encode(request_bytes).decode("ascii")
            request_bytes = b""
        found.append((line, {"conn": connection, "request": request, "response": response}))
    return found


def exchange_lines(path: Path) -> list[str]:
    recording = Recording(path)
    found = [exchange for connection in recording.requests for exchange in exchanges(recording, connection)]
    return [json.dumps(exchange, sort_keys=True) for _, exchange in sorted(found, key=lambda item: item[0])]


def command_lines(directory: Path) -> list[str]:
    lines = []
    for args in sorted(directory.glob("[0-9][0-9].args")):
        stem = args.with_suffix("")
        command = {
            "step": int(stem.name),
            "args": args.read_text(encoding="utf-8").splitlines(),
            "stdout": stem.with_suffix(".out").read_text(encoding="utf-8"),
            "stderr": stem.with_suffix(".err").read_text(encoding="utf-8"),
            "code": int(stem.with_suffix(".code").read_text(encoding="utf-8")),
        }
        lines.append(json.dumps(command, sort_keys=True))
    return lines


def write_atomic(path: Path, lines: list[str]) -> None:
    temporary = path.with_name(path.name + ".tmp")
    with temporary.open("w", encoding="utf-8") as file:
        file.write("\n".join(lines) + "\n")
        file.flush()
        os.fsync(file.fileno())
    temporary.replace(path)


def main(directory: Path, output: Path) -> None:
    write_atomic(output / "exchanges.jsonl", exchange_lines(directory / "recording.jsonl"))
    write_atomic(output / "commands.jsonl", command_lines(directory))


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(Path(sys.argv[1]), Path(sys.argv[2]))
