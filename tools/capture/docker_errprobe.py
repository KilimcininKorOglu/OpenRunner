"""Run `docker pull` against a stand-in daemon that answers with engine errors.

The runner logs what its docker commands print (DockerCommandManager.cs), so the
CLI's text for an engine error answer decides the job log. OpenRunner talks to
the engine itself and must print the same text. This script records the text
for error answers the recorded engine did not give, and records which API
version path the CLI uses for each version the engine names in its ping
answer. It runs on the test machine with the system Python (3.9 or later,
standard library only) and the docker CLI, next to docker_refprobe.py, whose
stand-in daemon it extends.

The first output line holds the client version and the socket path, which the
error texts name. An error line holds the case,
the status, content type and body of the image pull answer (the body in base64,
repeated `repeat` times) and the CLI's stdout and stderr (both in base64) and
exit code. A version
line holds the case, the ping answer's status and `Api-Version` header (null
when absent) and the requests the CLI sent.

    python3 docker_errprobe.py OUTPUT_FILE

OUTPUT_FILE must not exist.
"""

from __future__ import annotations

import base64
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import urllib.parse

from docker_refprobe import API_VERSION, Daemon, Server, client_env, client_line, run

IMAGE = "busybox:1"
JSON = "application/json"
TEXT = "text/plain"
MIB = 1024 * 1024

# (case, status, content type, body unit, repeat)
ERRORS = [
    ("truncated", 500, JSON, b'{"message":"x"', 1),
    ("trailing value", 500, JSON, b'{"message":"x"} y', 1),
    ("trailing object", 500, JSON, b'{"message":"x"}{"message":"y"}', 1),
    ("whitespace only", 500, JSON, b" \n", 1),
    ("missing colon", 500, JSON, b'{"message" "x"}', 1),
    ("cut literal", 500, JSON, b'{"message":tru}', 1),
    ("trailing comma", 500, JSON, b'{"message":"x",}', 1),
    ("bad escape", 500, JSON, b'{"message":"\\q"}', 1),
    ("single quotes", 500, JSON, b"{'message':1}", 1),
    ("control character", 500, JSON, b'{"message":"a\x01b"}', 1),
    ("bad number", 500, JSON, b'{"message":01}', 1),
    ("cut escape", 500, JSON, b'{"message":"\\u12', 1),
    ("message number", 500, JSON, b'{"message":1}', 1),
    ("message null", 500, JSON, b'{"message":null}', 1),
    ("message object", 500, JSON, b'{"message":{}}', 1),
    ("upper key", 500, JSON, b'{"MESSAGE":"upper"}', 1),
    ("folded key", 500, JSON, b'{"me\xc5\xbfsage":"folded"}', 1),
    ("repeated key", 500, JSON, b'{"message":"a","message":"b"}', 1),
    ("padded message", 500, JSON, b'{"message":"  padded \\n "}', 1),
    ("inner line break", 500, JSON, b'{"message":"one\\ntwo"}', 1),
    ("invalid utf8 message", 500, JSON, b'{"message":"a\xffb"}', 1),
    ("array", 500, JSON, b"[]", 1),
    ("null", 500, JSON, b"null", 1),
    ("string", 500, JSON, b'"text"', 1),
    ("plain text", 500, TEXT, b"  plain failure \n", 1),
    ("plain invalid utf8", 500, TEXT, b"bad \xff byte", 1),
    ("plain json", 500, TEXT, b'{"message":"x"}', 1),
    ("charset json", 500, JSON + "; charset=utf-8", b'{"message":"x"}', 1),
    ("upper case type", 500, "Application/JSON", b'{"message":"x"}', 1),
    ("no type", 500, "", b"no type\n", 1),
    ("plain empty", 500, TEXT, b"", 1),
    ("plain spaces", 500, TEXT, b"  \n", 1),
    ("whole mebibyte", 500, TEXT, b"x", MIB),
    ("404 empty", 404, JSON, b"", 1),
    ("409 message", 409, JSON, b'{"message":"conflict"}', 1),
    ("418 message", 418, JSON, b'{"message":"teapot"}', 1),
    ("418 empty message", 418, JSON, b'{"message":""}', 1),
    ("599 empty", 599, JSON, b"", 1),
    ("599 empty message", 599, JSON, b'{"message":""}', 1),
]

# (case, ping status, Api-Version header or None)
VERSIONS = [
    ("same", 200, API_VERSION),
    ("older", 200, "1.41"),
    ("minimum", 200, "1.40"),
    ("below minimum", 200, "1.39"),
    ("newer", 200, "1.99"),
    ("leading zeros", 200, "01.041"),
    ("v prefix", 200, "v1.41"),
    ("three parts", 200, "1.41.3"),
    ("leading space", 200, " 1.41"),
    ("text", 200, "garbage"),
    ("empty", 200, ""),
    ("absent", 200, None),
    ("ping 500", 500, "1.41"),
]

VERSION_PREFIX = re.compile(r"^/v[^/]*")


class ErrDaemon(Daemon):
    """Answers the ping and the image pull from the server's current case."""

    def answer(self, with_body: bool) -> None:
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)
        path = urllib.parse.urlsplit(self.path).path
        self.server.requests.append(self.command + " " + path)  # type: ignore[attr-defined]
        status, content_type, body, version = self.route(VERSION_PREFIX.sub("", path))
        self.send_response(status)
        if version is not None:
            self.send_header("Api-Version", version)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if with_body:
            self.wfile.write(body)

    def route(self, path: str) -> tuple[int, str, bytes, str | None]:
        server: ErrServer = self.server  # type: ignore[assignment]
        if path == "/_ping":
            return server.ping[0], "text/plain; charset=utf-8", b"OK", server.ping[1]
        if path == "/images/create":
            return (*server.error, API_VERSION)
        if path == "/version":
            return 200, JSON, json.dumps({"ApiVersion": API_VERSION}).encode(), API_VERSION
        return 404, JSON, b'{"message":"page not found"}\n', API_VERSION


class ErrServer(Server):
    ping: tuple[int, str | None] = (200, API_VERSION)
    error: tuple[int, str, bytes] = (200, JSON, b"")


def run_bytes(server: ErrServer, env: dict[str, str]) -> dict[str, object]:
    """`docker pull` with its stdout and stderr in base64: an error text can hold any byte."""
    server.requests = []
    done = subprocess.run(
        ["docker", "pull", IMAGE], env=env, capture_output=True, stdin=subprocess.DEVNULL, timeout=60, check=False
    )
    return {
        "stdout": base64.b64encode(done.stdout).decode("ascii"),
        "stderr": base64.b64encode(done.stderr).decode("ascii"),
        "code": done.returncode,
    }


def record_errors(server: ErrServer, env: dict[str, str], file: object) -> None:
    for name, status, content_type, unit, repeat in ERRORS:
        server.error = (status, content_type, unit * repeat)
        result = run_bytes(server, env)
        line = {
            "case": name,
            "status": status,
            "content_type": content_type,
            "body": base64.b64encode(unit).decode("ascii"),
            "repeat": repeat,
            **result,
        }
        file.write(json.dumps(line) + "\n")  # type: ignore[attr-defined]
    server.error = (200, JSON, b"")


def record_versions(server: ErrServer, env: dict[str, str], file: object) -> None:
    for name, status, version in VERSIONS:
        server.ping = (status, version)
        result = run(server, env, ["docker", "pull", IMAGE])
        line = {"case": name, "ping_status": status, "ping_version": version, **result}
        file.write(json.dumps(line) + "\n")  # type: ignore[attr-defined]
    server.ping = (200, API_VERSION)


def main(output: str) -> None:
    with tempfile.TemporaryDirectory() as work, open(output, "x", encoding="utf-8") as file:
        socket_path = os.path.join(work, "docker.sock")
        config = os.path.join(work, "config")
        os.mkdir(config, 0o700)
        server = ErrServer(socket_path, ErrDaemon)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = client_env(socket_path, config)
        file.write(json.dumps({**client_line(server, env), "socket": socket_path}) + "\n")
        record_errors(server, env, file)
        record_versions(server, env, file)
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
