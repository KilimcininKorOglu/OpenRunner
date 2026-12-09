"""Turn raw capture records into public protocol fixtures.

Every value is replaced unless a keep-list names it. Replacements are
deterministic: an HMAC with a private salt maps the same real value to the
same fake value in every fixture, so tests can follow ids across exchanges,
and nobody without the salt can map a fake value back.

Usage:
    python3 scrub.py SALT_FILE OUT_DIR CLIENT=COMMIT_SHA RAW.jsonl [RAW.jsonl ...]
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
import re
import sys
from pathlib import Path
from urllib.parse import parse_qsl, quote, urlencode, urlsplit, urlunsplit

from rawio import Exchange, atomic_write_text, read_jsonl

PUBLIC_HOSTS = {
    "api.github.com",
    "github.com",
    "codeload.github.com",
    "broker.actions.githubusercontent.com",
    "token.actions.githubusercontent.com",
    "tokenghub.actions.githubusercontent.com",
    "run.actions.githubusercontent.com",
    "launch.actions.githubusercontent.com",
    "results-receiver.actions.githubusercontent.com",
}
PUBLIC_HOST_PATTERNS = (
    re.compile(r"^run-actions-\d+-azure-[a-z0-9]+\.actions\.githubusercontent\.com$"),
    re.compile(r"^pipelines[a-z0-9]+\.actions\.githubusercontent\.com$"),
)
BLOB_HOST = re.compile(r"\.blob\.core\.windows\.net$")

KEEP_STRING_KEYS = {
    "$type",
    "architecture",
    "blob_storage_type",
    "client_assertion_type",
    "conclusion",
    # Step fields the runner reads (StepsRunner.cs:217-228, ExecutionContext.cs:700-714);
    # their values are workflow text of the capture workflows.
    "condition",
    "contextName",
    "deploymentType",
    "errorKind",
    "errorMessage",
    "expr",
    "grant_type",
    "jobDisplayName",
    "jobName",
    "k",
    "lit",
    "message",
    "messageType",
    "os",
    "provisioningState",
    "result",
    "runner_event",
    "scheme",
    "Scheme",
    "serviceType",
    # The upload limit the runner compares with a step summary's size (ResultsHttpClient.cs:409);
    # the results service sends it as a string.
    "soft_size_limit",
    # The service that wrote an error body; the runner compares it
    # (BrokerHttpClient.cs:292).
    "source",
    "status",
    "token_schema",
    "token_type",
    "type",
    "typeKey",
}
KEEP_INT_KEYS = {
    "change_order",
    "col",
    "conclusion",
    "count",
    "currentParallelism",
    # Annotation positions in the capture workflows (RSWebApi/Contracts/Annotation.cs).
    "endColumn",
    "endLine",
    "expires_in",
    "file",
    "line",
    "line_count",
    "maxParallelism",
    "number",
    "startColumn",
    # The step log line of the first line of a live feed frame (ExecutionContext.cs:1105),
    # and the first line of an annotation.
    "startLine",
    "status",
    "statusCode",
    "stepNumber",
    "t",
    "type",
}
KEEP_HEADERS = {
    "accept",
    "connection",
    "content-type",
    "if-none-match",
    "sec-websocket-version",
    "upgrade",
    "x-ms-blob-content-type",
    "x-ms-blob-type",
    "x-ms-return-client-request-id",
    "x-ms-version",
}
# Headers whose value is an id the client made up: the shape stays, the value does not.
UUID_HEADERS = {"x-ms-client-request-id"}
KEEP_QUERY = {
    "api-version",
    "architecture",
    "comp",
    "connectOptions",
    "disableUpdate",
    "includeCapabilities",
    "lastChangeId",
    "lastChangeId64",
    "os",
    "poolType",
    "runnerVersion",
    "seal",
    "sp",
    "sr",
    "status",
    "sv",
}
KEEP_PATH_SEGMENTS = {
    "_apis",
    "_dns",
    "_ws",
    "acknowledge",
    "acquirejob",
    "actions",
    "agents",
    "build",
    "completejob",
    "connectionData",
    "distributedtask",
    "health",
    "ingest.sock",
    "jobs",
    "message",
    "oauth2",
    "ping.sock",
    "pools",
    "ready",
    "registration-token",
    "remove-token",
    "renewjob",
    "runner-registration",
    "runnerresolve",
    "runners",
    "session",
    "token",
    "twirp",
    "zen",
    "results.services.receiver.Receiver",
    "github.actions.results.api.v1.WorkflowStepUpdateService",
    "CreateJobLogsMetadata",
    "CreateStepLogsMetadata",
    "CreateStepSummaryMetadata",
    "GetJobLogsSignedBlobURL",
    "GetStepLogsSignedBlobURL",
    "GetStepSummarySignedBlobURL",
    "WorkflowStepsUpdate",
}
UUID_TEXT = r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
UUID = re.compile(rf"^{UUID_TEXT}$")
UUID_ANYWHERE = re.compile(UUID_TEXT)
VARIANT_KEYS = ("errorKind", "jobDisplayName", "messageType")
JWT = re.compile(r"^[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*$")
# "<" and ">" are outside the base64url alphabet, so a scrubbed token is never a valid JWT
# and secret scanners do not report it.
SIGNATURE_REMOVED = "<signature-removed>"
# Secret scanners report any long value after these key names, so a JWT under them is summarized.
CREDENTIAL_KEYS = frozenset({"token", "secret", "password", "passwd", "api_key", "api-key", "apikey"})
EMAIL = re.compile(r"^[^@\s]+@[^@\s]+\.[a-z]{2,}$", re.I)
EMPTY_GUID = "00000000-0000-0000-0000-000000000000"


class Faker:
    """Deterministic, salted replacement values."""

    def __init__(self, salt: bytes) -> None:
        if len(salt) < 16:
            raise ValueError("salt must be at least 16 bytes")
        self._salt = salt

    def digest(self, value: str) -> str:
        return hmac.new(self._salt, value.encode("utf-8"), hashlib.sha256).hexdigest()

    def text(self, value: str) -> str:
        return "example-" + self.digest(value)[:12]

    def uuid(self, value: str) -> str:
        # Guid.Empty identifies nothing: a new session request carries it
        # (BrokerMessageListener.cs:107-110, TaskAgentSession.SessionId).
        if value == EMPTY_GUID:
            return value
        d = self.digest(value)
        return f"{d[:8]}-{d[8:12]}-4{d[13:16]}-8{d[17:20]}-{d[20:32]}"

    def number(self, value: int) -> int:
        # 0 identifies nothing: the protocol uses it for "any pool" and "no id yet"
        # (RunnerServer.cs GetAgentsAsync(0, name), DeleteAgentAsync(0, id)).
        if value == 0:
            return 0
        width = max(len(str(abs(value))), 1)
        fake = int(self.digest(str(value))[:15], 16) % (10**width)
        return max(fake, 10 ** (width - 1))


class Scrubber:
    """Apply the keep-list rules to URLs, headers and bodies."""

    def __init__(self, faker: Faker) -> None:
        self.faker = faker

    def url(self, url: str) -> str:
        parts = urlsplit(url)
        host = self._host(parts.hostname or "")
        path = "/".join(self._segment(s) for s in parts.path.split("/"))
        query = urlencode([(k, v if k in KEEP_QUERY else self.faker.text(v)) for k, v in parse_qsl(parts.query)])
        return urlunsplit((parts.scheme, host, path, query, ""))

    def _host(self, host: str) -> str:
        if host in PUBLIC_HOSTS or any(p.match(host) for p in PUBLIC_HOST_PATTERNS):
            return host
        if BLOB_HOST.search(host):
            return "example.blob.core.windows.net"
        return "example.com"

    def _segment(self, segment: str) -> str:
        if not segment or segment in KEEP_PATH_SEGMENTS:
            return segment
        if segment.isdigit():
            return str(self.faker.number(int(segment)))
        if UUID.match(segment):
            return self.faker.uuid(segment)
        return quote(self.faker.text(segment))

    def headers(self, headers: dict[str, str]) -> dict[str, str]:
        kept: dict[str, str] = {}
        for name, value in headers.items():
            lower = name.lower()
            if lower == "authorization":
                kept[name] = value.split(" ", 1)[0] + " <redacted>"
            elif lower == "user-agent":
                kept[name] = self.user_agent(value)
            elif lower in KEEP_HEADERS or (lower == "content-length" and value == "0"):
                kept[name] = value
            elif lower in UUID_HEADERS and UUID.match(value):
                kept[name] = self.faker.uuid(value)
        return kept

    def user_agent(self, value: str) -> str:
        """Keep the first product and replace every UUID inside it."""
        product = value.split(" ", 1)[0]
        return UUID_ANYWHERE.sub(lambda m: self.faker.uuid(m.group(0)), product)

    def body(self, body: str | None, content_type: str) -> object:
        if body is None:
            return None
        if "x-www-form-urlencoded" in content_type:
            return {k: self._form_value(k, v) for k, v in parse_qsl(body, keep_blank_values=True)}
        try:
            return self.value("", json.loads(body))
        except ValueError:
            return f"<redacted non-json body, {len(body)} chars>"

    def _form_value(self, key: str, value: str) -> str:
        if key in ("grant_type", "client_assertion_type"):
            return value
        if key == "client_assertion":
            return self.jwt(value)
        return self.faker.text(value)

    def value(self, key: str, value: object) -> object:
        if isinstance(value, list):
            return [self.value(key, item) for item in value]
        if isinstance(value, dict):
            return {k: self.value(k, v) for k, v in value.items()}
        return self.scalar(key, value)

    def scalar(self, key: str, value: object) -> object:
        if isinstance(value, bool) or value is None or isinstance(value, float):
            return value
        if isinstance(value, int):
            return value if key in KEEP_INT_KEYS else self.faker.number(value)
        if isinstance(value, str):
            return self.string(key, value)
        raise TypeError(f"unexpected JSON type {type(value).__name__}")

    def string(self, key: str, value: str) -> str:
        if value.startswith(("https://", "http://", "wss://")):
            return self.url(value)
        nested = _json_container(value)
        if nested is not None:
            return json.dumps(self.value(key, nested), separators=(",", ":"))
        if JWT.match(value):
            return jwt_summary(value) if key.lower() in CREDENTIAL_KEYS else self.jwt(value)
        if key in KEEP_STRING_KEYS:
            return value
        if UUID.match(value):
            return self.faker.uuid(value)
        if EMAIL.match(value):
            return "user@example.com"
        return self.faker.text(value)

    def jwt(self, token: str) -> str:
        kept_header, claim_data = _jwt_parts(token)
        fake_claims = {k: (v if k in ("exp", "nbf") else self.value(k, v)) for k, v in claim_data.items()}
        return f"{_b64(kept_header)}.{_b64(fake_claims)}.{SIGNATURE_REMOVED}"


def jwt_summary(token: str) -> str:
    """Describe a JWT by its algorithm and claim names, with spaces so no secret scanner reads it as a value."""
    kept_header, claim_data = _jwt_parts(token)
    return f"<jwt alg={kept_header.get('alg', '')} claims={','.join(sorted(claim_data))}>"


def _jwt_parts(token: str) -> tuple[dict[str, object], dict[str, object]]:
    head, _, rest = token.partition(".")
    header = _b64json(head) or {}
    kept_header = {k: v for k, v in header.items() if k in ("alg", "typ")}
    return kept_header, _b64json(rest.partition(".")[0]) or {}


def _json_container(value: str) -> object | None:
    text = value.strip()
    if not text.startswith(("{", "[")):
        return None
    try:
        parsed = json.loads(text)
    except ValueError:
        return None
    return parsed if isinstance(parsed, (dict, list)) else None


def _b64json(segment: str) -> dict[str, object] | None:
    try:
        data = json.loads(base64.urlsafe_b64decode(segment + "=" * (-len(segment) % 4)))
    except ValueError:
        return None
    return data if isinstance(data, dict) else None


def _b64(data: dict[str, object]) -> str:
    raw = json.dumps(data, separators=(",", ":")).encode("utf-8")
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def scrub_exchange(scrubber: Scrubber, exchange: Exchange, commit: str) -> dict[str, object]:
    """Return the public fixture document for one exchange."""
    req_type = exchange.request_headers.get("Content-Type", exchange.request_headers.get("content-type", ""))
    resp_type = exchange.response_headers.get("Content-Type", exchange.response_headers.get("content-type", ""))
    return {
        "source": {"client": exchange.client, "commit": commit},
        "request": {
            "method": exchange.method,
            "url": scrubber.url(exchange.url),
            "headers": scrubber.headers(exchange.request_headers),
            "body": scrubber.body(exchange.request_body, req_type),
        },
        "response": {
            "status": exchange.status,
            "headers": scrubber.headers(exchange.response_headers),
            "body": scrubber.body(exchange.response_body, resp_type),
        },
        "websocket_messages": [scrubber.body(m, "application/json") for m in exchange.websocket_messages],
    }


def fixture_name(exchange: Exchange) -> str:
    """Name a fixture after its method, endpoint, status and message variant."""
    path = urlsplit(exchange.url).path
    words = [s for s in path.split("/") if s in KEEP_PATH_SEGMENTS]
    slug = "-".join(w.strip("_").replace(".", "-") for w in words) or "root"
    name = f"{exchange.method.lower()}-{slug}-{exchange.status or 'none'}"
    variant = _variant(exchange)
    return f"{name}-{variant}" if variant else name


def _variant(exchange: Exchange) -> str:
    """Return the blob operation, else the first of errorKind, jobDisplayName and messageType in the response."""
    blob = _blob_operation(exchange)
    if blob:
        return blob
    body = exchange.response_body or ""
    for key in VARIANT_KEYS:
        found = re.search(rf'"{key}"\s*:\s*"([A-Za-z0-9_-]+)"', body)
        if found:
            return found.group(1)
    return ""


def _blob_operation(exchange: Exchange) -> str:
    """Name a blob request that is not a BlockBlob PUT: its comp query, or the create of an append blob.

    All of them go to the same signed URL (ResultsHttpClient.cs:424-451).
    """
    comp = dict(parse_qsl(urlsplit(exchange.url).query)).get("comp", "")
    if comp:
        return comp
    headers = {k.lower(): v for k, v in exchange.request_headers.items()}
    return "appendblob" if headers.get("x-ms-blob-type") == "AppendBlob" else ""


def build_fixtures(scrubber: Scrubber, exchanges: list[Exchange], commits: dict[str, str], out: Path) -> int:
    """Write one fixture per client and name; return the number written."""
    written: set[str] = set()
    for exchange in exchanges:
        relative = f"{exchange.client}/{fixture_name(exchange)}.json"
        if relative in written:
            continue
        doc = scrub_exchange(scrubber, exchange, commits[exchange.client])
        atomic_write_text(out / relative, json.dumps(doc, indent=2, ensure_ascii=False) + "\n", mode=0o644)
        written.add(relative)
    return len(written)


def main(argv: list[str]) -> int:
    if len(argv) < 5:
        print(__doc__, file=sys.stderr)
        return 2
    salt = Path(argv[1]).read_bytes().strip()
    client, _, commit = argv[3].partition("=")
    if not commit:
        print("CLIENT=COMMIT_SHA is required", file=sys.stderr)
        return 2
    exchanges = [e for name in argv[4:] for e in read_jsonl(Path(name))]
    others = sorted({e.client for e in exchanges if e.client != client})
    if others:
        print(f"records from other clients {others}; scrub one client per run", file=sys.stderr)
        return 2
    count = build_fixtures(Scrubber(Faker(salt)), exchanges, {client: commit}, Path(argv[2]))
    print(f"wrote {count} fixtures for {client}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
