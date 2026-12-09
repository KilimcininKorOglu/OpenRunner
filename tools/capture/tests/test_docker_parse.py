"""Tests for docker_parse.py.

Requirement source: HTTP/1.1 message framing (RFC 9112: Content-Length,
chunked transfer coding, a 101 answer hands the connection to the new
protocol) and the Docker API answer kinds (a JSON value, a stream of JSON
values for an image pull). The fixtures must list the exchanges in the order
the client sent them, across connections.
"""

import base64
import json
import tempfile
import unittest
from pathlib import Path

import docker_parse


def entry(connection: int, direction: str, data: bytes) -> str:
    return json.dumps({"conn": connection, "dir": direction, "data": base64.b64encode(data).decode("ascii")})


PING = b"HEAD /_ping HTTP/1.1\r\nHost: docker\r\n\r\n"
PING_OK = b"HTTP/1.1 200 OK\r\nApi-Version: 1.57\r\nContent-Length: 2\r\n\r\n"
VERSION = b"GET /v1.57/version HTTP/1.1\r\nHost: docker\r\nUser-Agent: Docker-Client/0\r\n\r\n"
VERSION_OK = b'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 18\r\n\r\n{"ApiVersion":"1"}'


class FramingTest(unittest.TestCase):
    def test_chunked_body_is_joined_and_the_rest_is_returned(self) -> None:
        body, rest = docker_parse.dechunk(b"4\r\nWiki\r\n5;ext=1\r\npedia\r\n0\r\n\r\nNEXT")
        self.assertEqual(body, b"Wikipedia")
        self.assertEqual(rest, b"NEXT")

    def test_chunked_body_cut_before_its_last_chunk_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            docker_parse.dechunk(b"4\r\nWiki\r\n")

    def test_message_without_end_of_headers_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            docker_parse.split_head(b"GET / HTTP/1.1\r\nHost: docker\r\n")

    def test_content_length_ends_the_body(self) -> None:
        response, rest = docker_parse.parse_response(VERSION_OK + b"HTTP/1.1 204", "GET")
        self.assertEqual(response["body"], {"ApiVersion": "1"})
        self.assertEqual(rest, b"HTTP/1.1 204")

    def test_head_answer_has_no_body(self) -> None:
        response, rest = docker_parse.parse_response(PING_OK + b"OK", "HEAD")
        self.assertIsNone(response["body"])
        self.assertEqual(rest, b"OK")


class BodyTest(unittest.TestCase):
    def test_json_lines_become_a_stream(self) -> None:
        body = b'{"status":"Pulling"}\r\n{"status":"Done"}\r\n'
        self.assertEqual(docker_parse.decode_body(body), {"stream": [{"status": "Pulling"}, {"status": "Done"}]})

    def test_other_text_is_kept_as_text(self) -> None:
        self.assertEqual(docker_parse.decode_body(b"OK"), {"text": "OK"})

    def test_empty_body_is_none(self) -> None:
        self.assertIsNone(docker_parse.decode_body(b""))


class ExchangeTest(unittest.TestCase):
    def recording(self, *entries: str) -> Path:
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        path = directory / "recording.jsonl"
        path.write_text("\n".join(entries) + "\n", encoding="utf-8")
        return path

    def test_exchanges_follow_the_order_of_the_requests_across_connections(self) -> None:
        path = self.recording(
            entry(1, "request", PING),
            entry(1, "response", PING_OK + b"OK"),
            entry(2, "request", PING),
            entry(2, "response", PING_OK + b"OK"),
            entry(1, "request", VERSION),
            entry(1, "response", VERSION_OK),
        )
        order = [(line["conn"], line["request"]["path"]) for line in map(json.loads, docker_parse.exchange_lines(path))]
        self.assertEqual(order, [(1, "/_ping"), (2, "/_ping"), (1, "/v1.57/version")])

    def test_only_the_kept_headers_stay(self) -> None:
        path = self.recording(entry(1, "request", VERSION), entry(1, "response", VERSION_OK))
        (line,) = map(json.loads, docker_parse.exchange_lines(path))
        self.assertEqual(line["request"]["headers"], {})
        self.assertEqual(line["response"]["headers"], {"content-type": "application/json"})

    def test_query_keeps_order_and_blank_values(self) -> None:
        request = b"GET /v1.57/containers/json?all=1&filters=%7B%7D&x= HTTP/1.1\r\n\r\n"
        parsed, _ = docker_parse.parse_request(request)
        self.assertEqual(parsed["query"], [("all", "1"), ("filters", "{}"), ("x", "")])

    def test_bytes_after_an_upgrade_are_kept_per_direction(self) -> None:
        start = b"POST /v1.57/exec/e/start HTTP/1.1\r\nContent-Length: 2\r\nUpgrade: tcp\r\n\r\n{}"
        upgraded = b"HTTP/1.1 101 UPGRADED\r\nUpgrade: tcp\r\nConnection: Upgrade\r\n\r\n"
        frame = b"\x01\x00\x00\x00\x00\x00\x00\x04out\n"
        path = self.recording(
            entry(1, "request", start),
            entry(1, "response", upgraded + frame),
            entry(1, "request", b"input"),
        )
        (line,) = map(json.loads, docker_parse.exchange_lines(path))
        self.assertEqual(base64.b64decode(line["response"]["upgraded"]), frame)
        self.assertEqual(base64.b64decode(line["request"]["upgraded"]), b"input")
        self.assertEqual(line["response"]["headers"], {"connection": "Upgrade", "upgrade": "tcp"})


class CommandTest(unittest.TestCase):
    def test_each_command_keeps_arguments_output_and_exit_code(self) -> None:
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (directory / "01.args").write_text("docker\nnetwork\nrm\nnet\n", encoding="utf-8")
        (directory / "01.out").write_text("", encoding="utf-8")
        (directory / "01.err").write_text("Error response from daemon\n", encoding="utf-8")
        (directory / "01.code").write_text("1\n", encoding="utf-8")
        (line,) = map(json.loads, docker_parse.command_lines(directory))
        expected = {
            "step": 1,
            "args": ["docker", "network", "rm", "net"],
            "stdout": "",
            "stderr": "Error response from daemon\n",
            "code": 1,
        }
        self.assertEqual(line, expected)


if __name__ == "__main__":
    unittest.main()
