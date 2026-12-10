"""Tests for leakcheck.py.

Requirement source: the leak check must stop a commit when any raw capture
value reaches a public file in plain, base64, base64url or percent-encoded
form, must not report protocol words, and must never print the value it found.
"""

import base64
import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from urllib.parse import quote

import leakcheck
from rawio import Exchange, write_jsonl
from scrub import Faker, Scrubber, scrub_exchange

AUTH_VALUE = "synthetic-auth-value-0123456789"
REPO = "secret-owner/secret-repo"


def raw_exchange() -> Exchange:
    return Exchange(
        client="official",
        seq=0,
        method="POST",
        url="https://run-actions-2-azure-eastus.actions.githubusercontent.com/987654321/acquirejob",
        request_headers={"Authorization": f"Bearer {AUTH_VALUE}"},
        status=200,
        response_headers={"Content-Type": "application/json"},
        response_body=json.dumps({"messageType": "PipelineAgentJobRequest", "repository": REPO, "jobId": 55555555}),
    )


class LeakCheckTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.needles = leakcheck.harvest([raw_exchange()], ["account-name-term"])

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, name: str, text: str) -> Path:
        path = self.dir / name
        path.write_text(text, encoding="utf-8")
        return path

    def test_harvest_collects_token_ids_strings_and_terms(self) -> None:
        for value in (AUTH_VALUE, REPO, "987654321", "55555555", "account-name-term"):
            self.assertIn(value, self.needles)

    def test_harvest_skips_protocol_words(self) -> None:
        self.assertNotIn("PipelineAgentJobRequest", self.needles)
        self.assertNotIn("acquirejob", self.needles)

    def test_harvest_finds_a_jwt_inside_plain_text(self) -> None:
        parts = ({"alg": "PS256"}, {"sub": "synthetic-subject"})
        encoded = [base64.urlsafe_b64encode(json.dumps(p).encode()).decode().rstrip("=") for p in parts]
        jwt = ".".join([*encoded, "synthetic-signature"])
        exchange = Exchange(client="c", seq=0, method="GET", url="https://github.com/", response_body=f"log {jwt} end")
        self.assertEqual(leakcheck.harvest([exchange], []).get(jwt), "jwt")

    def test_harvest_finds_form_client_id(self) -> None:
        body = "grant_type=client_credentials&client_id=form-client-0001"
        exchange = Exchange(client="c", seq=0, method="POST", url="https://github.com/", request_body=body)
        self.assertEqual(leakcheck.harvest([exchange], []).get("form-client-0001"), "form")

    def test_harvest_takes_query_values_but_not_kept_query_keys(self) -> None:
        url = "https://broker.actions.githubusercontent.com/message?sessionId=session-0001&status=Online"
        needles = leakcheck.harvest([Exchange(client="c", seq=0, method="GET", url=url)], [])
        self.assertEqual(needles.get("session-0001"), "url-query")
        self.assertNotIn("Online", needles)

    def test_directory_target_is_searched_recursively(self) -> None:
        nested = self.dir / "fixtures" / "official"
        nested.mkdir(parents=True)
        (nested / "leak.json").write_text(f'{{"t": "{AUTH_VALUE}"}}', encoding="utf-8")
        files = leakcheck.expand([str(self.dir / "fixtures")])
        self.assertEqual(leakcheck.check(files, {AUTH_VALUE: "auth-token"}), [(nested / "leak.json", "auth-token")])

    def test_plain_base64_base64url_and_percent_forms_are_found(self) -> None:
        value = "owner/repo???"
        raw = value.encode()
        standard = base64.b64encode(raw).decode().rstrip("=")
        urlsafe = base64.urlsafe_b64encode(raw).decode().rstrip("=")
        self.assertNotEqual(standard, urlsafe)
        forms = [value, standard, urlsafe, quote(value, safe="")]
        for number, form in enumerate(forms):
            path = self.write(f"leak{number}.json", f'{{"x": "{form}"}}')
            self.assertEqual(leakcheck.check([path], {value: "json-string"}), [(path, "json-string")], form)

    def test_number_inside_a_longer_number_is_not_a_hit(self) -> None:
        path = self.write("n.json", '{"id": 1987654321}')
        self.assertEqual(leakcheck.check([path], {"987654321": "number"}), [])

    def test_word_inside_a_longer_word_is_not_a_hit(self) -> None:
        path = self.write("w.json", '{"url": "https://api.github.com/actions/runners"}')
        self.assertEqual(leakcheck.check([path], {"action": "json-string"}), [])

    def test_value_next_to_punctuation_is_a_hit(self) -> None:
        path = self.write("p.json", f'{{"ua": "Agent/{REPO}-2.default"}}')
        self.assertEqual(leakcheck.check([path], {REPO: "json-string"}), [(path, "json-string")])

    def test_allow_file_skips_listed_values_comments_and_blank_lines(self) -> None:
        allow = self.write("allow.txt", "# comment\n\nsecret-owner/secret-repo\n")
        self.assertEqual(leakcheck.load_allow([str(allow)]), {REPO})

    def test_allow_file_keeps_a_value_that_starts_with_a_hash(self) -> None:
        allow = self.write("allow.txt", "#\n# comment\n##[endgroup]\n#x\n")
        self.assertEqual(leakcheck.load_allow([str(allow)]), {"##[endgroup]", "#x"})

    def test_main_skips_an_allowed_value_and_still_finds_the_others(self) -> None:
        raw = self.dir / "raw.jsonl"
        write_jsonl(raw, [raw_exchange()])
        allow = self.write("allow.txt", f"{REPO}\n")
        only_repo = self.write("repo.json", f'{{"r": "{REPO}"}}')
        repo_and_token = self.write("both.json", f'{{"r": "{REPO}", "t": "{AUTH_VALUE}"}}')
        args = ["leakcheck", "--raw", str(raw), "--allow", str(allow)]
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(leakcheck.main([*args, str(only_repo)]), 0)
            self.assertEqual(leakcheck.main([*args, str(repo_and_token)]), 1)

    def test_missing_allow_file_stops_the_check(self) -> None:
        raw = self.dir / "raw.jsonl"
        write_jsonl(raw, [raw_exchange()])
        target = self.write("clean.json", "{}")
        with self.assertRaises(FileNotFoundError):
            leakcheck.main(["leakcheck", "--raw", str(raw), "--allow", str(self.dir / "missing.txt"), str(target)])

    def test_clean_file_has_no_hits(self) -> None:
        path = self.write("clean.json", '{"messageType": "PipelineAgentJobRequest"}')
        self.assertEqual(leakcheck.check([path], self.needles), [])

    def test_scrubbed_fixture_passes_and_raw_dump_fails(self) -> None:
        scrubber = Scrubber(Faker(b"test-salt-0123456789abcdef"))
        fixture = self.write("fixture.json", json.dumps(scrub_exchange(scrubber, raw_exchange(), "sha")))
        raw_dump = self.write("raw.json", json.dumps(raw_exchange().__dict__))
        self.assertEqual(leakcheck.check([fixture], self.needles), [])
        self.assertNotEqual(leakcheck.check([raw_dump], self.needles), [])

    def test_main_reports_kind_and_file_but_never_the_value(self) -> None:
        raw = self.dir / "raw.jsonl"
        write_jsonl(raw, [raw_exchange()])
        target = self.write("leak.json", f'{{"token": "{AUTH_VALUE}"}}')
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = leakcheck.main(["leakcheck", "--raw", str(raw), str(target)])
        self.assertEqual(code, 1)
        self.assertIn("LEAK", out.getvalue())
        self.assertNotIn(AUTH_VALUE, out.getvalue())

    def test_main_passes_on_clean_target(self) -> None:
        raw = self.dir / "raw.jsonl"
        write_jsonl(raw, [raw_exchange()])
        target = self.write("clean.json", "{}")
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(leakcheck.main(["leakcheck", "--raw", str(raw), str(target)]), 0)


if __name__ == "__main__":
    unittest.main()
