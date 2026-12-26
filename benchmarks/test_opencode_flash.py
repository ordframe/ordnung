"""Offline tests for the OpenCode Go bridge wrapper (opencode_flash.py).

Run from the repository root:

    python3 -m unittest discover -s benchmarks -p 'test_*.py'

No real OpenCode or network request is made.  Unit tests inject fake openers
and a fake ``opencode`` CLI (a small Python script with baked-in mode and
anchors).  End-to-end tests run the real ``benchmark.py`` and ``ordnung``
binary against the wrapper's own loopback bridge; they are skipped when no
``ordnung`` binary is available.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import stat
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple
from unittest import mock

BENCH_DIR = Path(__file__).resolve().parent
if str(BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(BENCH_DIR))

import benchmark  # noqa: E402
import opencode_flash  # noqa: E402

try:
    BINARY: Optional[Path] = benchmark.resolve_binary(None)
except benchmark.BenchmarkSetupError:
    BINARY = None
HAS_BINARY = BINARY is not None

# macOS CoreFoundation injects this locale variable into child processes.
SYSTEM_INJECTED_ENV = {"__CF_USER_TEXT_ENCODING"}

STEP_START = {"type": "step_start", "part": {"type": "step-start"}}
STEP_STOP = {"type": "step_finish", "part": {"type": "finish", "reason": "stop"}}


def _text(value: str) -> Dict[str, Any]:
    return {"type": "text", "part": {"type": "text", "text": value}}


def _jsonl(*events: Dict[str, Any]) -> str:
    return "\n".join(json.dumps(event) for event in events) + "\n"


# Fake opencode CLI with baked-in MODE and ANCHORS.  It records argv, cwd,
# cwd entries, environment, stdin and the project config next to itself.
#   echo     - fixed chunks that must be concatenated ("first-second")
#   review   - answers the benchmark's review/verify payloads from the prompt
#   fail     - exits non-zero with a secret-looking stderr message
#   sleep    - hangs until killed by the bridge timeout
#   tool_use - emits a forbidden tool_use event
#   step_tool- ends with step_finish reason "tool-calls"
FAKE_OPENCODE_SCRIPT = r'''#!__PYTHON__
import json
import os
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
MODE = __MODE__
ANCHORS = __ANCHORS__
config_path = Path("opencode.jsonc")
record = {
    "argv": sys.argv[1:],
    "cwd": os.getcwd(),
    "cwd_entries": sorted(os.listdir(".")),
    "env": dict(os.environ),
    "stdin": sys.stdin.read(),
    "config": json.loads(config_path.read_text(encoding="utf-8")) if config_path.is_file() else None,
}
with open(HERE / "records.jsonl", "a", encoding="utf-8") as handle:
    handle.write(json.dumps(record) + "\n")

prompt = sys.argv[-1]


def emit(event):
    print(json.dumps(event), flush=True)


if MODE == "fail":
    print("do-not-echo-this-stderr sk-secret-value", file=sys.stderr)
    sys.exit(3)
if MODE == "sleep":
    time.sleep(30)
    sys.exit(0)
if MODE == "tool_use":
    emit({"type": "tool_use", "part": {"name": "read"}})
    sys.exit(0)
if MODE == "step_tool":
    emit({"type": "step_start", "part": {"type": "step-start"}})
    emit({"type": "step_finish", "part": {"type": "finish", "reason": "tool-calls"}})
    sys.exit(0)
if MODE == "echo":
    emit({"type": "step_start", "part": {"type": "step-start"}})
    for chunk in ("first-", "second"):
        emit({"type": "text", "part": {"type": "text", "text": chunk}})
    emit({"type": "step_finish", "part": {"type": "finish", "reason": "stop"}})
    sys.exit(0)

marker = "\n\nUser data:\n"
payload = json.loads(prompt.split(marker, 1)[1])
if isinstance(payload.get("candidates"), list):
    answer = {
        "verdicts": [
            {"id": candidate["id"], "verdict": "confirmed", "reason": "Synthetic test verdict."}
            for candidate in payload["candidates"]
        ]
    }
else:
    first_file = payload["files"][0]
    first_line = ANCHORS.get(first_file["path"], first_file["added_lines"][0]["line"])
    answer = {
        "findings": [
            {
                "path": first_file["path"],
                "line": first_line,
                "severity": "error",
                "rule": "synthetic-test",
                "message": "Synthetic test finding.",
                "suggestion": None,
            }
        ]
    }
text = json.dumps(answer)
middle = len(text) // 2
emit({"type": "step_start", "part": {"type": "step-start"}})
emit({"type": "text", "part": {"type": "text", "text": text[:middle]}})
emit({"type": "text", "part": {"type": "text", "text": text[middle:]}})
emit({"type": "step_finish", "part": {"type": "finish", "reason": "stop"}})
'''


def _write_fake_opencode(
    directory: Path, mode: str = "echo", anchors: Optional[Dict[str, int]] = None
) -> Tuple[Path, Path]:
    """Create <directory>/opencode and return (executable, record file)."""
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / "opencode"
    script = (
        FAKE_OPENCODE_SCRIPT.replace("__PYTHON__", sys.executable)
        .replace("__MODE__", json.dumps(mode))
        .replace("__ANCHORS__", json.dumps(anchors or {}))
    )
    path.write_text(script, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path, directory / "records.jsonl"


def _records(record_path: Path) -> List[Dict[str, Any]]:
    if not record_path.is_file():
        return []
    return [json.loads(line) for line in record_path.read_text(encoding="utf-8").splitlines()]


def _assert_no_tool_config(test: unittest.TestCase, config: Optional[Dict[str, Any]]) -> None:
    """Check the generated project config blocks tools/MCP/plugins/... up front."""
    test.assertIsNotNone(config)
    assert config is not None
    test.assertEqual(config["default_agent"], opencode_flash.NO_TOOL_AGENT)
    deny = [{"action": "*", "resource": "*", "effect": "deny"}]
    test.assertEqual(config["permissions"], deny)
    agent = config["agents"][opencode_flash.NO_TOOL_AGENT]
    test.assertEqual(agent["mode"], "primary")
    test.assertEqual(agent["steps"], 1)
    test.assertEqual(agent["permissions"], deny)
    policies = {(item["action"], item["resource"], item["effect"]) for item in config["policies"]}
    for action in ("tool.use", "mcp.use", "skill.use", "plugin.use", "websearch.use"):
        test.assertIn((action, "*", "deny"), policies)
    # OpenCode Go sign-in/model access must stay usable.
    test.assertNotIn("provider.use", {action for action, _, _ in policies})
    test.assertNotIn("integration.use", {action for action, _, _ in policies})
    test.assertEqual(config["mcp"], {"servers": {}})


def _http_post(
    url: str,
    token: Optional[str],
    payload: Any = None,
    *,
    raw: Optional[bytes] = None,
) -> Tuple[int, Dict[str, Any]]:
    data = raw if raw is not None else json.dumps(payload).encode("utf-8")
    request = urllib.request.Request(
        url, data=data, method="POST", headers={"Content-Type": "application/json"}
    )
    if token is not None:
        request.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status, json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read().decode("utf-8"))


def _http_get(url: str) -> Tuple[int, Dict[str, Any]]:
    request = urllib.request.Request(url, method="GET")
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status, json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read().decode("utf-8"))


class PromptTests(unittest.TestCase):
    def test_combines_header_system_and_user_exactly(self) -> None:
        body = {
            "model": opencode_flash.MODEL,
            "messages": [
                {"role": "system", "content": "SYSTEM RULES"},
                {"role": "user", "content": '{"files":[]}'},
            ],
        }
        self.assertEqual(
            opencode_flash.build_prompt(body),
            "Do not use tools, read files or modify anything. Return only the requested JSON.\n"
            "SYSTEM RULES"
            "\n\nUser data:\n"
            '{"files":[]}',
        )

    def test_structured_content_parts_and_developer_role(self) -> None:
        body = {
            "messages": [
                {"role": "system", "content": [{"type": "text", "text": "A"}, {"type": "text", "text": "B"}]},
                {"role": "developer", "content": "C"},
                {"role": "user", "content": [{"type": "text", "text": "data"}]},
            ]
        }
        self.assertEqual(
            opencode_flash.build_prompt(body),
            opencode_flash.PROMPT_HEADER + "A" + "B" + "\n" + "C" + "\n\nUser data:\n" + "data",
        )

    def test_rejects_requests_that_are_not_system_and_user_chat(self) -> None:
        bad_bodies = [
            {},
            {"messages": [{"role": "system", "content": "rules only"}]},
            {"messages": [{"role": "user", "content": "data"}, {"role": "assistant", "content": "old"}]},
            {"messages": [{"role": "tool", "content": "output"}]},
            {"messages": ["not an object"]},
        ]
        for body in bad_bodies:
            with self.subTest(body=body):
                with self.assertRaises(opencode_flash.BridgeError) as ctx:
                    opencode_flash.build_prompt(body)
                self.assertEqual(ctx.exception.category, "protocol")


class EventParsingTests(unittest.TestCase):
    def _category(self, stdout: str) -> str:
        with self.assertRaises(opencode_flash.BridgeError) as ctx:
            opencode_flash.parse_opencode_events(stdout)
        return ctx.exception.category

    def test_concatenates_text_events_and_accepts_step_stop(self) -> None:
        stdout = _jsonl(STEP_START, _text('{"findings":'), _text("[]}"), STEP_STOP)
        self.assertEqual(opencode_flash.parse_opencode_events(stdout), '{"findings":[]}')

    def test_requires_step_finish_with_reason_stop(self) -> None:
        with self.assertRaises(opencode_flash.BridgeError) as ctx:
            opencode_flash.parse_opencode_events(_jsonl(STEP_START, _text("[]")))
        self.assertEqual(ctx.exception.category, "protocol")
        self.assertIn("step_finish", str(ctx.exception))
        for event in (
            {"type": "step_finish", "part": {"type": "finish", "reason": "tool-calls"}},
            {"type": "step_finish", "part": {"type": "finish", "reason": "tool_use"}},
        ):
            with self.subTest(event=event):
                self.assertEqual(self._category(_jsonl(_text("[]"), event)), "tool")
        for event in (
            {"type": "step_finish", "part": {"type": "finish", "reason": "length"}},
            {"type": "step_finish", "part": {"type": "finish", "reason": None}},
            {"type": "step_finish"},
        ):
            with self.subTest(event=event):
                self.assertEqual(self._category(_jsonl(_text("[]"), event)), "protocol")

    def test_aborts_on_tool_use_events(self) -> None:
        for event in (
            {"type": "tool_use", "part": {"type": "tool", "tool": "read"}},
            {"type": "tool", "part": {}},
            {"type": "tool_call", "part": {}},
        ):
            with self.subTest(event=event):
                self.assertEqual(self._category(_jsonl(STEP_START, _text("{}"), event, STEP_STOP)), "tool")

    def test_tool_use_aborts_even_after_clean_stop(self) -> None:
        stdout = _jsonl(_text("{}"), STEP_STOP, {"type": "tool_use", "part": {}})
        with self.assertRaises(opencode_flash.BridgeError) as ctx:
            opencode_flash.parse_opencode_events(stdout)
        self.assertEqual(ctx.exception.category, "tool")
        self.assertIn("tool_use", str(ctx.exception))

    def test_error_and_unknown_events_are_protocol_errors(self) -> None:
        for event in (
            {"type": "error", "error": {"name": "ProviderError"}},
            {"type": "reasoning", "part": {"text": "hidden"}},
            {"type": "session.updated", "properties": {}},
            {"part": {"text": "no type"}},
        ):
            with self.subTest(event=event):
                self.assertEqual(self._category(_jsonl(STEP_START, _text("{}"), event, STEP_STOP)), "protocol")

    def test_rejects_malformed_jsonl_and_invalid_text_parts(self) -> None:
        for stdout in (
            "not json\n",
            "[1, 2]\n",
            _jsonl({"type": "text", "part": {"text": 5}}, STEP_STOP),
            _jsonl(STEP_START, STEP_STOP),
            _jsonl(_text("  \n "), STEP_STOP),
        ):
            with self.subTest(stdout=stdout):
                self.assertEqual(self._category(stdout), "protocol")

    def test_bridge_error_rejects_unknown_categories(self) -> None:
        with self.assertRaises(ValueError):
            opencode_flash.BridgeError("launch", "not a safe category")


class EffortAndPhaseTests(unittest.TestCase):
    def test_model_for_effort_default_unchanged_and_strict_variants(self) -> None:
        base = "opencode-go/deepseek-v4.1-flash"
        self.assertEqual(opencode_flash.model_for_effort("default"), base)
        for effort in ("low", "high", "max"):
            self.assertEqual(opencode_flash.model_for_effort(effort), base + "#" + effort)
        for bad in ("", "HIGH", "medium", "none", "high#max", " default", "max ", None, 1):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    opencode_flash.model_for_effort(bad)  # type: ignore[arg-type]
        self.assertEqual(opencode_flash.model_for_phase("review", "high", "max"), base + "#high")
        self.assertEqual(opencode_flash.model_for_phase("verify", "high", "max"), base + "#max")
        self.assertEqual(opencode_flash.model_for_phase("review"), base)
        self.assertEqual(opencode_flash.model_for_phase("verify"), base)
        with self.assertRaises(ValueError):
            opencode_flash.model_for_phase("other")
        with self.assertRaises(ValueError):
            opencode_flash.model_for_phase("review", "bogus", "max")
        with self.assertRaises(ValueError):
            opencode_flash.BridgeServer(lambda prompt, model: "{}", review_effort="extreme")
        with self.assertRaises(ValueError):
            opencode_flash.BridgeServer(lambda prompt, model: "{}", verify_effort="High")

    def test_request_phase_uses_parsed_top_level_candidates_only(self) -> None:
        def body(user: Any) -> Dict[str, Any]:
            return {
                "messages": [
                    {"role": "system", "content": "candidates"},
                    {"role": "user", "content": user},
                ]
            }

        self.assertEqual(opencode_flash.request_phase(body('{"files":[]}')), "review")
        self.assertEqual(opencode_flash.request_phase(body('{"candidates":[]}')), "verify")
        self.assertEqual(opencode_flash.request_phase(body('{"candidates":null}')), "verify")
        # Only the parsed top-level key decides: no substring/quote/nesting heuristics.
        for user in (
            '{"note":"candidates","files":[{"x":"\\"candidates\\""}]}',
            '{"payload":{"candidates":[]}}',
            '{"files":[{"candidates":[]}]}',
        ):
            with self.subTest(user=user):
                self.assertEqual(opencode_flash.request_phase(body(user)), "review")
        for user in (
            '{"candidates":[]} trailing',
            "candidates",
            "```json\n{\"candidates\":[]}\n```",
            '[{"candidates":[]}]',
            '"candidates"',
            "",
        ):
            with self.subTest(user=user):
                with self.assertRaises(opencode_flash.BridgeError) as ctx:
                    opencode_flash.request_phase(body(user))
                self.assertEqual(ctx.exception.category, "protocol")
        # Content parts are concatenated before the JSON parse.
        parts = {
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": '{"candidates":'}, {"type": "text", "text": "[]}"}]}
            ]
        }
        self.assertEqual(opencode_flash.request_phase(parts), "verify")
        for messages in ([{"role": "system", "content": '{"candidates":[]}'}], []):
            with self.subTest(messages=messages):
                with self.assertRaises(opencode_flash.BridgeError) as ctx:
                    opencode_flash.request_phase({"messages": messages})
                self.assertEqual(ctx.exception.category, "protocol")


class BridgeServerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.prompts: List[str] = []
        self.models: List[str] = []

    def _opener(self, prompt: str, model: str) -> str:
        self.prompts.append(prompt)
        self.models.append(model)
        return '{"findings":[]}'

    def _post_body(self, user: str = '{"files":[]}') -> Dict[str, Any]:
        return {
            "model": opencode_flash.MODEL,
            "messages": [
                {"role": "system", "content": "SYSTEM"},
                {"role": "user", "content": user},
            ],
        }

    def test_round_trip_returns_chat_completion_with_opencode_text(self) -> None:
        server = opencode_flash.BridgeServer(self._opener).start()
        try:
            self.assertRegex(server.base_url, r"^http://127\.0\.0\.1:\d+/v1$")
            self.assertGreaterEqual(len(server.token), 32)
            self.assertNotIn(server.token, server.base_url)
            status, payload = _http_post(server.base_url + "/chat/completions", server.token, self._post_body())
        finally:
            server.stop()
        self.assertEqual(status, 200)
        self.assertEqual(payload["object"], "chat.completion")
        self.assertEqual(payload["model"], opencode_flash.MODEL)
        choice = payload["choices"][0]
        self.assertEqual(choice["finish_reason"], "stop")
        self.assertEqual(choice["message"], {"role": "assistant", "content": '{"findings":[]}'})
        self.assertEqual(
            self.prompts,
            [opencode_flash.PROMPT_HEADER + "SYSTEM" + "\n\nUser data:\n" + '{"files":[]}'],
        )
        self.assertEqual(self.models, [opencode_flash.MODEL])

    def test_effort_variants_are_selected_by_parsed_phase_and_counted(self) -> None:
        server = opencode_flash.BridgeServer(
            self._opener, review_effort="low", verify_effort="max"
        ).start()
        try:
            url = server.base_url + "/chat/completions"
            for user in (
                '{"files":[]}',
                '{"files":[],"candidates":[]}',
                '{"note":"candidates"}',
            ):
                status, _ = _http_post(url, server.token, self._post_body(user))
                self.assertEqual(status, 200)
            self.assertEqual(server.phase_counts, {"review": 2, "verify": 1})
            self.assertEqual(server.phase_model("review"), opencode_flash.MODEL + "#low")
            self.assertEqual(server.phase_model("verify"), opencode_flash.MODEL + "#max")
        finally:
            server.stop()
        self.assertEqual(
            self.models,
            [opencode_flash.MODEL + "#low", opencode_flash.MODEL + "#max", opencode_flash.MODEL + "#low"],
        )

    def test_non_json_user_payload_is_protocol_error_without_opener_call(self) -> None:
        server = opencode_flash.BridgeServer(self._opener).start()
        try:
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                status, payload = _http_post(
                    server.base_url + "/chat/completions", server.token, self._post_body("candidates")
                )
            self.assertEqual(status, 502)
            self.assertEqual(payload["error"]["code"], "protocol")
            self.assertIn("not a JSON object", payload["error"]["message"])
            self.assertEqual(server.phase_counts, {"review": 0, "verify": 0})
        finally:
            server.stop()
        self.assertEqual(self.prompts, [])
        self.assertEqual(self.models, [])

    def test_tokens_are_random_per_server(self) -> None:
        first = opencode_flash.BridgeServer(self._opener)
        second = opencode_flash.BridgeServer(self._opener)
        self.assertNotEqual(first.token, second.token)

    def test_wrong_or_missing_token_is_rejected_without_calling_opener(self) -> None:
        server = opencode_flash.BridgeServer(self._opener).start()
        try:
            url = server.base_url + "/chat/completions"
            for token in (None, "", "wrong", server.token + "x", "Basic " + server.token):
                with self.subTest(token=token):
                    status, payload = _http_post(url, token, self._post_body())
                    self.assertEqual(status, 401)
                    self.assertIn("error", payload)
                    self.assertNotIn(server.token, json.dumps(payload))
        finally:
            server.stop()
        self.assertEqual(self.prompts, [])

    def test_other_paths_and_methods_are_not_proxied(self) -> None:
        server = opencode_flash.BridgeServer(self._opener).start()
        try:
            status, _ = _http_post(server.base_url + "/models", server.token, self._post_body())
            self.assertEqual(status, 404)
            status, _ = _http_post(server.base_url + "/chat/completions/extra", server.token, self._post_body())
            self.assertEqual(status, 404)
            status, _ = _http_get(server.base_url + "/chat/completions")
            self.assertEqual(status, 405)
        finally:
            server.stop()
        self.assertEqual(self.prompts, [])

    def test_malformed_requests_are_rejected_without_calling_opener(self) -> None:
        server = opencode_flash.BridgeServer(self._opener).start()
        try:
            url = server.base_url + "/chat/completions"
            status, _ = _http_post(url, server.token, raw=b"{not json")
            self.assertEqual(status, 400)
            status, _ = _http_post(url, server.token, raw=b"[]")
            self.assertEqual(status, 400)
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                status, payload = _http_post(url, server.token, {"messages": [{"role": "system", "content": "x"}]})
            self.assertEqual(status, 502)
            self.assertEqual(payload["error"]["code"], "protocol")
            self.assertIn("opencode bridge [protocol]", payload["error"]["message"])
            self.assertIn("no user message", payload["error"]["message"])
            self.assertIn("[protocol]", err.getvalue())
        finally:
            server.stop()
        self.assertEqual(self.prompts, [])

    def test_opencode_failure_becomes_categorised_bad_gateway(self) -> None:
        calls: List[str] = []

        def opener(prompt: str, model: str) -> str:
            calls.append(prompt)
            if len(calls) == 1:
                raise opencode_flash.BridgeError("tool", "opencode produced forbidden event 'tool_use'")
            if len(calls) == 2:
                raise opencode_flash.BridgeError("timeout", "opencode run timed out after 165 seconds")
            return '{"verdicts":[]}'

        server = opencode_flash.BridgeServer(opener).start()
        try:
            url = server.base_url + "/chat/completions"
            for category, needle in (("tool", "tool_use"), ("timeout", "timed out")):
                err = io.StringIO()
                with contextlib.redirect_stderr(err):
                    status, payload = _http_post(url, server.token, self._post_body())
                self.assertEqual(status, 502)
                error = payload["error"]
                self.assertEqual(error["code"], category)
                self.assertEqual(error["type"], "opencode_bridge_error")
                self.assertTrue(error["message"].startswith("opencode bridge [%s]: " % category))
                self.assertIn(needle, error["message"])
                self.assertIn("[%s]" % category, err.getvalue())
                self.assertNotIn(server.token, json.dumps(payload))
            status, payload = _http_post(url, server.token, self._post_body())
            self.assertEqual(status, 200)
            self.assertEqual(payload["choices"][0]["message"]["content"], '{"verdicts":[]}')
        finally:
            server.stop()
        self.assertEqual(len(calls), 3)

    def test_empty_opener_answer_is_an_error(self) -> None:
        server = opencode_flash.BridgeServer(lambda prompt, model: "   ")
        with self.assertRaises(opencode_flash.BridgeError) as ctx:
            server.complete(self._post_body())
        self.assertEqual(ctx.exception.category, "protocol")
        with self.assertRaises(RuntimeError):
            server.base_url


class RunOpencodeTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="opencode-flash-test-")
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)

    def _fake(self, mode: str) -> Tuple[Path, Path]:
        return _write_fake_opencode(self.tmp / ("bin-" + mode), mode)

    def test_invokes_standalone_no_tool_agent_with_project_config_in_empty_cwd(self) -> None:
        fake, record_path = self._fake("echo")
        with mock.patch.dict(os.environ, {"LOCAL_BRIDGE_TOKEN": "token-that-must-not-leak"}, clear=False):
            text = opencode_flash.run_opencode("PROMPT BODY", opencode=str(fake))
        self.assertEqual(text, "first-second")
        records = _records(record_path)
        self.assertEqual(len(records), 1)
        record = records[0]
        self.assertEqual(
            record["argv"],
            [
                "run",
                "--standalone",
                "--archived",
                "--title",
                "Ordnung: synthetic review",
                "--agent",
                "ordnung-synthetic",
                "--model",
                "opencode-go/deepseek-v4.1-flash",
                "--format",
                "json",
                "PROMPT BODY",
            ],
        )
        _assert_no_tool_config(self, record["config"])
        self.assertEqual(record["cwd_entries"], ["opencode.jsonc"])
        self.assertEqual(record["stdin"], "")
        cwd = Path(record["cwd"]).resolve()
        self.assertFalse(cwd.is_relative_to(BENCH_DIR.resolve()))
        self.assertFalse(cwd.exists())
        raw = record_path.read_text(encoding="utf-8")
        self.assertNotIn("token-that-must-not-leak", raw)
        self.assertTrue(
            set(record["env"]) - SYSTEM_INJECTED_ENV <= set(opencode_flash.OPENCODE_ENV_ALLOWLIST)
        )
        for name in ("LOCAL_BRIDGE_TOKEN", "OPENAI_API_KEY", "OPENCODE_CONFIG_CONTENT"):
            self.assertNotIn(name, record["env"])
        self.assertEqual(
            opencode_flash.opencode_command("PROMPT BODY", opencode=str(fake))[1:],
            record["argv"],
        )

    def test_environment_is_minimized_but_keeps_login_locations(self) -> None:
        fake, record_path = self._fake("echo")
        source = {
            "PATH": "/usr/bin:/bin",
            "HOME": "/home/synthetic-user",
            "XDG_DATA_HOME": "/home/synthetic-user/.local/share",
            "XDG_CONFIG_HOME": "/home/synthetic-user/.config",
            "XDG_STATE_HOME": "/home/synthetic-user/.local/state",
            "XDG_CACHE_HOME": "/home/synthetic-user/.cache",
            "TMPDIR": "/tmp/synthetic",
            "LANG": "en_US.UTF-8",
            "OPENAI_API_KEY": "sk-secret-value",
            "ANTHROPIC_API_KEY": "anthropic-secret-value",
            "AWS_SECRET_ACCESS_KEY": "aws-secret-value",
            "GITHUB_TOKEN": "ghp-secret-value",
            "LOCAL_BRIDGE_TOKEN": "bridge-secret-value",
            "OPENCODE_CONFIG_CONTENT": '{"permissions":[]}',
            "HTTPS_PROXY": "http://user:proxy-secret@proxy.invalid:8080",
            "SSH_AUTH_SOCK": "/tmp/agent.sock",
        }
        with mock.patch.dict(os.environ, source, clear=True):
            text = opencode_flash.run_opencode("P", opencode=str(fake))
        self.assertEqual(text, "first-second")
        record = _records(record_path)[0]
        self.assertEqual(
            set(record["env"]) - SYSTEM_INJECTED_ENV,
            {"PATH", "HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "TMPDIR", "LANG"},
        )
        self.assertTrue(
            set(record["env"]) - SYSTEM_INJECTED_ENV <= set(opencode_flash.OPENCODE_ENV_ALLOWLIST)
        )
        # OpenCode Go file login lives under HOME/XDG_DATA_HOME and stays usable.
        self.assertEqual(record["env"]["HOME"], "/home/synthetic-user")
        self.assertEqual(record["env"]["XDG_DATA_HOME"], "/home/synthetic-user/.local/share")
        raw = record_path.read_text(encoding="utf-8")
        for secret in (
            "sk-secret-value",
            "anthropic-secret-value",
            "aws-secret-value",
            "ghp-secret-value",
            "bridge-secret-value",
            "proxy-secret",
            "SSH_AUTH_SOCK",
            "OPENCODE_CONFIG_CONTENT",
        ):
            self.assertNotIn(secret, raw)
        self.assertEqual(opencode_flash.opencode_environment({"HOME": "/h", "OPENAI_API_KEY": "x"}), {"HOME": "/h"})

    def test_non_zero_exit_is_protocol_error_without_stderr_echo(self) -> None:
        fake, _ = self._fake("fail")
        with self.assertRaises(opencode_flash.BridgeError) as ctx:
            opencode_flash.run_opencode("P", opencode=str(fake))
        self.assertEqual(ctx.exception.category, "protocol")
        self.assertIn("exited with code 3", str(ctx.exception))
        self.assertNotIn("do-not-echo-this-stderr", str(ctx.exception))
        self.assertNotIn("sk-secret-value", str(ctx.exception))

    def test_tool_use_output_is_a_tool_error(self) -> None:
        for mode in ("tool_use", "step_tool"):
            with self.subTest(mode=mode):
                fake, _ = self._fake(mode)
                with self.assertRaises(opencode_flash.BridgeError) as ctx:
                    opencode_flash.run_opencode("P", opencode=str(fake))
                self.assertEqual(ctx.exception.category, "tool")

    def test_timeout_is_a_timeout_error_and_kills_the_cli(self) -> None:
        fake, _ = self._fake("sleep")
        started = time.monotonic()
        with self.assertRaises(opencode_flash.BridgeError) as ctx:
            opencode_flash.run_opencode("P", opencode=str(fake), timeout=0.5)
        elapsed = time.monotonic() - started
        self.assertEqual(ctx.exception.category, "timeout")
        self.assertIn("timed out", str(ctx.exception))
        self.assertLess(elapsed, 10.0)

    def test_model_variant_is_passed_to_opencode(self) -> None:
        fake, record_path = self._fake("echo")
        text = opencode_flash.run_opencode("P", opencode=str(fake), model=opencode_flash.MODEL + "#max")
        self.assertEqual(text, "first-second")
        argv = _records(record_path)[0]["argv"]
        self.assertEqual(argv[argv.index("--model") + 1], opencode_flash.MODEL + "#max")

    def test_missing_opencode_executable_is_a_protocol_error(self) -> None:
        with self.assertRaises(opencode_flash.BridgeError) as ctx:
            opencode_flash.run_opencode("P", opencode=str(self.tmp / "missing-opencode"))
        self.assertEqual(ctx.exception.category, "protocol")
        self.assertIn("cannot start opencode", str(ctx.exception))


class CommandAndApprovalTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="opencode-flash-test-")
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)

    def test_build_benchmark_command_uses_fixed_live_loopback_flags(self) -> None:
        command = opencode_flash.build_benchmark_command(
            "http://127.0.0.1:4321/v1",
            ordnung="target/release/ordnung",
            manifest="cases.json",
            report="out.json",
            cases=["case-a", "case-b"],
        )
        self.assertEqual(command, [
            sys.executable,
            str(opencode_flash.BENCHMARK_SCRIPT),
            "--live",
            "--approve-external-api",
            "--base-url",
            "http://127.0.0.1:4321/v1",
            "--model",
            "opencode-go/deepseek-v4.1-flash",
            "--api-key-env",
            "LOCAL_BRIDGE_TOKEN",
            "--verify",
            "on",
            "--timeout-seconds",
            "180",
            "--run-timeout",
            "390",
            "--ordnung",
            "target/release/ordnung",
            "--manifest",
            "cases.json",
            "--report",
            "out.json",
            "--case",
            "case-a",
            "--case",
            "case-b",
        ])

    def test_ordnung_flag_is_optional(self) -> None:
        command = opencode_flash.build_benchmark_command("http://127.0.0.1:9/v1")
        self.assertNotIn("--ordnung", command)
        self.assertEqual(command[-2:], ["--report", "-"])
        self.assertEqual(
            command[command.index("--manifest") + 1], str(opencode_flash.DEFAULT_MANIFEST)
        )

    def test_effort_flags_are_strict_choices_and_default_keeps_base_model(self) -> None:
        parser = opencode_flash.build_parser()
        defaults = parser.parse_args(["--approve-opencode-go"])
        self.assertEqual((defaults.review_effort, defaults.verify_effort), ("default", "default"))
        parsed = parser.parse_args(
            ["--approve-opencode-go", "--review-effort", "high", "--verify-effort", "max"]
        )
        self.assertEqual((parsed.review_effort, parsed.verify_effort), ("high", "max"))
        for flag in ("--review-effort", "--verify-effort"):
            for good in ("default", "low", "high", "max"):
                self.assertEqual(getattr(parser.parse_args([flag, good]), flag[2:].replace("-", "_")), good)
            for bad in ("HIGH", "medium", "none", "default#high", "high#max", "", " high"):
                with self.subTest(flag=flag, bad=bad):
                    with contextlib.redirect_stderr(io.StringIO()):
                        with self.assertRaises(SystemExit) as ctx:
                            parser.parse_args(["--approve-opencode-go", flag, bad])
                    self.assertEqual(ctx.exception.code, 2)
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as ctx:
                parser.parse_args(["--approve-opencode-go", "--review-eff", "high"])
            self.assertEqual(ctx.exception.code, 2)

    def test_invalid_effort_is_rejected_before_any_run(self) -> None:
        with mock.patch.object(opencode_flash, "run", side_effect=AssertionError("must not run")):
            with contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as ctx:
                    opencode_flash.main(["--approve-opencode-go", "--review-effort", "turbo"])
                self.assertEqual(ctx.exception.code, 2)
        command = opencode_flash.build_benchmark_command("http://127.0.0.1:9/v1")
        # benchmark.py always gets the base model ID, never a #variant.
        self.assertEqual(command[command.index("--model") + 1], opencode_flash.MODEL)
        self.assertNotIn("#", command[command.index("--model") + 1])

    def test_no_tool_config_and_environment_allowlist_keep_login_usable(self) -> None:
        _assert_no_tool_config(self, opencode_flash.NO_TOOL_CONFIG)
        for name in ("HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "PATH"):
            self.assertIn(name, opencode_flash.OPENCODE_ENV_ALLOWLIST)
        for name in ("LOCAL_BRIDGE_TOKEN", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OPENCODE_CONFIG_CONTENT"):
            self.assertNotIn(name, opencode_flash.OPENCODE_ENV_ALLOWLIST)

    def test_refuses_without_approval_before_starting_anything(self) -> None:
        with mock.patch.object(
            opencode_flash, "BridgeServer", side_effect=AssertionError("server must not start")
        ), mock.patch.object(
            opencode_flash.subprocess, "run", side_effect=AssertionError("benchmark must not run")
        ), mock.patch.object(
            opencode_flash, "run", side_effect=AssertionError("run() must not be called")
        ):
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = opencode_flash.main(
                    ["--manifest", str(opencode_flash.DEFAULT_MANIFEST), "--report", str(self.tmp / "r.json")]
                )
        self.assertEqual(code, 2)
        self.assertEqual(out.getvalue(), "")
        self.assertIn("--approve-opencode-go", err.getvalue())
        self.assertFalse((self.tmp / "r.json").exists())

    def test_abbreviated_approval_flag_does_not_count_as_approval(self) -> None:
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            with self.assertRaises(SystemExit) as ctx:
                opencode_flash.main(
                    ["--approve-opencode", "--manifest", str(opencode_flash.DEFAULT_MANIFEST)]
                )
        self.assertEqual(ctx.exception.code, 2)
        self.assertIn("--approve-opencode-go", err.getvalue())

    def test_missing_manifest_is_rejected_before_any_run(self) -> None:
        err = io.StringIO()
        with mock.patch.object(opencode_flash, "run", side_effect=AssertionError("must not run")):
            with contextlib.redirect_stderr(err):
                code = opencode_flash.main(
                    ["--approve-opencode-go", "--manifest", str(self.tmp / "missing.json")]
                )
        self.assertEqual(code, 2)
        self.assertIn("manifest not found", err.getvalue())

    def test_missing_opencode_cli_is_rejected_before_any_run(self) -> None:
        err = io.StringIO()
        with mock.patch.object(opencode_flash.shutil, "which", return_value=None), mock.patch.object(
            opencode_flash, "run", side_effect=AssertionError("must not run")
        ):
            with contextlib.redirect_stderr(err):
                code = opencode_flash.main(
                    ["--approve-opencode-go", "--manifest", str(opencode_flash.DEFAULT_MANIFEST)]
                )
        self.assertEqual(code, 2)
        self.assertIn("opencode", err.getvalue())
        self.assertNotIn("LOCAL_BRIDGE_TOKEN=", err.getvalue())


@unittest.skipUnless(HAS_BINARY, "ordnung binary not available; build it to run end-to-end tests")
class FakeCliEndToEndTests(unittest.TestCase):
    """Real benchmark.py + real ordnung, fake opencode CLI, loopback only."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="opencode-flash-e2e-")
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.report = self.tmp / "report.json"
        manifest = benchmark.load_manifest(benchmark.DEFAULT_MANIFEST)
        case = next(item for item in manifest["cases"] if item["id"] == "php-negative-refund")
        self.anchors = {loc["path"]: loc["line"] for loc in case["defect"]["locations"]}

    def _run_wrapper(self, mode: str, extra: Tuple[str, ...] = ()) -> Tuple[int, str, str, Path]:
        bin_dir = self.tmp / ("bin-" + mode + "".join(extra).replace("-", ""))
        fake, record_path = _write_fake_opencode(bin_dir, mode, self.anchors)
        env = {
            "PATH": str(fake.parent) + os.pathsep + os.environ.get("PATH", ""),
            "LOCAL_BRIDGE_TOKEN": "parent-token-must-not-leak",
        }
        argv = [
            "--approve-opencode-go",
            "--ordnung",
            str(BINARY),
            "--manifest",
            str(benchmark.DEFAULT_MANIFEST),
            "--report",
            str(self.report),
            "--case",
            "php-negative-refund",
        ] + list(extra)
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, env, clear=False):
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = opencode_flash.main(argv)
        return code, out.getvalue(), err.getvalue(), record_path

    def _assert_clean_invocation(self, record: Dict[str, Any], expected_model: str) -> str:
        self.assertEqual(
            record["argv"][:-1],
            [
                "run",
                "--standalone",
                "--archived",
                "--title",
                "Ordnung: synthetic review",
                "--agent",
                "ordnung-synthetic",
                "--model",
                expected_model,
                "--format",
                "json",
            ],
        )
        _assert_no_tool_config(self, record["config"])
        self.assertEqual(record["cwd_entries"], ["opencode.jsonc"])
        self.assertEqual(record["stdin"], "")
        self.assertFalse(Path(record["cwd"]).resolve().is_relative_to(BENCH_DIR.resolve()))
        for name in (
            "LOCAL_BRIDGE_TOKEN",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "OPENCODE_CONFIG_CONTENT",
        ):
            self.assertNotIn(name, record["env"])
        self.assertNotIn("parent-token-must-not-leak", json.dumps(record))
        self.assertTrue(
            set(record["env"]) - SYSTEM_INJECTED_ENV <= set(opencode_flash.OPENCODE_ENV_ALLOWLIST)
        )
        self.assertEqual(record["env"].get("HOME"), os.environ.get("HOME"))
        prompt = record["argv"][-1]
        self.assertTrue(prompt.startswith(opencode_flash.PROMPT_HEADER))
        self.assertIn(opencode_flash.USER_DATA_MARKER, prompt)
        return prompt

    def test_wrapper_runs_real_benchmark_review_and_verify_through_fake_cli(self) -> None:
        code, out, err, record_path = self._run_wrapper("review")
        self.assertEqual(code, 0, out + err)
        self.assertTrue(self.report.is_file(), out + err)
        report = json.loads(self.report.read_text(encoding="utf-8"))
        self.assertEqual(report["exit_code"], 0)
        self.assertEqual(report["status"], "complete")
        self.assertEqual(report["mode"]["kind"], "live")
        self.assertTrue(report["mode"]["model_quality_measured"])
        llm = report["config"]["llm"]
        self.assertEqual(llm["model"], opencode_flash.MODEL)
        self.assertEqual(llm["api_key_env"], "LOCAL_BRIDGE_TOKEN")
        self.assertEqual(llm["opencode_variants"], {"review": opencode_flash.MODEL,
                                                   "verify": opencode_flash.MODEL})
        self.assertEqual(llm["verify_mode"], "on")
        self.assertEqual(llm["timeout_seconds"], 180)
        self.assertEqual(report["verification"]["requested_mode"], "on")
        self.assertTrue(report["metrics"]["valid"])
        self.assertEqual(report["metrics"]["true_positives"], 1)
        self.assertEqual(report["metrics"]["false_alarms_on_fixes"], 1)
        self.assertEqual(len(report["cases"]), 1)
        self.assertEqual(report["cases"][0]["id"], "php-negative-refund")
        self.assertNotIn("parent-token-must-not-leak", out + err)

        records = _records(record_path)
        self.assertGreaterEqual(len(records), 4)
        counts = {"review": 0, "verify": 0}
        for record in records:
            prompt = self._assert_clean_invocation(record, opencode_flash.MODEL)
            payload = json.loads(prompt.split(opencode_flash.USER_DATA_MARKER, 1)[1])
            counts["verify" if "candidates" in payload else "review"] += 1
        self.assertEqual(set(counts), {"review", "verify"})
        self.assertIn("efforts: review=default (%s), verify=default (%s)" % (opencode_flash.MODEL, opencode_flash.MODEL), err)
        matches = re.findall(r"requests per phase: review=(\d+) verify=(\d+)", err)
        self.assertTrue(matches)
        self.assertEqual(tuple(int(v) for v in matches[-1]), (counts["review"], counts["verify"]))
        self.assertEqual(sum(counts.values()), len(records))
        raw_records = record_path.read_text(encoding="utf-8")
        self.assertNotIn("parent-token-must-not-leak", raw_records)
        self.assertNotIn("LOCAL_BRIDGE_TOKEN", raw_records)

    def test_effort_flags_route_two_phases_to_variants_and_print_counts(self) -> None:
        code, out, err, record_path = self._run_wrapper(
            "review", ("--review-effort", "high", "--verify-effort", "max")
        )
        self.assertEqual(code, 0, out + err)
        report = json.loads(self.report.read_text(encoding="utf-8"))
        # benchmark.py and its report keep the base model ID.
        self.assertEqual(report["config"]["llm"]["model"], opencode_flash.MODEL)
        self.assertEqual(report["config"]["llm"]["opencode_variants"], {
            "review": opencode_flash.MODEL + "#high",
            "verify": opencode_flash.MODEL + "#max",
        })
        self.assertTrue(report["metrics"]["valid"])
        self.assertEqual(report["metrics"]["true_positives"], 1)
        records = _records(record_path)
        counts = {"review": 0, "verify": 0}
        for record in records:
            payload = json.loads(record["argv"][-1].split(opencode_flash.USER_DATA_MARKER, 1)[1])
            phase = "verify" if "candidates" in payload else "review"
            counts[phase] += 1
            expected_model = opencode_flash.MODEL + ("#max" if phase == "verify" else "#high")
            self._assert_clean_invocation(record, expected_model)
        self.assertGreater(counts["review"], 0)
        self.assertGreater(counts["verify"], 0)
        self.assertIn("review=high (%s#high)" % opencode_flash.MODEL, err)
        self.assertIn("verify=max (%s#max)" % opencode_flash.MODEL, err)
        matches = re.findall(r"requests per phase: review=(\d+) verify=(\d+)", err)
        self.assertTrue(matches)
        self.assertEqual(tuple(int(v) for v in matches[-1]), (counts["review"], counts["verify"]))
        self.assertEqual(sum(counts.values()), len(records))

    def test_tool_use_aborts_and_benchmark_reports_an_operational_error(self) -> None:
        code, out, err, record_path = self._run_wrapper("tool_use")
        self.assertEqual(code, 2, out + err)
        report = json.loads(self.report.read_text(encoding="utf-8"))
        self.assertEqual(report["exit_code"], 2)
        self.assertNotEqual(report["status"], "complete")
        self.assertFalse(report["metrics"]["valid"])
        self.assertEqual(report["mode"]["kind"], "live")
        # The safe category is visible to the user and in the benchmark error.
        self.assertIn("[tool]", out + err)
        # ordnung may retry a failed request; every attempt must be clean.
        records = _records(record_path)
        self.assertGreaterEqual(len(records), 1)
        for record in records:
            self._assert_clean_invocation(record, opencode_flash.MODEL)


if __name__ == "__main__":
    unittest.main()
