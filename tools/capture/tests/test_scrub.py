"""Tests for scrub.py.

Requirement source: a public fixture must hold no token, key, signature or
account-specific value (repository, user, tenant, ids), while protocol words
(endpoint names, message types, error kinds, public GitHub service hosts) stay
readable and the same real value always maps to the same fake value.
"""

import base64
import contextlib
import io
import json
import re
import tempfile
import unittest
from pathlib import Path
from typing import Any

import scrub
from rawio import Exchange, write_jsonl
from scrub import Faker, Scrubber, fixture_name, scrub_exchange

SALT = b"test-salt-0123456789abcdef"
# JWT shape that secret scanners report (header, claims, signature of base64url text).
# A scrubbed token must not match it, or the fixture cannot be committed.
SECRET_SCANNER_JWT = re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}")
# Credential assignment that secret scanners report: a long value after a credential key name.
SECRET_SCANNER_ASSIGNMENT = re.compile(
    r"""\b(?:api[_-]?key|secret|token|password|passwd)\b["']?\s*[:=]\s*["']([^"'\s]{16,})["']""", re.I
)


def b64(data: dict) -> str:
    return base64.urlsafe_b64encode(json.dumps(data).encode()).decode().rstrip("=")


def decode(segment: str) -> dict:
    return json.loads(base64.urlsafe_b64decode(segment + "=" * (-len(segment) % 4)))


def as_dict(value: object) -> dict[str, Any]:
    """Return value when it is a JSON object; fail the test otherwise."""
    if not isinstance(value, dict):
        raise AssertionError(f"expected a JSON object, got {type(value).__name__}")
    return value


def as_str(value: object) -> str:
    """Return value when it is a string; fail the test otherwise."""
    if not isinstance(value, str):
        raise AssertionError(f"expected a string, got {type(value).__name__}")
    return value


class ScrubberTest(unittest.TestCase):
    def setUp(self) -> None:
        self.scrubber = Scrubber(Faker(SALT))

    def test_authorization_header_keeps_only_the_scheme(self) -> None:
        headers = self.scrubber.headers({"Authorization": "Bearer live-access-token-value"})
        self.assertEqual(headers, {"Authorization": "Bearer <redacted>"})

    def test_unknown_header_is_dropped(self) -> None:
        headers = self.scrubber.headers({"X-GitHub-Request-Id": "ABCD:1234", "Content-Type": "application/json"})
        self.assertEqual(headers, {"Content-Type": "application/json"})

    def test_blob_upload_headers_the_sdk_sends_are_kept(self) -> None:
        # Azure SDK upload of the runner (ResultsHttpClient.cs:226-259): these
        # values are protocol constants the upload must repeat.
        sent = {
            "If-None-Match": "*",
            "x-ms-version": "2026-10-06",
            "x-ms-blob-content-type": "text/plain",
            "x-ms-return-client-request-id": "true",
        }
        self.assertEqual(self.scrubber.headers(sent), sent)

    def test_only_an_empty_body_keeps_its_content_length(self) -> None:
        # The recorded append blob create and seal send no body and
        # Content-Length 0; the path without the SDK sets the same header
        # (ResultsHttpClient.cs:327-335). Any other length belongs to a body
        # the scrubber rewrites, so it would no longer match that body.
        self.assertEqual(self.scrubber.headers({"Content-Length": "0"}), {"Content-Length": "0"})
        self.assertEqual(self.scrubber.headers({"Content-Length": "2112183"}), {})

    def test_client_request_id_is_replaced_by_a_fake_uuid(self) -> None:
        request_id = "0f8fad5b-d9cb-469f-a165-70867728950e"
        headers = self.scrubber.headers({"x-ms-client-request-id": request_id})
        value = headers["x-ms-client-request-id"]
        self.assertNotEqual(value, request_id)
        self.assertRegex(value, r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-8[0-9a-f]{3}-[0-9a-f]{12}$")

    def test_client_request_id_that_is_not_a_uuid_is_dropped(self) -> None:
        headers = self.scrubber.headers({"x-ms-client-request-id": "account-name-1234"})
        self.assertEqual(headers, {})

    def test_user_agent_keeps_only_the_first_product(self) -> None:
        headers = self.scrubber.headers({"User-Agent": "Runner/1.0 RunnerId/42 GroupId/7"})
        self.assertEqual(headers, {"User-Agent": "Runner/1.0"})

    def test_user_agent_uuid_is_replaced_and_format_stays(self) -> None:
        run_id = "00000000-1111-4222-8333-444444444444"
        result = self.scrubber.headers({"User-Agent": f"OrchestrationId/{run_id}.basic.__default extra/1"})
        agent = result["User-Agent"]
        self.assertNotIn(run_id, agent)
        uuid = r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-8[0-9a-f]{3}-[0-9a-f]{12}"
        self.assertRegex(agent, rf"^OrchestrationId/{uuid}\.basic\.__default$")

    def test_public_host_is_kept_and_session_id_is_replaced(self) -> None:
        session = "0f8fad5b-d9cb-469f-a165-70867728950e"
        url = f"https://broker.actions.githubusercontent.com/message?sessionId={session}&status=Online"
        result = self.scrubber.url(url)
        self.assertTrue(result.startswith("https://broker.actions.githubusercontent.com/message?"))
        self.assertIn("status=Online", result)
        self.assertNotIn(session, result)

    def test_blob_host_and_signature_are_replaced(self) -> None:
        url = "https://acct0123.blob.core.windows.net/logs/step.txt?sv=2025-01-05&sig=SuperSecretSignature"
        result = self.scrubber.url(url)
        self.assertTrue(result.startswith("https://example.blob.core.windows.net/"))
        self.assertIn("sv=2025-01-05", result)
        self.assertNotIn("SuperSecretSignature", result)
        self.assertNotIn("acct0123", result)

    def test_unknown_host_becomes_example_com(self) -> None:
        self.assertTrue(self.scrubber.url("https://internal.corp.test/x").startswith("https://example.com/"))

    def test_tenant_segment_is_replaced_and_api_words_stay(self) -> None:
        tenant = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"
        url = f"https://pipelinesghubeus10.actions.githubusercontent.com/{tenant}/_apis/distributedtask/pools/1/agents"
        result = self.scrubber.url(url)
        self.assertNotIn(tenant, result)
        self.assertIn("/_apis/distributedtask/pools/", result)
        self.assertTrue(result.endswith("/agents"))

    def test_zero_stays_because_it_means_any_pool_or_no_id(self) -> None:
        # Source: RunnerServer.cs GetAgentsAsync(0, name) and DeleteAgentAsync(0, id) send pool 0
        # for "all pools"; a new TaskAgent is sent with id 0.
        url = "https://pipelinesghubeus10.actions.githubusercontent.com/t/_apis/distributedtask/pools/0/agents/3"
        self.assertRegex(self.scrubber.url(url), r"/pools/0/agents/(?!3$)\d+$")
        self.assertEqual(self.scrubber.value("", {"id": 0, "poolId": 0}), {"id": 0, "poolId": 0})

    def test_the_error_source_stays_because_the_runner_compares_it(self) -> None:
        # Source: BrokerHttpClient.cs:292 reads errorKind only when source is
        # "actions-broker-listener"; the run service names itself "actions-run-service".
        for source in ("actions-broker-listener", "actions-run-service"):
            body = {"source": source, "errorKind": "RunnerSessionInvalid"}
            self.assertEqual(self.scrubber.value("", body), body)

    def test_the_empty_guid_stays_because_it_means_no_session_yet(self) -> None:
        # Source: BrokerMessageListener.cs:107-110 builds the session request without a
        # SessionId, so TaskAgentSession.SessionId is Guid.Empty on the wire.
        empty = "00000000-0000-0000-0000-000000000000"
        self.assertEqual(self.scrubber.value("", {"sessionId": empty}), {"sessionId": empty})
        other = empty.replace("0", "1")
        self.assertNotEqual(self.scrubber.value("", {"sessionId": other}), {"sessionId": other})

    def test_step_condition_and_context_name_stay_because_the_runner_reads_them(self) -> None:
        # Source: StepsRunner.cs:217-228 evaluates step.Condition as sent, and
        # ActionRunner.cs/ExecutionContext.cs:700-714 store outputs under the step's ContextName
        # (steps.<contextName>.outputs). Both are workflow text of the capture workflows.
        step = {"condition": "success()", "contextName": "files"}
        self.assertEqual(self.scrubber.value("", step), step)

    def test_feed_start_line_and_soft_size_limit_stay_because_the_runner_reads_them(self) -> None:
        # Source: ExecutionContext.cs:1105 numbers each feed line in the step log
        # (TimelineRecordFeedLinesWrapper.StartLine), and ResultsHttpClient.cs:409 compares
        # a step summary's size with soft_size_limit, which the results service sends as a string.
        frame = {"value": ["line"], "stepId": "s", "startLine": 1, "count": 1}
        self.assertEqual(as_dict(self.scrubber.value("", frame))["startLine"], 1)
        answer = {"soft_size_limit": "1048576", "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE"}
        self.assertEqual(self.scrubber.value("", answer), answer)

    def test_annotation_position_stays_whole(self) -> None:
        # Source: RSWebApi/Contracts/Annotation.cs; the position is a place in the capture
        # workflow, and a half-scrubbed one would end before it starts.
        position = {"startLine": 12, "endLine": 41, "startColumn": 3, "endColumn": 9, "stepNumber": 2}
        self.assertEqual(self.scrubber.value("", position), position)

    def test_same_value_maps_to_the_same_fake(self) -> None:
        first = self.scrubber.value("repository", "owner/repo")
        second = self.scrubber.value("full_name", "owner/repo")
        self.assertEqual(first, second)
        self.assertNotEqual(first, Scrubber(Faker(b"another-salt-0123456789")).value("repository", "owner/repo"))

    def test_protocol_words_survive(self) -> None:
        data = {"messageType": "RunnerJobRequest", "errorKind": "RunnerSessionInvalid"}
        self.assertEqual(self.scrubber.value("", data), data)

    def test_unknown_string_is_replaced(self) -> None:
        result = as_dict(self.scrubber.value("", {"repository": "owner/repo"}))
        self.assertNotIn("owner/repo", json.dumps(result))
        self.assertTrue(result["repository"].startswith("example-"))

    def test_keep_list_key_does_not_keep_a_url(self) -> None:
        result = as_str(self.scrubber.value("message", "https://internal.corp.test/secret-path"))
        self.assertNotIn("secret-path", result)

    def test_json_inside_a_string_is_scrubbed(self) -> None:
        body = json.dumps({"run_service_url": "https://runs.corp.test/42", "should_acknowledge": True})
        result = json.loads(as_str(self.scrubber.value("body", body)))
        self.assertIs(result["should_acknowledge"], True)
        self.assertTrue(result["run_service_url"].startswith("https://example.com/"))

    def test_jwt_keeps_header_and_claim_names_and_drops_signature(self) -> None:
        token = f"{b64({'alg': 'PS256', 'typ': 'JWT', 'x5t': 'thumb'})}.{b64({'sub': 'client-123', 'exp': 1})}.c2ln"
        result = as_str(self.scrubber.value("", token))
        head, claims, signature = result.split(".")
        self.assertEqual(decode(head), {"alg": "PS256", "typ": "JWT"})
        self.assertEqual(sorted(decode(claims)), ["exp", "sub"])
        self.assertNotEqual(decode(claims)["sub"], "client-123")
        self.assertEqual(decode(claims)["exp"], 1)
        self.assertEqual(signature, "<signature-removed>")
        self.assertIsNone(SECRET_SCANNER_JWT.search(result))

    def test_jwt_under_a_credential_key_becomes_a_summary(self) -> None:
        token = f"{b64({'alg': 'RS256', 'typ': 'JWT'})}.{b64({'sid': 'session-1', 'exp': 1, 'aud': 'x'})}.c2ln"
        result = as_str(as_dict(self.scrubber.value("", {"token": token}))["token"])
        self.assertEqual(result, "<jwt alg=RS256 claims=aud,exp,sid>")
        self.assertIsNone(SECRET_SCANNER_ASSIGNMENT.search(json.dumps({"token": result})))

    def test_form_body_keeps_grant_type_and_replaces_client_id(self) -> None:
        body = "grant_type=client_credentials&client_id=abc123secret"
        result = as_dict(self.scrubber.body(body, "application/x-www-form-urlencoded"))
        self.assertEqual(result["grant_type"], "client_credentials")
        self.assertNotEqual(result["client_id"], "abc123secret")

    def test_ids_are_replaced_and_positions_stay(self) -> None:
        result = as_dict(self.scrubber.value("", {"line": 14, "agentId": 123456}))
        self.assertEqual(result["line"], 14)
        self.assertNotEqual(result["agentId"], 123456)
        self.assertEqual(len(str(result["agentId"])), 6)

    def test_non_json_body_is_redacted(self) -> None:
        self.assertEqual(self.scrubber.body("plain log line", "text/plain"), "<redacted non-json body, 14 chars>")

    def test_malformed_json_body_is_redacted(self) -> None:
        self.assertEqual(self.scrubber.body("{not json", "application/json"), "<redacted non-json body, 9 chars>")

    def test_email_is_replaced(self) -> None:
        self.assertEqual(self.scrubber.value("", "someone@corp.test"), "user@example.com")

    def test_short_salt_is_rejected(self) -> None:
        with self.assertRaises(ValueError):
            Faker(b"short")

    def test_uuid_value_becomes_another_uuid(self) -> None:
        real = "0f8fad5b-d9cb-469f-a165-70867728950e"
        result = as_str(self.scrubber.value("planId", real))
        self.assertNotEqual(result, real)
        self.assertRegex(result, r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-8[0-9a-f]{3}-[0-9a-f]{12}$")

    def test_form_client_assertion_keeps_jwt_shape(self) -> None:
        token = f"{b64({'alg': 'PS256', 'typ': 'JWT'})}.{b64({'iss': 'client-123', 'exp': 1})}.c2ln"
        body = f"grant_type=client_credentials&client_assertion={token}"
        result = as_dict(self.scrubber.body(body, "application/x-www-form-urlencoded"))
        head, claims, signature = as_str(result["client_assertion"]).split(".")
        self.assertEqual(decode(head), {"alg": "PS256", "typ": "JWT"})
        self.assertEqual(sorted(decode(claims)), ["exp", "iss"])
        self.assertEqual(signature, "<signature-removed>")

    def test_non_json_value_type_is_refused(self) -> None:
        with self.assertRaises(TypeError):
            self.scrubber.value("", object())


class ExchangeTest(unittest.TestCase):
    def test_fixture_document_holds_no_raw_secret(self) -> None:
        exchange = Exchange(
            client="official",
            seq=0,
            method="GET",
            url="https://broker.actions.githubusercontent.com/message?sessionId=abcdef123456&status=Busy",
            request_headers={"Authorization": "Bearer live-token-123456"},
            status=200,
            response_headers={"Content-Type": "application/json"},
            response_body=json.dumps({"messageType": "JobCancellation", "body": '{"jobId":"job-secret-1"}'}),
        )
        doc = scrub_exchange(Scrubber(Faker(SALT)), exchange, "commit-sha")
        text = json.dumps(doc)
        for secret in ("live-token-123456", "abcdef123456", "job-secret-1"):
            self.assertNotIn(secret, text)
        self.assertEqual(doc["source"], {"client": "official", "commit": "commit-sha"})
        message = as_dict(as_dict(doc["response"])["body"])
        self.assertEqual(json.loads(message["body"])["jobId"][:8], "example-")

    def test_fixture_name_uses_endpoint_words_status_and_variant(self) -> None:
        exchange = Exchange(
            client="official",
            seq=0,
            method="GET",
            url="https://broker.actions.githubusercontent.com/message?status=Online",
            status=200,
            response_body='{"messageType":"RunnerJobRequest"}',
        )
        self.assertEqual(fixture_name(exchange), "get-message-200-RunnerJobRequest")

    def test_each_job_gets_its_own_fixture_name(self) -> None:
        def acquire(job: str) -> Exchange:
            body = json.dumps({"messageType": "RunnerJobRequest", "jobDisplayName": job})
            url = "https://run-actions-1-azure-eastus.actions.githubusercontent.com/1/acquirejob"
            return Exchange(client="official", seq=0, method="POST", url=url, status=200, response_body=body)

        self.assertEqual(fixture_name(acquire("secrets")), "post-acquirejob-200-secrets")
        self.assertEqual(fixture_name(acquire("container")), "post-acquirejob-200-container")

    def test_each_blob_operation_gets_its_own_fixture_name(self) -> None:
        # The SDK append path (ResultsHttpClient.cs:424-451) sends a create with
        # x-ms-blob-type AppendBlob, then comp=appendblock per block, then
        # comp=seal, all to the same signed URL; a single block is a BlockBlob PUT.
        url = "https://example.blob.core.windows.net/c/b?sv=1&sig=s"

        def put(query: str, blob_type: str | None, status: int) -> Exchange:
            headers = {"x-ms-blob-type": blob_type} if blob_type else {}
            return Exchange(
                client="official", seq=0, method="PUT", url=url + query, status=status, request_headers=headers
            )

        self.assertEqual(fixture_name(put("", "BlockBlob", 201)), "put-root-201")
        self.assertEqual(fixture_name(put("", "AppendBlob", 201)), "put-root-201-appendblob")
        self.assertEqual(fixture_name(put("&comp=appendblock", None, 201)), "put-root-201-appendblock")
        self.assertEqual(fixture_name(put("&comp=seal", None, 200)), "put-root-200-seal")

    def test_error_kind_names_the_fixture_before_message_type(self) -> None:
        body = json.dumps({"messageType": "RunnerJobRequest", "errorKind": "RunnerSessionInvalid"})
        url = "https://broker.actions.githubusercontent.com/message"
        exchange = Exchange(client="official", seq=0, method="GET", url=url, status=400, response_body=body)
        self.assertEqual(fixture_name(exchange), "get-message-400-RunnerSessionInvalid")


class BuildFixturesTest(unittest.TestCase):
    def test_first_exchange_per_name_is_written_world_readable(self) -> None:
        url = "https://broker.actions.githubusercontent.com/message?status=Online"
        first = Exchange(client="official", seq=0, method="GET", url=url, status=202, response_body='{"n": 1}')
        second = Exchange(client="official", seq=1, method="GET", url=url, status=202, response_body='{"n": 2}')
        with tempfile.TemporaryDirectory() as name:
            out = Path(name)
            count = scrub.build_fixtures(Scrubber(Faker(SALT)), [first, second], {"official": "sha"}, out)
            path = out / "official" / "get-message-202.json"
            self.assertEqual(count, 1)
            self.assertEqual(sorted(p.name for p in (out / "official").iterdir()), ["get-message-202.json"])
            self.assertEqual(json.loads(path.read_text())["response"]["body"], {"n": Faker(SALT).number(1)})
            self.assertEqual(path.stat().st_mode & 0o777, 0o644)


class MainTest(unittest.TestCase):
    def test_records_from_another_client_are_refused_and_nothing_is_written(self) -> None:
        with tempfile.TemporaryDirectory() as name:
            tmp = Path(name)
            (tmp / "salt").write_bytes(SALT)
            raw = tmp / "raw.jsonl"
            write_jsonl(raw, [Exchange(client="github-act-runner", seq=0, method="GET", url="https://github.com/")])
            out = tmp / "out"
            with contextlib.redirect_stderr(io.StringIO()):
                code = scrub.main(["scrub", str(tmp / "salt"), str(out), "official=sha", str(raw)])
            self.assertEqual(code, 2)
            self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
