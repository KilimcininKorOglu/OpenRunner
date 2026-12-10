"""Run the runner's docker commands against a stand-in daemon with scripted answers.

The runner runs `docker` for its container work (DockerCommandManager.cs) and
logs what the commands print; the commands that return lines fail on a non-zero
exit code. OpenRunner talks to the engine itself and must print the same
lines and end with the same exit code. The recorded engine answered every
command with success, so this script records what the CLI makes of the
answers it did not give: listings with entries, warnings, and error answers.
It runs on the test machine with the system Python (3.9 or later, standard
library only) and the docker CLI, next to docker_refprobe.py.

Each command gets the arguments the runner passes (the runner's quoting is
undone as its process start undoes it). The first output line holds the client
version, the socket path and the variable the CLI process has in its
environment. A case line holds the case, the CLI arguments, the API version
the engine names in its answers, the scripted answers (per request line, in
the order they are given, the last one repeated), the requests the CLI sent
(method, path, query, content type, body in base64, and the answer it got),
and the CLI's stdout and stderr (both in base64) and exit code.

A scripted answer with status 101 switches the connection as the engine does
for `exec`: the stand-in waits up to EOF_WAIT seconds for the client to close
its side and records what the client wrote after the switch and whether it
closed, then writes the stream and closes. The cases in WITH_HEAD send the
stream in the same write as the switch, before the wait.

    python3 docker_cmdprobe.py OUTPUT_FILE

OUTPUT_FILE must not exist.
"""

from __future__ import annotations

import base64
import json
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

from docker_refprobe import API_VERSION, Daemon, Server, client_env, client_line

JSON = "application/json"
STREAM = "application/vnd.docker.multiplexed-stream"
RAW = "application/vnd.docker.raw-stream"
IMAGE = "busybox:1"
LABEL = "0f1e2d"
ID = "0123456789abcdef" * 4
OTHER_ID = "fedcba9876543210" * 4
NETWORK = "github_network_00112233445566778899aabbccddeeff"
NETWORK_ID = "89abcdef01234567" * 4
NAME = "8f3c2a1b4d5e6f708192a3b4c5d6e7f8_busybox1_a1b2c3"
ENV_FORMAT = "{{range .Config.Env}}{{println .}}{{end}}"
PS_FORMAT = "{{.ID}} {{.Status}}"
VERSION_PREFIX = re.compile(r"^/v[^/]*")

Answer = tuple[int, str, bytes]
Script = dict[str, list[Answer]]


def body(value: object, status: int = 200) -> Answer:
    return status, JSON, json.dumps(value).encode()


def message(status: int, text: str) -> Answer:
    return body({"message": text}, status)


def empty(status: int) -> Answer:
    return status, "", b""


def frame(stream: int, payload: bytes) -> bytes:
    """One frame of the engine's multiplexed log stream."""
    return bytes([stream, 0, 0, 0]) + len(payload).to_bytes(4, "big") + payload


BOOM = message(500, "engine failure")
CONTAINER = {"Id": ID, "Name": "/" + NAME, "Config": {"Env": ["A=1", "PATH=/usr/bin:/bin"], "Tty": False}}
NETWORK_BODY = {"Name": NETWORK, "Id": NETWORK_ID, "Scope": "local", "Driver": "bridge", "Labels": {LABEL: ""}}
NO_CONTAINER = message(404, "No such container: " + ID)
SERVER_VERSION = {
    "Version": "29.0.0",
    "ApiVersion": API_VERSION,
    "MinAPIVersion": "1.24",
    "Os": "linux",
    "Arch": "arm64",
}

# A variable the CLI process has in its environment: `-e NAME` without a
# value takes the CLI's own value.
CLI_VARIABLE = "OPENRUNNER_PROBE_SET"
CLI_VALUE = "from-cli"
OLDER_API = "1.41"
# The Api-Version the engine names in its answers for a case; the rest name
# the CLI's own version.
PING_VERSIONS = {
    "version older engine": OLDER_API,
    "client version older engine": OLDER_API,
    "create older engine": OLDER_API,
}
# Characters a JSON encoder may escape: HTML-special, quote, backslash,
# control bytes (with and without a short escape), DEL, the two Unicode line
# separators, a letter outside ASCII and one outside the BMP.
ESCAPED = '<>&"\\\x01\x08\x0c\n\r\t\x1f\x7f  é\U0001f600'

VERSION_ARGS = ["version", "--format", "'{{.Server.APIVersion}}'"]
CLIENT_VERSION_ARGS = ["version", "--format", "'{{.Client.APIVersion}}'"]
PS_LABEL_ARGS = ["ps", "--all", "--quiet", "--no-trunc", "--filter", "label=" + LABEL]
PS_RUNNING_ARGS = [
    "ps",
    "--all",
    "--filter",
    "id=" + ID,
    "--filter",
    "status=running",
    "--no-trunc",
    "--format",
    PS_FORMAT,
]
PS_ANY_ARGS = ["ps", "--all", "--filter", "id=" + ID, "--no-trunc", "--format", PS_FORMAT]
PRUNE_ARGS = ["network", "prune", "--force", "--filter", "label=" + LABEL]
NETWORK_CREATE_ARGS = ["network", "create", "--label", LABEL, NETWORK]
NETWORK_RM_ARGS = ["network", "rm", NETWORK]
RM_ARGS = ["rm", "--force", ID]
START_ARGS = ["start", ID]
CREATE_ARGS = [
    "create", "--name", NAME, "--label", LABEL, "--workdir", "/__w/repo/repo", "--network", NETWORK,
    "-e", "GITHUB_ACTIONS=true", "-e", "CI=true", "-v", "/tmp/w:/__w", "--entrypoint", "tail", IMAGE, "-f", "/dev/null",
]  # fmt: skip
INSPECT_ARGS = ["inspect", "--format", ENV_FORMAT, ID]
LOGS_ARGS = ["logs", "--details", ID]

EXEC_ID = "abcdef0123456789" * 4
# A variable the CLI process has with an empty value, and one it lacks: the
# runner passes each step variable as a bare `-e NAME` (StepHost.cs).
CLI_EMPTY = "OPENRUNNER_PROBE_EMPTY"
CLI_UNSET = "OPENRUNNER_PROBE_UNSET"
EXEC_ARGS = [
    "exec", "-i", "--workdir", "/__w/repo/repo", "-e", CLI_VARIABLE, "-e", CLI_EMPTY, "-e", CLI_UNSET,
    "-e", "B=2", "-e", "PATH=/x/bin:/usr/bin", ID, "sh", "-e", "/__w/_temp/script.sh",
]  # fmt: skip
CONTAINER_JSON = "GET /containers/" + ID + "/json"
EXEC_CREATE = "POST /containers/" + ID + "/exec"
EXEC_START = "POST /exec/" + EXEC_ID + "/start"
EXEC_JSON = "GET /exec/" + EXEC_ID + "/json"
# Seconds the stand-in waits for the client to close its side of a switched
# connection.
EOF_WAIT = 10
WITH_HEAD = {"exec stream with head"}


def version_cases() -> list[tuple[str, list[str], Script]]:
    return [
        ("version", VERSION_ARGS, {"GET /version": [body(SERVER_VERSION)]}),
        ("version failure", VERSION_ARGS, {"GET /version": [BOOM]}),
        ("version not json", VERSION_ARGS, {"GET /version": [(200, JSON, b"garbage")]}),
        ("client version", CLIENT_VERSION_ARGS, {"GET /version": [body(SERVER_VERSION)]}),
        ("client version failure", CLIENT_VERSION_ARGS, {"GET /version": [BOOM]}),
        ("version older engine", VERSION_ARGS, {"GET /version": [body({**SERVER_VERSION, "ApiVersion": OLDER_API})]}),
        (
            "client version older engine",
            CLIENT_VERSION_ARGS,
            {"GET /version": [body({**SERVER_VERSION, "ApiVersion": OLDER_API})]},
        ),
    ]


# Success bodies of the wrong shape: (case suffix, body).
WRONG_ROOTS = [
    ("array", b"[]"),
    ("null body", b"null"),
    ("empty object", b"{}"),
    ("empty body", b""),
    ("whitespace body", b" \n"),
    ("cut value", b'{"Id":'),
    ("cut after value", b"{} {"),
    ("trailing bytes", b"{} x"),
    ("number", b"1"),
]


def shape_cases() -> list[tuple[str, list[str], Script]]:
    """Each command's success answer with bodies of the wrong shape."""
    path = "/containers/" + ID
    ok = 200
    lines: list[tuple[str, list[str], str, int, list[bytes]]] = [
        (
            "version",
            VERSION_ARGS,
            "GET /version",
            ok,
            [
                b'{"ApiVersion":1}',
                b'{"ApiVersion":null}',
                b'{"ApiVersion":"1.57","Os":1}',
                b'{"apiversion":"x","APIVERSION":"y"}',
                b'{"ApiVersion":"a\\u00e9\\ud800b\xff"}',
                b'{"ApiVersion":"x","ApiVersion":null}',
            ],
        ),
        (
            "ps label",
            PS_LABEL_ARGS,
            "GET /containers/json",
            ok,
            [
                b'[{"Id":1}]',
                b"[null]",
                b"{}",
                b'[{"Id":null}]',
                b"[1]",
                b'[{"Id":"x","Names":1}]',
                b'[{"ID":"x"},{"id":"y\\nz"}]',
            ],
        ),
        (
            "ps running",
            PS_RUNNING_ARGS,
            "GET /containers/json",
            ok,
            [
                b'[{"Id":"' + ID.encode() + b'","Status":1}]',
                b'[{"Status":"Up"}]',
                b'[{"Id":"x","Status":"Up","Created":"y"}]',
            ],
        ),
        (
            "inspect",
            INSPECT_ARGS,
            "GET " + path + "/json",
            ok,
            [
                b'{"Config":null}',
                b'{"Config":{"Env":[1]}}',
                b'{"Config":{"Env":null}}',
                b'{"Config":{"Env":"A=1"}}',
                b'{"Config":{"Env":["A=1",null]}}',
                b'{"Config":{}}',
                b'{"Config":"x"}',
                b'{"Config":{"Env":["A=1"]},"Id":1}',
                b'{"Config":{"Env":["A=1"],"Image":1}}',
                b'{"config":{"env":["A=1"]}}',
                b'{"Config":{"Env":["A=1"]},"Config":null}',
                b'{"Config":{"Env":["A\\nB=1"]}}',
            ],
        ),
        (
            "create",
            CREATE_ARGS,
            "POST /containers/create",
            201,
            [b'{"Id":1}', b'{"Id":""}', b'{"Id":"x","Warnings":[1]}', b'{"Id":"x","Warnings":"w"}'],
        ),
        ("network create", NETWORK_CREATE_ARGS, "POST /networks/create", 201, [b'{"Id":1}', b'{"Id":""}']),
        ("prune", PRUNE_ARGS, "POST /networks/prune", ok, [b'{"NetworksDeleted":[1]}', b'{"NetworksDeleted":"x"}']),
    ]
    found: list[tuple[str, list[str], Script]] = []
    for name, args, line, status, shapes in lines:
        bodies = list(WRONG_ROOTS)
        bodies += [("shape " + str(index), payload) for index, payload in enumerate(shapes)]
        for suffix, payload in bodies:
            found.append((name + " " + suffix, args, {line: [(status, JSON, payload)]}))
    return found


def ps_cases() -> list[tuple[str, list[str], Script]]:
    two = [{"Id": ID, "Status": "Exited (0) 1 second ago"}, {"Id": OTHER_ID, "Status": "Up 2 seconds"}]
    running = [{"Id": ID, "Status": "Up 2 seconds", "State": "running"}]
    return [
        ("ps label two", PS_LABEL_ARGS, {"GET /containers/json": [body(two)]}),
        ("ps label none", PS_LABEL_ARGS, {"GET /containers/json": [body([])]}),
        ("ps label null", PS_LABEL_ARGS, {"GET /containers/json": [body(None)]}),
        ("ps label failure", PS_LABEL_ARGS, {"GET /containers/json": [BOOM]}),
        ("ps label not json", PS_LABEL_ARGS, {"GET /containers/json": [(200, JSON, b"garbage")]}),
        ("ps running one", PS_RUNNING_ARGS, {"GET /containers/json": [body(running)]}),
        ("ps running none", PS_RUNNING_ARGS, {"GET /containers/json": [body([])]}),
        ("ps running failure", PS_RUNNING_ARGS, {"GET /containers/json": [BOOM]}),
        ("ps any exited", PS_ANY_ARGS, {"GET /containers/json": [body(two[:1])]}),
    ]


def network_cases() -> list[tuple[str, list[str], Script]]:
    found = [body(NETWORK_BODY)]
    return [
        ("prune two", PRUNE_ARGS, {"POST /networks/prune": [body({"NetworksDeleted": ["one", "two"]})]}),
        ("prune none", PRUNE_ARGS, {"POST /networks/prune": [body({"NetworksDeleted": None})]}),
        ("prune failure", PRUNE_ARGS, {"POST /networks/prune": [BOOM]}),
        (
            "network create",
            NETWORK_CREATE_ARGS,
            {"POST /networks/create": [body({"Id": NETWORK_ID, "Warning": ""}, 201)]},
        ),
        (
            "network create warning",
            NETWORK_CREATE_ARGS,
            {"POST /networks/create": [body({"Id": NETWORK_ID, "Warning": "careful"}, 201)]},
        ),
        (
            "network create conflict",
            NETWORK_CREATE_ARGS,
            {"POST /networks/create": [message(409, "network with name " + NETWORK + " already exists")]},
        ),
        ("network create failure", NETWORK_CREATE_ARGS, {"POST /networks/create": [BOOM]}),
        (
            "network rm",
            NETWORK_RM_ARGS,
            {"GET /networks/" + NETWORK: found, "DELETE /networks/" + NETWORK: [empty(204)]},
        ),
        (
            "network rm in use",
            NETWORK_RM_ARGS,
            {
                "GET /networks/" + NETWORK: found,
                "DELETE /networks/" + NETWORK: [
                    message(403, "error while removing network: network has active endpoints")
                ],
            },
        ),
        (
            "network rm failure",
            NETWORK_RM_ARGS,
            {"GET /networks/" + NETWORK: found, "DELETE /networks/" + NETWORK: [BOOM]},
        ),
        ("network rm lookup failure", NETWORK_RM_ARGS, {"GET /networks/" + NETWORK: [BOOM]}),
        (
            "network rm lookup failure then removed",
            NETWORK_RM_ARGS,
            {"GET /networks/" + NETWORK: [BOOM], "DELETE /networks/" + NETWORK: [empty(204)]},
        ),
        (
            "network rm lookup not json",
            NETWORK_RM_ARGS,
            {"GET /networks/" + NETWORK: [(200, JSON, b"garbage")], "DELETE /networks/" + NETWORK: [empty(204)]},
        ),
        (
            "network rm ingress",
            NETWORK_RM_ARGS,
            {
                "GET /networks/" + NETWORK: [body({**NETWORK_BODY, "Ingress": True})],
                "DELETE /networks/" + NETWORK: [empty(204)],
            },
        ),
        (
            "network rm missing",
            NETWORK_RM_ARGS,
            {
                "GET /networks/" + NETWORK: [message(404, "network " + NETWORK + " not found")],
                "DELETE /networks/" + NETWORK: [message(404, "network " + NETWORK + " not found")],
            },
        ),
    ]


def container_cases() -> list[tuple[str, list[str], Script]]:
    path = "/containers/" + ID
    return [
        (
            "rm conflict",
            RM_ARGS,
            {"DELETE " + path: [message(409, "removal of container " + ID + " is already in progress")]},
        ),
        ("rm failure", RM_ARGS, {"DELETE " + path: [BOOM]}),
        ("start", START_ARGS, {"POST " + path + "/start": [empty(204)]}),
        ("start already", START_ARGS, {"POST " + path + "/start": [empty(304)]}),
        ("start missing", START_ARGS, {"POST " + path + "/start": [NO_CONTAINER]}),
        ("start failure", START_ARGS, {"POST " + path + "/start": [BOOM]}),
        ("inspect", INSPECT_ARGS, {"GET " + path + "/json": [body(CONTAINER)]}),
        ("inspect missing", INSPECT_ARGS, {}),
        (
            "inspect missing as the engine answers",
            INSPECT_ARGS,
            {
                "GET " + path + "/json": [NO_CONTAINER],
                "GET /images/" + ID + "/json": [message(404, "No such image: " + ID)],
                "GET /networks/" + ID: [message(404, "network " + ID + " not found")],
                "GET /volumes/" + ID: [message(404, "get " + ID + ": no such volume")],
                "GET /info": [body({"Swarm": {"LocalNodeState": "inactive", "ControlAvailable": False}})],
                "GET /plugins/" + ID + "/json": [message(404, "plugin " + ID + " not found")],
            },
        ),
        ("inspect failure", INSPECT_ARGS, {"GET " + path + "/json": [BOOM]}),
        ("inspect not json", INSPECT_ARGS, {"GET " + path + "/json": [(200, JSON, b"garbage")]}),
    ]


def create_cases() -> list[tuple[str, list[str], Script]]:
    created = body({"Id": ID, "Warnings": []}, 201)
    missing = message(404, "No such image: " + IMAGE)
    pulled = (200, JSON, b'{"status":"Pulling from library/busybox","id":"1"}\n')
    return [
        ("create", CREATE_ARGS, {"POST /containers/create": [created]}),
        (
            "create warnings",
            CREATE_ARGS,
            {"POST /containers/create": [body({"Id": ID, "Warnings": ["one", "two"]}, 201)]},
        ),
        ("create null warnings", CREATE_ARGS, {"POST /containers/create": [body({"Id": ID, "Warnings": None}, 201)]}),
        (
            "create missing image",
            CREATE_ARGS,
            {"POST /containers/create": [missing, created], "POST /images/create": [pulled]},
        ),
        (
            "create missing image twice",
            CREATE_ARGS,
            {"POST /containers/create": [missing], "POST /images/create": [pulled]},
        ),
        (
            "create conflict",
            CREATE_ARGS,
            {"POST /containers/create": [message(409, 'Conflict. The container name "/x" is already in use')]},
        ),
        ("create failure", CREATE_ARGS, {"POST /containers/create": [BOOM]}),
        ("create not json", CREATE_ARGS, {"POST /containers/create": [(201, JSON, b"garbage")]}),
        (
            "create missing network",
            CREATE_ARGS,
            {
                "POST /containers/create": [message(404, "network " + NETWORK + " not found")],
                "POST /images/create": [pulled],
            },
        ),
        (
            "create missing image failed pull",
            CREATE_ARGS,
            {"POST /containers/create": [missing], "POST /images/create": [BOOM]},
        ),
        (
            "create missing image pull error",
            CREATE_ARGS,
            {
                "POST /containers/create": [missing],
                "POST /images/create": [(200, JSON, b'{"errorDetail":{"message":"denied"},"error":"denied"}\n')],
            },
        ),
        (
            "create missing untagged image",
            CREATE_ARGS[:-3] + ["busybox", "-f", "/dev/null"],
            {"POST /containers/create": [missing, created], "POST /images/create": [pulled]},
        ),
        (
            "create missing image id",
            CREATE_ARGS[:-3] + [ID, "-f", "/dev/null"],
            {"POST /containers/create": [message(404, "No such image: " + ID)]},
        ),
        (
            "create missing image digest",
            CREATE_ARGS[:-3] + ["busybox@sha256:" + ID, "-f", "/dev/null"],
            {"POST /containers/create": [missing, created], "POST /images/create": [pulled]},
        ),
        (
            "create environment shapes",
            CREATE_ARGS[:-3]
            + ["-e", "DUP=1", "-e", "DUP=2", "-e", CLI_VARIABLE, "-e", "UNSET_IN_CLI", "-e", "EMPTY="]
            + CREATE_ARGS[-3:],
            {"POST /containers/create": [created]},
        ),
        (
            "create escaped values",
            CREATE_ARGS[:-3] + ["--workdir", "/w" + ESCAPED, "-e", "ESCAPED=" + ESCAPED] + CREATE_ARGS[-3:],
            {"POST /containers/create": [created]},
        ),
        (
            "create escaped bind",
            CREATE_ARGS[:-3] + ["-v", "/h" + ESCAPED + ":/c" + ESCAPED + ":ro"] + CREATE_ARGS[-3:],
            {"POST /containers/create": [created]},
        ),
        ("create older engine", CREATE_ARGS, {"POST /containers/create": [created]}),
        ("create bad reference", CREATE_ARGS[:-3] + ["Busybox:1", "-f", "/dev/null"], {}),
        (
            "create missing digest form",
            CREATE_ARGS[:-3] + ["sha256:" + ID, "-f", "/dev/null"],
            {"POST /containers/create": [message(404, "No such image: sha256:" + ID)]},
        ),
    ] + familiar_cases()


# References the CLI names in its "Unable to find image" line, each in the
# familiar form after the default tag is added.
FAMILIAR = [
    "docker.io/library/busybox:1",
    "index.docker.io/busybox",
    "library/busybox",
    "user/app:2",
    "docker.io/library/a/b",
    "localhost:5000/app",
    "ghcr.io/owner/app:3",
    "busybox:1@sha256:" + ID,
]


def familiar_cases() -> list[tuple[str, list[str], Script]]:
    """A missing image for each reference, with a failed pull after it."""
    return [
        (
            "create missing image named " + reference,
            CREATE_ARGS[:-3] + [reference, "-f", "/dev/null"],
            {"POST /containers/create": [message(404, "No such image: x")], "POST /images/create": [BOOM]},
        )
        for reference in FAMILIAR
    ]


def logs_cases() -> list[tuple[str, list[str], Script]]:
    path = "/containers/" + ID
    tty = {**CONTAINER, "Config": {**CONTAINER["Config"], "Tty": True}}  # type: ignore[dict-item]
    mixed = frame(1, b"out one\n") + frame(2, b"err one\n") + frame(1, b"out two")
    return (
        [
            (
                "logs",
                LOGS_ARGS,
                {"GET " + path + "/json": [body(CONTAINER)], "GET " + path + "/logs": [(200, STREAM, mixed)]},
            ),
            (
                "logs tty",
                LOGS_ARGS,
                {"GET " + path + "/json": [body(tty)], "GET " + path + "/logs": [(200, RAW, b"raw out\n")]},
            ),
            ("logs missing", LOGS_ARGS, {"GET " + path + "/json": [NO_CONTAINER]}),
            ("logs failure", LOGS_ARGS, {"GET " + path + "/json": [body(CONTAINER)], "GET " + path + "/logs": [BOOM]}),
            (
                "logs other id",
                LOGS_ARGS,
                {
                    "GET " + path + "/json": [body({**CONTAINER, "Id": OTHER_ID})],
                    "GET /containers/" + OTHER_ID + "/logs": [(200, STREAM, frame(1, b"other\n"))],
                },
            ),
            (
                "logs missing at logs",
                LOGS_ARGS,
                {"GET " + path + "/json": [body(CONTAINER)], "GET " + path + "/logs": [NO_CONTAINER]},
            ),
            ("logs inspect failure", LOGS_ARGS, {"GET " + path + "/json": [BOOM]}),
        ]
        + logs_stream_cases()
        + logs_inspect_cases()
    )


# Multiplexed log streams the engine may send: (case suffix, body).
LOG_STREAMS = [
    ("empty", b""),
    ("stdin frame", frame(0, b"in\n")),
    ("empty frame", frame(1, b"") + frame(2, b"e\n")),
    ("system error", frame(1, b"before\n") + frame(3, b"boom") + frame(1, b"after\n")),
    ("unknown stream", frame(1, b"a\n") + frame(4, b"x") + frame(1, b"b\n")),
    ("cut header", frame(1, b"a\n") + b"\x01\x00\x00"),
    ("cut frame", frame(1, b"a\n") + frame(2, b"partial")[:-3]),
    ("padding bytes", bytes([1, 9, 9, 9, 0, 0, 0, 3]) + b"p\n\n"),
    ("no line break", frame(1, b"a") + frame(1, b"b") + frame(2, b"c")),
    ("binary", frame(1, b"\x00\xff\xfe\r\n")),
]


def logs_stream_cases() -> list[tuple[str, list[str], Script]]:
    path = "/containers/" + ID
    return [
        (
            "logs stream " + suffix,
            LOGS_ARGS,
            {"GET " + path + "/json": [body(CONTAINER)], "GET " + path + "/logs": [(200, STREAM, payload)]},
        )
        for suffix, payload in LOG_STREAMS
    ]


# Inspect answers of the wrong shape before a log request: (case suffix, body).
LOG_INSPECTS = [
    ("config null", b'{"Id":"' + ID.encode() + b'","Config":null}'),
    ("no config", b'{"Id":"' + ID.encode() + b'"}'),
    ("no id", b'{"Config":{"Tty":false}}'),
    ("empty id", b'{"Id":"","Config":{"Tty":false}}'),
    ("blank id", b'{"Id":" ","Config":{"Tty":false}}'),
    ("id number", b'{"Id":1,"Config":{"Tty":false}}'),
    ("tty text", b'{"Id":"' + ID.encode() + b'","Config":{"Tty":"yes"}}'),
    ("tty null", b'{"Id":"' + ID.encode() + b'","Config":{"Tty":null}}'),
    ("lower keys", b'{"id":"' + ID.encode() + b'","config":{"tty":true}}'),
    ("slash id", b'{"Id":"a/b","Config":{"Tty":false}}'),
    ("not json", b"garbage"),
    ("null body", b"null"),
]


def logs_inspect_cases() -> list[tuple[str, list[str], Script]]:
    path = "/containers/" + ID
    return [
        (
            "logs inspect " + suffix,
            LOGS_ARGS,
            {
                "GET " + path + "/json": [(200, JSON, payload)],
                "GET " + path + "/logs": [(200, STREAM, frame(1, b"x\n"))],
            },
        )
        for suffix, payload in LOG_INSPECTS
    ]


def exec_status(raw: bytes) -> Answer:
    """An exec inspect answer with `raw` as its exit code value."""
    return 200, JSON, b'{"ID":"' + EXEC_ID.encode() + b'","Running":false,"ExitCode":' + raw + b"}"


def exec_script(create: Answer | None = None, start: Answer | None = None, status: Answer | None = None) -> Script:
    """An exec that runs: the given answers replace the successful ones."""
    mixed = frame(1, b"out one\n") + frame(2, b"err one\n") + frame(1, b"out two")
    return {
        CONTAINER_JSON: [body(CONTAINER)],
        EXEC_CREATE: [create or body({"Id": EXEC_ID}, 201)],
        EXEC_START: [start or (101, STREAM, mixed)],
        EXEC_JSON: [status or exec_status(b"0")],
    }


# Exit code values an exec inspect answer may hold: (case suffix, raw value).
EXIT_CODES = [
    ("3", b"3"),
    ("256", b"256"),
    ("257", b"257"),
    ("minus one", b"-1"),
    ("past int32", b"2147483648"),
    ("past int64", b"9223372036854775808"),
    ("text", b'"3"'),
    ("fraction", b"3.5"),
    ("null", b"null"),
]
# Exec create answers of each shape: (case suffix, body).
EXEC_IDS = [
    ("empty", b'{"Id":""}'),
    ("blank", b'{"Id":" "}'),
    ("padded", b'{"Id":" ' + EXEC_ID.encode() + b'"}'),
    ("slash", b'{"Id":"a/b"}'),
    ("number", b'{"Id":1}'),
    ("null", b'{"Id":null}'),
    ("missing", b"{}"),
    ("lower key", b'{"id":"' + EXEC_ID.encode() + b'"}'),
    ("not json", b"garbage"),
    ("wrong root", b"[]"),
    ("empty body", b""),
]
# Answers to the exec start other than a switch: (case suffix, answer).
START_REFUSALS = [
    ("200", body({})),
    ("404", message(404, "No such exec instance: " + EXEC_ID)),
    ("409", message(409, "container " + ID + " is paused, unpause the container before exec")),
    ("500", BOOM),
]


def exec_cases() -> list[tuple[str, list[str], Script]]:
    other = {
        **exec_script(),
        CONTAINER_JSON: [body({**CONTAINER, "Id": OTHER_ID})],
        "POST /containers/" + OTHER_ID + "/exec": [body({"Id": EXEC_ID}, 201)],
    }
    running = (200, JSON, b'{"ID":"' + EXEC_ID.encode() + b'","Running":true,"ExitCode":null}')
    return (
        [
            ("exec", EXEC_ARGS, exec_script()),
            ("exec missing", EXEC_ARGS, {CONTAINER_JSON: [NO_CONTAINER]}),
            ("exec inspect failure", EXEC_ARGS, {CONTAINER_JSON: [BOOM]}),
            ("exec not running", EXEC_ARGS, exec_script(create=message(409, "container " + ID + " is not running"))),
            ("exec create failure", EXEC_ARGS, exec_script(create=BOOM)),
            ("exec other id", EXEC_ARGS, other),
            ("exec raw stream", EXEC_ARGS, exec_script(start=(101, RAW, frame(1, b"raw\n")))),
            ("exec stream with head", EXEC_ARGS, exec_script()),
            ("exec status failure", EXEC_ARGS, exec_script(status=BOOM)),
            ("exec status missing", EXEC_ARGS, exec_script(status=message(404, "No such exec instance: " + EXEC_ID))),
            ("exec status not json", EXEC_ARGS, exec_script(status=(200, JSON, b"garbage"))),
            ("exec status no code", EXEC_ARGS, exec_script(status=(200, JSON, b'{"Running":false}'))),
            ("exec still running", EXEC_ARGS, exec_script(status=running)),
            ("exec env empty name", ["exec", "-i", "-e", "B=2", "-e", "=x", ID, "sh"], exec_script()),
            ("exec env repeated", ["exec", "-i", "-e", "A=1", "-e", "B=2", "-e", "A=3", ID, "sh"], exec_script()),
            # The runner's release check (StepHost.cs:185-189): no options.
            ("exec plain", ["exec", ID, "sh", "-c", "cat /etc/*release | grep ^ID"], exec_script()),
            ("exec inspect not json", EXEC_ARGS, {CONTAINER_JSON: [(200, JSON, b"garbage")]}),
            ("exec status wrong root", EXEC_ARGS, exec_script(status=(200, JSON, b"[]"))),
            ("exec status empty body", EXEC_ARGS, exec_script(status=(200, JSON, b""))),
            ("exec status null later", EXEC_ARGS, exec_script(status=(200, JSON, b'{"ExitCode":3,"exitcode":null}'))),
            ("exec status later key", EXEC_ARGS, exec_script(status=(200, JSON, b'{"exitcode":3,"ExitCode":5}'))),
        ]
        + [("exec exit " + name, EXEC_ARGS, exec_script(status=exec_status(raw))) for name, raw in EXIT_CODES]
        + [("exec id " + name, EXEC_ARGS, exec_script(create=(201, JSON, raw))) for name, raw in EXEC_IDS]
        + [("exec start " + name, EXEC_ARGS, exec_script(start=answer)) for name, answer in START_REFUSALS]
        + [("exec stream " + name, EXEC_ARGS, exec_script(start=(101, STREAM, raw))) for name, raw in LOG_STREAMS]
    )


def cases() -> list[tuple[str, list[str], Script]]:
    return (
        version_cases()
        + ps_cases()
        + network_cases()
        + container_cases()
        + create_cases()
        + logs_cases()
        + exec_cases()
        + shape_cases()
    )


class CmdDaemon(Daemon):
    """Records each request and answers it from the server's script."""

    def do_DELETE(self) -> None:  # noqa: N802
        self.answer(with_body=True)

    def answer(self, with_body: bool) -> None:
        length = int(self.headers.get("Content-Length") or 0)
        sent = self.rfile.read(length) if length else b""
        url = urllib.parse.urlsplit(self.path)
        server: CmdServer = self.server  # type: ignore[assignment]
        given = server.next_answer(self.command + " " + VERSION_PREFIX.sub("", url.path))
        server.requests.append(
            {
                "method": self.command,
                "path": url.path,
                "query": urllib.parse.parse_qsl(url.query, keep_blank_values=True),
                "content_type": self.headers.get("Content-Type"),
                "body": base64.b64encode(sent).decode("ascii"),
                "answer": encode(given),
            }
        )
        status, content_type, payload = given
        if status == 101:
            self.switch(content_type, payload, server.requests[-1])
            return
        self.send_response(status)
        self.send_header("Api-Version", server.ping_version)
        if content_type:
            self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        if with_body:
            self.wfile.write(payload)

    def switch(self, content_type: str, stream: bytes, request: dict[str, object]) -> None:
        """Switches the connection as the engine does for an exec, writes the stream and closes."""
        server: CmdServer = self.server  # type: ignore[assignment]
        head = (
            "HTTP/1.1 101 UPGRADED\r\n"
            f"Content-Type: {content_type}\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n"
            f"Api-Version: {server.ping_version}\r\n\r\n"
        ).encode()
        together = server.case in WITH_HEAD
        self.wfile.write(head + stream if together else head)
        sent, closed = self.client_input()
        request["client_sent"] = base64.b64encode(sent).decode("ascii")
        request["client_closed"] = closed
        if not together:
            self.wfile.write(stream)
        self.connection.shutdown(socket.SHUT_WR)
        self.close_connection = True

    def client_input(self) -> tuple[bytes, bool]:
        """What the client wrote after the switch, and whether it closed its side within EOF_WAIT.

        The client writes nothing before the switch answer, so the request
        reader holds no bytes of it.
        """
        sent = b""
        deadline = time.monotonic() + EOF_WAIT
        while (left := deadline - time.monotonic()) > 0:
            ready, _, _ = select.select([self.connection], [], [], left)
            if not ready:
                break
            chunk = self.connection.recv(4096)
            if not chunk:
                return sent, True
            sent += chunk
        return sent, False


class CmdServer(Server):
    script: Script = {}
    given: dict[str, int] = {}
    ping_version: str = API_VERSION
    case: str = ""

    def next_answer(self, line: str) -> Answer:
        """The next scripted answer for a request line; the last one repeats."""
        method, path = line.split(" ", 1)
        if path == "/_ping":
            return 200, "text/plain; charset=utf-8", b"OK"
        if line == "GET /version" and line not in self.script:
            return body(SERVER_VERSION)
        answers = self.script.get(line) or self.script.get("GET " + path if method == "HEAD" else line)
        if not answers:
            return message(404, "page not found")
        count = self.given.get(line, 0)
        self.given[line] = count + 1
        return answers[min(count, len(answers) - 1)]


def encode(answer: Answer) -> dict[str, object]:
    status, content_type, payload = answer
    return {"status": status, "content_type": content_type, "body": base64.b64encode(payload).decode("ascii")}


def record(server: CmdServer, env: dict[str, str], case: tuple[str, list[str], Script]) -> dict[str, object]:
    name, args, script = case
    server.requests = []
    server.script = script
    server.given = {}
    server.case = name
    server.ping_version = PING_VERSIONS.get(name, API_VERSION)
    done = subprocess.run(
        ["docker", *args], env=env, capture_output=True, stdin=subprocess.DEVNULL, timeout=60, check=False
    )
    return {
        "case": name,
        "args": args,
        "api_version": server.ping_version,
        "answers": {line: [encode(answer) for answer in answers] for line, answers in script.items()},
        "requests": server.requests,
        "stdout": base64.b64encode(done.stdout).decode("ascii"),
        "stderr": base64.b64encode(done.stderr).decode("ascii"),
        "code": done.returncode,
    }


def main(output: str) -> None:
    with tempfile.TemporaryDirectory() as work, open(output, "x", encoding="utf-8") as file:
        socket_path = os.path.join(work, "docker.sock")
        config = os.path.join(work, "config")
        os.mkdir(config, 0o700)
        server = CmdServer(socket_path, CmdDaemon)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        cli_env = {CLI_VARIABLE: CLI_VALUE, CLI_EMPTY: ""}
        env = {**client_env(socket_path, config), **cli_env}
        line = {**client_line(server, env), "socket": socket_path, "cli_env": cli_env}
        file.write(json.dumps(line) + "\n")
        for case in cases():
            file.write(json.dumps(record(server, env, case)) + "\n")
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
