"""Run `docker pull` for image references against a stand-in daemon.

The runner pulls the job image with `docker pull {image}`
(DockerCommandManager.cs:96-100), so the docker CLI reads the reference. This
script records how the CLI reads it. It runs on the test machine with the
system Python (3.9 or later, standard library only) and the docker CLI.

The stand-in daemon listens on a Unix socket, answers the version ping, records
every request and answers the image pull with an empty stream, so no registry
is contacted. The first output line holds the client version; every other line
holds one reference, the CLI's stdout, stderr and exit code, and the requests
the CLI sent for it. The references come from the test tables of
distribution/reference and go-digest and from the cases the runner's job image
can hit.

    python3 docker_refprobe.py OUTPUT_FILE

OUTPUT_FILE must not exist.
"""

from __future__ import annotations

import http.server
import json
import os
import socketserver
import subprocess
import sys
import tempfile
import threading
import urllib.parse

API_VERSION = "1.57"
F64 = "f" * 64
DBCC = "dbcc1c35ac38df41fd2f5e4130b32ffdb93ebae8b3dbe638c23575912276fc9c"
HEX64 = "1a3f5e7d9c1b3a5f7e9d1c3b5a7f9e1d3c5b7a9f1e3d5d7c9b1a3f5e7d9c1b3a"
NAMESPACE = "this_is_not_a_valid_namespace_because_its_lenth_is_greater_than_255_" * 4

# distribution/reference normalize_test.go: TestValidateReferenceName,
# TestValidateRemoteName, TestParseRepositoryInfo, TestNormalizedSplitHostname,
# TestParseDockerRef.
NORMALIZE = [
    "docker/docker",
    "library/debian",
    "debian",
    "localhost/library/debian",
    "localhost/debian",
    "LOCALDOMAIN/library/debian",
    "LOCALDOMAIN/debian",
    "docker.io/docker/docker",
    "docker.io/library/debian",
    "docker.io/debian",
    "index.docker.io/docker/docker",
    "index.docker.io/library/debian",
    "index.docker.io/debian",
    "127.0.0.1:5000/docker/docker",
    "127.0.0.1:5000/debian",
    "192.168.0.1",
    "192.168.0.1:80",
    "192.168.0.1:8/debian",
    "thisisthesongthatneverendsitgoesonandonandonthisisthesongthatnev",
    "[fc00::1]:5000/docker",
    "[fc00:1:2:3:4:5:6:7]:5000/library/debian",
    "docker.io/" + HEX64,
    "Docker/docker",
    "DOCKER/docker",
    "https://github.com/docker/docker",
    "docker/Docker",
    "-docker",
    "-docker/docker",
    "-docker.io/docker/docker",
    "docker///docker",
    "docker.io/docker/Docker",
    "docker.io/docker///docker",
    "[fc00::1]",
    "[fc00::1]:5000",
    "fc00::1:5000/debian",
    "[fe80::1%eth0]:5000/debian",
    "[2001:db8:3:4::192.0.2.33]:5000/debian",
    HEX64,
    "docker-rules/docker",
    "docker---rules/docker",
    "doc/docker",
    "d/docker",
    "jess/t",
    "dock__er/docker",
    "docker-/docker",
    "-docker-/docker",
    "____/____",
    "_docker/_docker",
    "dock..er/docker",
    "dock_.er/docker",
    "dock-.er/docker",
    "docker/",
    NAMESPACE + "/docker",
    "localhost/fooo",
    "localhost/fooo/bar",
    "LOCALDOMAIN/fooo",
    "fooo/bar",
    "index.docker.io/fooo/bar",
    "library/ubuntu",
    "nonlibrary/ubuntu",
    "other/library",
    "127.0.0.1:8000/private/moonbase",
    "example.com/private/moonbase",
    "example.com:8000/privatebasee",
    "ubuntu-12.04-base",
    "docker.io/foo",
    "library/foo/bar",
    "store/foo/bar",
    "Foo/bar",
    "FOO/bar",
    "test.com/foo",
    "test_com/foo",
    "test-com:8080/foo",
    "xn--n3h.com:18080/foo",
    "docker.io/library/foo/bar",
    "busybox",
    "busybox:latest",
    "library/busybox",
    "docker.io/busybox:latest",
    "gcr.io/library/busybox",
    "gcr.io/library/busybox:latest@sha256:e6693c20186f837fc393390135d8a598a96a833917917789d63766cab6c59582",
    "busybox:latest@sha256:86e0e091d0da6bde2456dbb48306f3956bbeb2eae1b5b9a43045843f69fe4aaa",
    "-foo",
]

# distribution/reference reference_test.go: TestReferenceParse, and
# normalize_test.go: TestParseAnyReference.
PARSE = [
    "test_com",
    "test.com:tag",
    "test.com:5000",
    "test.com/repo:tag",
    "test:5000/repo",
    "test:5000/repo:tag",
    "test:5000/repo@sha256:" + F64,
    "test:5000/repo:tag@sha256:" + F64,
    "",
    ":justtag",
    "@sha256:" + F64,
    "repo@sha256:" + "f" * 34,
    "validname@invaliddigest:" + F64,
    "Uppercase:tag",
    "Uppercase/lowercase:tag",
    "test:5000/Uppercase/lowercase:tag",
    "lowercase:Uppercase",
    "domain/" + "a" * 256 + ":tag",
    "a/" * 127 + "a:tag-puts-this-over-max",
    "aa/asdf$$^/aa",
    "sub-dom1.foo.com/bar/baz/quux",
    "sub-dom1.foo.com/bar/baz/quux:some-long-tag",
    "b.gcr.io/test.example.com/my-app:test.example.com",
    "xn--n3h.com/myimage:xn--n3h.com",
    "xn--7o8h.com/myimage:xn--7o8h.com@sha512:" + "f" * 128,
    "foo_bar.com:8080",
    "foo/foo_bar.com:8080",
    "192.168.1.1",
    "192.168.1.1:tag",
    "192.168.1.1:5000",
    "192.168.1.1/repo",
    "192.168.1.1:5000/repo",
    "192.168.1.1:5000/repo:5050",
    "[2001:db8::1]",
    "[2001:db8::1]:5000",
    "[2001:db8::1]:tag",
    "[2001:db8::1]/repo",
    "[2001:db8:1:2:3:4:5:6]/repo:tag",
    "[2001:db8::1]:5000/repo",
    "[2001:db8::1]:5000/repo:tag",
    "[2001:db8::1]:5000/repo@sha256:" + F64,
    "[2001:db8::1]:5000/repo:tag@sha256:" + F64,
    "[2001:db8::]:5000/repo",
    "[::1]:5000/repo",
    "[fe80::1%@invalidzone]:5000/repo",
    "example.com/" + "a" * 255 + ":tag",
    "redis",
    "redis:latest",
    "docker.io/library/redis:latest",
    "redis@sha256:" + DBCC,
    "dmcgowan/myapp:latest",
    "docker.io/dmcgowan/myapp@sha256:" + DBCC,
    DBCC,
    "sha256:" + DBCC,
    DBCC[:-1],
    "dbcc1",
]

# go-digest digest_test.go and algorithm_test.go: the digest forms after "@".
DIGESTS = [
    "sha256:" + "e58fcf7418d4390dec8e8fb69d88c06ec07039d651fedd3aa72af9972e7d046b",
    "sha256:" + "E58FCF7418D4390DEC8E8FB69D88C06EC07039D651FEDD3AA72AF9972E7D046B",
    "SHA256:" + "e58fcf7418d4390dec8e8fb69d88c06ec07039d651fedd3aa72af9972e7d046b",
    "sha256:" + "e58fcf7418d4390dec8e8fb69d88c06ec07039d651fedd3aa72af9972e7d046",
    "sha256:" + "e58fcf7418d4390dec8e8fb69d88c06ec07039d651fedd3aa72af9972e7d046bb",
    "sha256:" + "e58fcf7418d4390dec8e8fb69d88c06ec07039d651fedd3aa72af9972e7d046G",
    "sha384:" + "d3fc7881460b7e22e3d172954463dddd7866d17597e7248453c48b3e9d26d9596bf9c4a9cf8072c9d5bad76e19af801d",
    "sha512:" + "f" * 128,
    "sha512:" + "f" * 127,
    "md5:" + "f" * 32,
    "sha256+b64u:LCa0a2j_xo_5m0U8HTBBNBNCLXBkg7-g-YpeiGJm564",
    "foo:bar",
    "sha256:",
    ":" + F64,
    "sha256",
    "a.b:" + F64,
    "a-:" + F64,
    "sha256:+" + F64,
]

# The CLI's reading of the remote, the tag and the casing rules
# (normalize.go splitDockerDomain and ParseNormalizedNamed, regexp.go).
EDGES = [
    "ubuntu",
    "ubuntu:24.04",
    "busybox:1.37",
    "docker.io/localhost/x",
    "docker.io/a.b/c",
    "docker.io/library/Busybox",
    "index.docker.io/library/busybox:1@sha256:" + F64,
    "localhost",
    "localhost:5000",
    "localhost:5000/x",
    "LOCALHOST/x",
    "EXAMPLE.COM/x",
    "Example.com/X",
    "busybox:" + "a" * 128,
    "busybox:" + "a" * 129,
    "busybox:_x",
    "busybox:.x",
    "busybox:-x",
    "busybox:a.-_b",
    "busybox:",
    "busybox@",
    "busybox:1:2",
    "/busybox",
    "busybox/",
    "a" * 247,
    "a" * 248,
    "a" * 5000,
    " busybox",
    "busybox ",
    "busy box",
    "busybox\n",
    "busybox\t",
    "busybox:İ",
    "busybox:K",
    "busybox:Ä",
    "busybox:é",
    "busybox:١",
    "busybox:１",
    "İbusybox",
    "busybox/İ",
    "busybox/Ä",
    "busybox/ä",
    "busybox/K",
    "K.example/x",
    "Ä.example/x",
    "K/busybox",
    "İ/busybox",
    "busybox@SHA256:" + F64,
    "busybox@sha256:" + "F" * 64,
    "busybox:1@SHA256:" + F64,
    "busybox:1@Md5:" + "f" * 32,
]


def references() -> list[str]:
    """The cases in order: the table cases, then each digest after a name, then the edges."""
    return NORMALIZE + PARSE + ["busybox@" + digest for digest in DIGESTS] + EDGES


def route(path: str, pull: tuple[int, bytes]) -> tuple[int, str, bytes]:
    """The status, content type and body the stand-in daemon gives for a path.

    `pull` is the status and body of the image pull answer.
    """
    if path == "/_ping":
        return 200, "text/plain; charset=utf-8", b"OK"
    if path.endswith("/images/create"):
        return pull[0], "application/json", pull[1]
    if path.endswith("/version"):
        return 200, "application/json", json.dumps({"ApiVersion": API_VERSION}).encode()
    return 404, "application/json", b'{"message":"page not found"}\n'


class Daemon(http.server.BaseHTTPRequestHandler):
    """Records each request and answers it from `route`."""

    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        """Keeps the request lines out of the script's own output."""
        del format, args

    def address_string(self) -> str:
        return "unix"

    def do_HEAD(self) -> None:  # noqa: N802
        self.answer(with_body=False)

    def do_GET(self) -> None:  # noqa: N802
        self.answer(with_body=True)

    def do_POST(self) -> None:  # noqa: N802
        self.answer(with_body=True)

    def answer(self, with_body: bool) -> None:
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)
        url = urllib.parse.urlsplit(self.path)
        query = urllib.parse.parse_qsl(url.query, keep_blank_values=True)
        self.server.requests.append({"method": self.command, "path": url.path, "query": query})  # type: ignore[attr-defined]
        status, content_type, body = route(url.path.removeprefix("/v" + API_VERSION), self.server.pull)  # type: ignore[attr-defined]
        self.send_response(status)
        self.send_header("Api-Version", API_VERSION)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if with_body:
            self.wfile.write(body)


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True
    requests: list[dict[str, object]]
    pull: tuple[int, bytes] = (200, b"")


def client_env(socket_path: str, config: str) -> dict[str, str]:
    """The environment for the CLI: the stand-in daemon and an empty client configuration."""
    env = {key: value for key, value in os.environ.items() if not key.startswith("DOCKER_")}
    env["DOCKER_HOST"] = "unix://" + socket_path
    env["DOCKER_CONFIG"] = config
    return env


def run(server: Server, env: dict[str, str], args: list[str]) -> dict[str, object]:
    server.requests = []
    done = subprocess.run(args, env=env, capture_output=True, stdin=subprocess.DEVNULL, timeout=60, check=False)
    return {
        "stdout": done.stdout.decode("utf-8"),
        "stderr": done.stderr.decode("utf-8"),
        "code": done.returncode,
        "requests": server.requests,
    }


def client_line(server: Server, env: dict[str, str]) -> dict[str, object]:
    result = run(server, env, ["docker", "version", "--format", "{{json .Client}}"])
    if result["code"] != 0:
        sys.exit("docker version failed: " + str(result["stderr"]))
    client = json.loads(str(result["stdout"]))
    return {"client": {key: client[key] for key in ("Version", "ApiVersion", "GoVersion")}}


def main(output: str) -> None:
    with tempfile.TemporaryDirectory() as work, open(output, "x", encoding="utf-8") as file:
        socket_path = os.path.join(work, "docker.sock")
        config = os.path.join(work, "config")
        os.mkdir(config, 0o700)
        server = Server(socket_path, Daemon)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = client_env(socket_path, config)
        file.write(json.dumps(client_line(server, env)) + "\n")
        for reference in references():
            line = {"ref": reference, **run(server, env, ["docker", "pull", reference])}
            file.write(json.dumps(line) + "\n")
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
