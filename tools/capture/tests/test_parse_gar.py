"""Tests for parse_gar.py.

Requirement source: the github-act-runner trace format printed by
protocol/connection.go (commit c934667526f602e5732e7072fcd53b36cf044e37,
lines 178-184 and 263-300): a "Request started" block with request headers
and body, then a "Request finished <status>" block with response headers and
body, each body between backticks.
"""

import unittest

from parse_gar import parse_headers, parse_trace

TRACE = (
    "Http POST Request started https://broker.actions.githubusercontent.com/session\n"
    "Headers:\n"
    "Authorization: bearer aaa\n"
    "Content-Type: application/json\n"
    "\n"
    'Body: `{"sessionId":""}`\n'
    "Http POST Request finished 201 https://broker.actions.githubusercontent.com/session\n"
    "Headers: \n"
    "Content-Type: application/json\n"
    "\n"
    'Body: `{"sessionId":"s1"}`\n'
)


class ParseTraceTest(unittest.TestCase):
    def test_started_and_finished_blocks_form_one_exchange(self) -> None:
        (exchange,) = parse_trace(TRACE)
        self.assertEqual(exchange.method, "POST")
        self.assertEqual(exchange.url, "https://broker.actions.githubusercontent.com/session")
        self.assertEqual(exchange.request_headers["Authorization"], "bearer aaa")
        self.assertEqual(exchange.request_body, '{"sessionId":""}')
        self.assertEqual(exchange.status, 201)
        self.assertEqual(exchange.response_body, '{"sessionId":"s1"}')

    def test_finished_without_started_keeps_an_empty_request(self) -> None:
        text = TRACE.split("Http POST Request finished", 1)[1]
        (exchange,) = parse_trace("Http POST Request finished" + text)
        self.assertEqual(exchange.request_headers, {})
        self.assertIsNone(exchange.request_body)
        self.assertEqual(exchange.status, 201)

    def test_started_without_finished_is_not_an_exchange(self) -> None:
        self.assertEqual(parse_trace(TRACE.split("Http POST Request finished", 1)[0]), [])

    def test_empty_body_is_none(self) -> None:
        text = TRACE.replace('Body: `{"sessionId":"s1"}`', "Body: ``")
        self.assertIsNone(parse_trace(text)[0].response_body)

    def test_wrapped_header_line_is_joined(self) -> None:
        self.assertEqual(
            parse_headers("Authorization: bearer abc\ndef-continued"),
            {"Authorization": "bearer abcdef-continued"},
        )

    def test_block_without_body_is_not_an_exchange(self) -> None:
        truncated = "Http GET Request finished 200 https://github.com/x\nHeaders:\nContent-Type: text/plain\n\n"
        self.assertEqual(parse_trace(truncated), [])


if __name__ == "__main__":
    unittest.main()
