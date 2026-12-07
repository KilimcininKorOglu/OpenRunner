"""Tests for export_mitm.py.

Requirement source: the exporter and rawio.read_jsonl share one record format,
so every exported record must build a rawio.Exchange; bodies must survive the
export without loss (binary bodies as a base64 string); a flow that never got
a response must still be exported with no status; websocket text frames are
kept and binary frames are only marked, because the scrubber reads text.
"""

import base64
import unittest

from mitmproxy.test import tflow

import export_mitm
from rawio import Exchange


class ToRecordTest(unittest.TestCase):
    def test_record_builds_a_raw_exchange(self) -> None:
        record = export_mitm.to_record("official", 7, tflow.tflow(resp=True))
        exchange = Exchange(**record)
        self.assertEqual((exchange.client, exchange.seq, exchange.status), ("official", 7, 200))

    def test_binary_body_is_kept_as_base64(self) -> None:
        flow = tflow.tflow(resp=True)
        payload = b"\xff\xfe\x00binary"
        flow.request.raw_content = payload
        record = export_mitm.to_record("official", 0, flow)
        self.assertTrue(record["request_body"].startswith("base64:"))
        self.assertEqual(base64.b64decode(record["request_body"][len("base64:") :]), payload)

    def test_flow_without_response_has_no_status(self) -> None:
        record = export_mitm.to_record("official", 0, tflow.tflow(err=True))
        self.assertIsNone(record["status"])
        self.assertIsNone(record["response_body"])
        self.assertEqual(record["response_headers"], {})

    def test_websocket_text_frames_are_kept_and_binary_frames_marked(self) -> None:
        flow = tflow.twebsocketflow()
        if flow.websocket is None:
            raise AssertionError("test flow has no websocket data")
        record = export_mitm.to_record("official", 0, flow)
        expected = [m.text if m.is_text else "binary" for m in flow.websocket.messages]
        self.assertEqual(record["websocket_messages"], expected)
        self.assertIn("binary", record["websocket_messages"])


if __name__ == "__main__":
    unittest.main()
