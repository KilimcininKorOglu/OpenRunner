"""mitmproxy addon that exports every captured flow as one raw JSON line.

It runs inside mitmdump's own Python, so it does not import the other modules
of this directory. The record keys match rawio.Exchange.

Usage:
    mitmdump -n -r FLOWS -s export_mitm.py \
        --set export_path=OUT.jsonl --set export_client=official
"""

import base64
import json
import os
import tempfile

from mitmproxy import ctx, http


def body_text(raw):
    """Return the body as text, or as base64 with a prefix when it is not UTF-8."""
    if not raw:
        return None
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return "base64:" + base64.b64encode(raw).decode("ascii")


def to_record(client, seq, flow):
    """Convert one flow to a raw exchange record."""
    response = flow.response
    record = {
        "client": client,
        "seq": seq,
        "method": flow.request.method,
        "url": flow.request.pretty_url,
        "request_headers": dict(flow.request.headers.items()),
        "request_body": body_text(flow.request.raw_content),
        "status": response.status_code if response else None,
        "response_headers": dict(response.headers.items()) if response else {},
        "response_body": body_text(response.raw_content) if response else None,
        "websocket_messages": [],
    }
    if flow.websocket:
        record["websocket_messages"] = [m.text if m.is_text else "binary" for m in flow.websocket.messages]
    return record


class Exporter:
    """Collect flows during the read and write them once at shutdown."""

    def __init__(self):
        self.flows = {}

    def load(self, loader):
        loader.add_option("export_path", str, "", "Output JSON Lines path")
        loader.add_option("export_client", str, "official", "Client name stored in each record")

    def response(self, flow: http.HTTPFlow):
        self.flows.setdefault(flow.id, flow)

    def error(self, flow: http.HTTPFlow):
        self.flows.setdefault(flow.id, flow)

    def done(self):
        path = ctx.options.export_path
        if not path:
            raise ValueError("export_path is required")
        client = ctx.options.export_client
        lines = [json.dumps(to_record(client, n, f), ensure_ascii=False) for n, f in enumerate(self.flows.values())]
        directory = os.path.dirname(os.path.abspath(path))
        fd, tmp = tempfile.mkstemp(dir=directory, prefix=".tmp-")
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write("\n".join(lines) + "\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.chmod(tmp, 0o600)
            os.replace(tmp, path)
        except BaseException:
            os.unlink(tmp)
            raise


addons = [Exporter()]
