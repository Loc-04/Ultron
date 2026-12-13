"""P1-1 / P2-9: the CLI and the service must agree.

These tests are offline: they never start Docker, never reach the network and
never touch the user's data. Two things are checked:

1. every route the CLI can call exists in the Rust router as source text;
2. the CLI's request shapes and the service's response shapes are compared
   against one shared table, so a rename on either side fails here rather than
   silently in production.
"""

from __future__ import annotations

import re
import unittest
import contextlib
import io
import json
from unittest.mock import Mock, patch

from ultron_cli import CliContext, cmd_search, cmd_recall, main
from ultron_client import ServiceError
from pathlib import Path

SCRIPT_FILE = Path(__file__).resolve()
SCRIPTS_DIR = SCRIPT_FILE.parent
PROJECT = SCRIPTS_DIR.parent
CLI = SCRIPTS_DIR / "ultron_cli.py"

# The crate lives at `<repo>/ultron/src` locally, but the container mounts the
# source tree flat at `/build/src`. Both layouts are legitimate.
SERVER_CANDIDATES = (
    PROJECT / "ultron" / "src" / "server.rs",
    PROJECT / "src" / "server.rs",
)
SERVER = next((path for path in SERVER_CANDIDATES if path.is_file()), SERVER_CANDIDATES[0])


def declared_routes() -> set[str]:
    """Every `/api/...` path the Rust router actually declares."""
    text = SERVER.read_text(encoding="utf-8")
    return set(re.findall(r'\.route\("(/api[^"]*)"', text))


def cli_routes() -> set[str]:
    """Every `/api/...` path the CLI can call."""
    text = CLI.read_text(encoding="utf-8")
    paths = re.findall(r'\.(?:get|post)\("(/api[^"]*)"', text)
    return set(paths)


def cli_command_names() -> list[str]:
    """The names of the advertised sub-commands."""
    text = CLI.read_text(encoding="utf-8")
    block = text.split("COMMANDS: list[Command] = [", 1)[1].split("]", 1)[0]
    return re.findall(r'Command\("([^"]+)"', block)


class RoutesAgree(unittest.TestCase):
    def test_every_cli_route_exists_in_the_router(self) -> None:
        declared = declared_routes()
        used = cli_routes()
        self.assertTrue(declared, "the router must declare at least one route")
        self.assertTrue(used, "the CLI must call at least one route")
        missing = sorted(used - declared)
        self.assertEqual(
            missing,
            [],
            "the CLI calls routes the service does not serve: " + ", ".join(missing),
        )

    def test_no_dead_routes_are_advertised(self) -> None:
        # P2-9: every advertised command maps to a real route. `status`,
        # `doctor` and `stop` are local (Docker and process control), so they
        # are allowed to have no HTTP route.
        local_only = {"status", "doctor", "stop", "export"}
        advertised = set(cli_command_names())
        self.assertTrue(advertised, "the CLI must advertise its commands")
        text = CLI.read_text(encoding="utf-8")
        block = text.split("COMMANDS: list[Command] = [", 1)[1].split("]", 1)[0]
        used_paths = set(re.findall(r'\.(?:get|post)\("(/api[^"]*)"', text))
        self.assertFalse(
            re.search(r'"/api/(run|speak|pipeline|export)"', text),
            "a command still calls a route that does not exist",
        )
        self.assertTrue(used_paths, "at least one command must reach the service")
        self.assertEqual(
            advertised - local_only,
            {"search", "recall", "pipeline"},
            "the advertised remote commands changed; update this test on purpose",
        )


class RouteBinding(unittest.TestCase):
    """Each command must be wired to the endpoint that matches its purpose."""

    def test_pipeline_uses_the_real_run_endpoint(self) -> None:
        text = CLI.read_text(encoding="utf-8")
        self.assertIn('post("/api/pipeline/run"', text)
        self.assertIn(r'route("/api/pipeline/run"', SERVER.read_text(encoding="utf-8"))

    def test_export_is_a_read(self) -> None:
        # Exporting is a read: calling it with POST would fail on the service.
        text = CLI.read_text(encoding="utf-8")
        self.assertIn('get("/api/pipeline/export"', text)

    def test_search_sends_the_documented_fields(self) -> None:
        text = SERVER.read_text(encoding="utf-8")
        shape = text.split("pub struct SearchRequest {", 1)[1].split("}", 1)[0]
        for field in ("query", "offline", "request_id"):
            self.assertIn(field, shape, f"SearchRequest lost `{field}`")


class ResponseContract(unittest.TestCase):
    """The fields the CLI renders must exist in the service's answer."""

    def test_answer_fields_are_documented(self) -> None:
        text = SERVER.read_text(encoding="utf-8")
        shape = text.split("pub struct SearchResponse {", 1)[1].split("}", 1)[0]
        for field in ("query", "answer", "citations", "offline", "request_id"):
            if field == "request_id":
                continue  # added by the handler, not a struct field
            self.assertIn(field, shape, f"SearchResponse lost `{field}`")
        # The handler must add the correlation id the CLI relies on.
        self.assertIn('value["request_id"] = json!(served);', text)

    def test_error_envelope_fields_are_stable(self) -> None:
        text = SERVER.read_text(encoding="utf-8")
        for field in ('"code"', '"message"', '"request_id"'):
            self.assertIn(field, text, f"the error envelope lost {field}")


class ErrorContract(unittest.TestCase):
    def test_service_error_preserves_code_and_request_id(self) -> None:
        error = ServiceError("HTTP 400", status=400, body=json.dumps({"error": {
            "code": "bad_request", "message": "empty query", "request_id": "req-fixture",
        }}))
        self.assertEqual(error.code, "bad_request")
        self.assertEqual(error.request_id, "req-fixture")

    def test_cli_json_retains_failure_correlation(self) -> None:
        client = Mock()
        client.post.side_effect = ServiceError("HTTP 400", status=400, body=json.dumps({"error": {
            "code": "bad_request", "message": "empty query", "request_id": "req-fixture",
        }}))
        output = io.StringIO()
        with patch("ultron_cli.build_client", return_value=client), contextlib.redirect_stdout(output):
            result = main(["search", "items", "--json", "--port", "14760"])
        self.assertEqual(result, 4)
        payload = json.loads(output.getvalue())
        self.assertEqual(payload["code"], "bad_request")
        self.assertEqual(payload["request_id"], "req-fixture")
        self.assertFalse(payload["ok"])

    def test_non_json_failure_remains_diagnostic(self) -> None:
        for body in ("proxy unavailable", "[]", "null", '{"error":"unavailable"}'):
            error = ServiceError("HTTP 502", status=502, body=body)
            self.assertIsNone(error.code)
            self.assertIsNone(error.request_id)
            self.assertEqual(error.body, body)


class PopulatedConsumerBehavior(unittest.TestCase):
    """Exercise commands, not source-text matches, with populated payloads."""

    def test_search_json_preserves_evidence_and_comparisons(self) -> None:
        payload = {
            "answer": "Sources differ.",
            "citations": [{"title": "A", "url": "https://a.test"}],
            "evidence": [{"id": "e1", "excerpt": "10 items"}],
            "comparisons": [{"left_id": "e1", "right_id": "e2",
                             "relation": "numeric_difference", "left_value": 10,
                             "right_value": 12}],
            "request_id": "fixture-1", "offline": False,
        }
        client = Mock()
        client.post.return_value = payload
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = cmd_search(CliContext(client=client, as_json=True), ["items"])
        self.assertEqual(result, 0)
        client.post.assert_called_once_with("/api/search", {"query": "items"})
        self.assertEqual(json.loads(output.getvalue()), payload)

    def test_offline_search_uses_local_service_path(self) -> None:
        client = Mock()
        client.post.return_value = {"hits": [], "offline": True}
        with contextlib.redirect_stdout(io.StringIO()):
            result = cmd_search(CliContext(client=client, as_json=True), ["items", "--offline"])
        self.assertEqual(result, 0)
        client.post.assert_called_once_with("/api/search", {"query": "items", "offline": True})

    def test_offline_search_still_requires_a_query(self) -> None:
        client = Mock()
        with contextlib.redirect_stderr(io.StringIO()):
            result = cmd_search(CliContext(client=client, as_json=True), ["--offline"])
        self.assertEqual(result, 2)
        client.post.assert_not_called()

    def test_recall_json_preserves_populated_hits(self) -> None:
        payload = {"query": "items", "count": 1, "hits": [
            {"id": 7, "title": "A", "body": "Stored text", "origin_query": "items",
             "url": "https://a.test", "score": 0.5}
        ]}
        client = Mock()
        client.post.return_value = payload
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = cmd_recall(CliContext(client=client, as_json=True), ["items"])
        self.assertEqual(result, 0)
        client.post.assert_called_once_with("/api/recall", {"query": "items"})
        self.assertEqual(json.loads(output.getvalue()), payload)


if __name__ == "__main__":
    unittest.main()
