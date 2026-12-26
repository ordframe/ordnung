#!/usr/bin/env python3
"""Run the ordnung review benchmark through OpenCode Go (deepseek-v4.1-flash).

``benchmark.py --live`` speaks the OpenAI chat-completions protocol to a
user-supplied endpoint.  OpenCode has no such endpoint, so this wrapper starts
a temporary loopback-only bridge (``127.0.0.1``, ephemeral port, random bearer
token) and runs ``benchmark.py --live --approve-external-api ...`` against it.
For every ``POST /v1/chat/completions`` the bridge combines the system and user
messages into one prompt and asks the local ``opencode`` CLI for an answer:

    opencode run --standalone --archived --title 'Ordnung: synthetic review' \
        --agent ordnung-synthetic --model opencode-go/deepseek-v4.1-flash \
        --format json PROMPT

Tool use is blocked up front, following the OpenCode V2 documentation
(https://opencode.ai/docs/permissions, /policies, /agents, /config):

- Every invocation gets a fresh empty temporary working directory containing
  only a generated project ``opencode.jsonc``.  Global OpenCode config is
  never edited.
- That project config denies every permission action for all agents and for
  the dedicated primary agent ``ordnung-synthetic`` (mode ``primary``,
  ``steps: 1``, deny-all rules).  Agent rules are appended last, so this
  agent's deny overrides global allow rules.
- Hard-deny policies are added for ``tool.use``, ``mcp.use``, ``skill.use``,
  ``plugin.use`` and ``websearch.use`` (resource ``*``), and ``mcp.servers``
  is emptied.  MCP servers, skills and plugins delivered by other config are
  removed/blocked "however configured"; Console/Go login itself is not denied.
- ``--agent ordnung-synthetic`` selects the no-tool agent, and ``--standalone``
  uses a private OpenCode server so the user's shared background service and
  its sessions are not touched.
- The CLI receives a minimal allowlisted environment (PATH, HOME, XDG dirs,
  temp dir, locale, terminal basics).  HOME/XDG stay so the existing OpenCode
  Go login in the user's data directory keeps working.  Provider keys that
  exist only as environment variables, cloud credentials and the bridge token
  are not passed; log in with ``opencode auth login`` instead.

The CLI runs in that temp directory with stdin connected to /dev/null and a
timeout of 165 seconds.  Its JSONL events are assembled from ``text`` events;
a ``step_finish`` event with ``part.reason == "stop"`` is required.  Tool-use
events, error/unknown events, non-zero exit codes, malformed JSONL, a missing
stop event or empty text abort the response with one of three safe error
categories: ``timeout``, ``tool`` or ``protocol``.  Raw stderr and prompts are
never echoed.  The bridge returns an ordinary chat-completion envelope on
success, so scoring and the report format stay exactly those of
``benchmark.py``.

Safety properties:
- The bridge is disabled unless ``--approve-opencode-go`` is passed.  Without
  it nothing is started and no subprocess runs.
- The random bridge token is generated in memory, handed only to the
  ``benchmark.py`` subprocess via ``LOCAL_BRIDGE_TOKEN`` and never enters the
  opencode environment.  It is never printed or written to disk.
- This tool reads no credentials or OpenCode auth files.  It only runs the
  already configured ``opencode`` CLI.
- Only loopback HTTP is used between ``ordnung`` and the bridge.

Residual risks: the permissions/policies above are OpenCode configuration, not
an OS sandbox.  A machine-wide/system config, managed policy, Console policy
or globally installed plugin can still add or override rules (broader policy
sources are evaluated later, and plugins run with the user's authority), and
OpenCode releases before 2.2.6 ignore some of these policy actions.  This
wrapper is designed for OpenCode V2 (checked against 2.6.x docs); it also
rejects unexpected CLI output, but it cannot contain a compromised
``opencode`` binary or a provider-side failure.  Run it as an unprivileged
user, keep OpenCode updated, and review global config/plugins if that matters.

Intended use: only with your own trustworthy, synthetic benchmark fixtures.
The fixture text is sent to OpenCode Go through your ``opencode`` CLI; the
wrapper does not judge whether a manifest is safe to share.  Usage:

    python3 benchmarks/opencode_flash.py --approve-opencode-go \
        --ordnung target/release/ordnung \
        --manifest benchmarks/cases.json \
        --report benchmarks/results/opencode-flash.json [--case ID ...] \
        [--review-effort default|low|high|max] \
        [--verify-effort default|low|high|max]

``--review-effort`` and ``--verify-effort`` select OpenCode V2 model variants
without changing benchmark.py's base model ID.  ``default`` uses the base model
(``opencode-go/deepseek-v4.1-flash``) exactly as before; ``low``/``high``/``max``
append ``#low``/``#high``/``#max``.  The phase is taken strictly from the parsed
JSON user payload: a top-level ``candidates`` key marks a verify request, every
other JSON object is a review request (no substring search).  The chosen efforts
and the request count per phase are printed to stderr.

The wrapper's exit code is the exit code of ``benchmark.py`` (0 success,
1 quality-gate failure, 2 setup or run error); its own preflight errors also
return 2 and print to stderr.  Standard library only (Python 3.9+).
"""

from __future__ import annotations

import argparse
import hmac
import json
import os
import secrets
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable, Dict, List, Mapping, Optional, Sequence, Tuple

BENCH_DIR = Path(__file__).resolve().parent
BENCHMARK_SCRIPT = BENCH_DIR / "benchmark.py"
DEFAULT_MANIFEST = BENCH_DIR / "cases.json"

MODEL = "opencode-go/deepseek-v4.1-flash"
EFFORT_CHOICES = ("default", "low", "high", "max")
DEFAULT_EFFORT = "default"
PHASES = ("review", "verify")
SESSION_TITLE = "Ordnung: synthetic review"
NO_TOOL_AGENT = "ordnung-synthetic"
PROMPT_HEADER = (
    "Do not use tools, read files or modify anything. Return only the requested JSON.\n"
)
USER_DATA_MARKER = "\n\nUser data:\n"

TOKEN_ENV = "LOCAL_BRIDGE_TOKEN"
OPENCODE_TIMEOUT_SECONDS = 165.0
REQUEST_TIMEOUT_SECONDS = "180"
RUN_TIMEOUT_SECONDS = "390"
ERROR_CATEGORIES = ("timeout", "tool", "protocol")

MAX_REQUEST_BYTES = 4 * 1024 * 1024

# Minimal environment for the opencode child.  HOME and the XDG directories are
# kept so the existing OpenCode Go login (stored in the user's data directory)
# and user config remain usable.  Provider keys that exist only as environment
# variables, cloud credentials, proxy secrets and the bridge token are dropped
# on purpose; use `opencode auth login` for a file-based provider login.
OPENCODE_ENV_ALLOWLIST = (
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TMP",
    "TEMP",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LANGUAGE",
    "TZ",
)

# Project config written to the isolated temporary cwd; never global config.
# - top-level and agent permissions deny every action (agent rules are applied last)
# - policies hard-deny tools, MCP, skills, plugins and web search
# - the dedicated agent allows exactly one model step
NO_TOOL_CONFIG: Dict[str, Any] = {
    "$schema": "https://opencode.ai/config.json",
    "default_agent": NO_TOOL_AGENT,
    "permissions": [{"action": "*", "resource": "*", "effect": "deny"}],
    "agents": {
        NO_TOOL_AGENT: {
            "description": "Synthetic benchmark responder without tool access",
            "mode": "primary",
            "steps": 1,
            "permissions": [{"action": "*", "resource": "*", "effect": "deny"}],
        }
    },
    "policies": [
        {"action": "tool.use", "resource": "*", "effect": "deny"},
        {"action": "mcp.use", "resource": "*", "effect": "deny"},
        {"action": "skill.use", "resource": "*", "effect": "deny"},
        {"action": "plugin.use", "resource": "*", "effect": "deny"},
        {"action": "websearch.use", "resource": "*", "effect": "deny"},
    ],
    "mcp": {"servers": {}},
}

Opener = Callable[[str, str], str]


class BridgeError(Exception):
    """Safe failure with a category: ``timeout``, ``tool`` or ``protocol``."""

    def __init__(self, category: str, message: str) -> None:
        if category not in ERROR_CATEGORIES:
            raise ValueError("unknown bridge error category %r" % (category,))
        self.category = category
        super().__init__(message)


# ---------------------------------------------------------------------------
# Prompt construction and opencode invocation
# ---------------------------------------------------------------------------


def _message_text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: List[str] = []
        for part in content:
            if isinstance(part, str):
                parts.append(part)
            elif isinstance(part, dict) and isinstance(part.get("text"), str):
                if part.get("type") in (None, "text", "output_text"):
                    parts.append(part["text"])
        return "".join(parts)
    return ""


def build_prompt(body: Mapping[str, Any]) -> str:
    """Turn an OpenAI-style chat request into the single prompt for opencode."""
    messages = body.get("messages")
    if not isinstance(messages, list) or not messages:
        raise BridgeError("protocol", "request has no messages array")
    system_parts: List[str] = []
    user_parts: List[str] = []
    for message in messages:
        if not isinstance(message, dict):
            raise BridgeError("protocol", "request contains a non-object message")
        role = message.get("role")
        text = _message_text(message.get("content"))
        if role in ("system", "developer"):
            system_parts.append(text)
        elif role == "user":
            user_parts.append(text)
        else:
            raise BridgeError("protocol", "unsupported message role %r" % (role,))
    if not any(part.strip() for part in user_parts):
        raise BridgeError("protocol", "request has no user message")
    return (
        PROMPT_HEADER
        + "\n".join(system_parts)
        + USER_DATA_MARKER
        + "\n".join(user_parts)
    )


def validate_effort(value: str, flag: str = "effort") -> str:
    """Strictly validate an effort level; anything but the four choices fails."""
    if not isinstance(value, str) or value not in EFFORT_CHOICES:
        raise ValueError("%s must be one of %s" % (flag, ", ".join(EFFORT_CHOICES)))
    return value


def model_for_effort(effort: str) -> str:
    """Return the base model for ``default`` or its OpenCode V2 ``#variant``."""
    validate_effort(effort)
    if effort == DEFAULT_EFFORT:
        return MODEL
    return "%s#%s" % (MODEL, effort)


def request_phase(body: Mapping[str, Any]) -> str:
    """Return ``verify`` or ``review`` from the parsed JSON user payload.

    Only the top-level key ``candidates`` of the parsed user JSON object marks
    a verify request.  Malformed JSON or non-object payloads are protocol errors;
    there is no substring search over the prompt text.
    """
    messages = body.get("messages")
    if not isinstance(messages, list):
        raise BridgeError("protocol", "request has no messages array")
    user_parts = [
        _message_text(message.get("content"))
        for message in messages
        if isinstance(message, dict) and message.get("role") == "user"
    ]
    if not user_parts or not any(part.strip() for part in user_parts):
        raise BridgeError("protocol", "request has no user message")
    try:
        payload = json.loads("\n".join(user_parts))
    except ValueError:
        raise BridgeError("protocol", "user message is not a JSON object")
    if not isinstance(payload, dict):
        raise BridgeError("protocol", "user message is not a JSON object")
    return "verify" if "candidates" in payload else "review"


def model_for_phase(
    phase: str, review_effort: str = DEFAULT_EFFORT, verify_effort: str = DEFAULT_EFFORT
) -> str:
    """Pick the model variant for a phase: verify effort for candidates, else review."""
    if phase == "verify":
        return model_for_effort(verify_effort)
    if phase == "review":
        return model_for_effort(review_effort)
    raise ValueError("unknown phase %r" % (phase,))


def opencode_environment(source: Optional[Mapping[str, str]] = None) -> Dict[str, str]:
    """Return the minimal allowlisted environment for the opencode child."""
    source = os.environ if source is None else source
    return {name: source[name] for name in OPENCODE_ENV_ALLOWLIST if name in source}


def parse_opencode_events(stdout: str) -> str:
    """Assemble the final answer from ``opencode run --format json`` output.

    Only ``step_start``, ``text`` and ``step_finish`` with reason ``stop`` are
    accepted.  Tool events are reported as category ``tool``; malformed JSONL,
    other error/unknown events, a missing stop event, non-stop reasons or
    empty text are reported as category ``protocol``.
    """
    chunks: List[str] = []
    finished = 0
    for number, raw in enumerate(stdout.splitlines(), 1):
        line = raw.strip()
        if not line:
            continue
        try:
            event = json.loads(line)
        except ValueError:
            raise BridgeError("protocol", "opencode emitted non-JSON output on line %d" % number)
        if not isinstance(event, dict):
            raise BridgeError("protocol", "opencode emitted a non-object event on line %d" % number)
        kind = event.get("type")
        part = event.get("part")
        if kind == "step_start":
            continue
        if kind == "text":
            text = part.get("text") if isinstance(part, dict) else None
            if not isinstance(text, str):
                raise BridgeError("protocol", "opencode text event without string part.text")
            chunks.append(text)
            continue
        if kind == "step_finish":
            reason = part.get("reason") if isinstance(part, dict) else None
            if reason != "stop":
                category = "tool" if reason in ("tool-calls", "tool_use", "tool") else "protocol"
                raise BridgeError(
                    category, "opencode step_finish reason is %r, not 'stop'" % (reason,)
                )
            finished += 1
            continue
        if isinstance(kind, str) and kind.startswith("tool"):
            raise BridgeError("tool", "opencode produced forbidden event %r" % kind)
        raise BridgeError("protocol", "unexpected opencode event %r" % (kind,))
    if finished == 0:
        raise BridgeError("protocol", "opencode output has no step_finish event")
    text = "".join(chunks).strip()
    if not text:
        raise BridgeError("protocol", "opencode produced no text")
    return text


def _kill_process_tree(proc: "subprocess.Popen[str]") -> None:
    try:
        if os.name == "posix":
            os.killpg(proc.pid, signal.SIGKILL)
        else:  # pragma: no cover - the benchmark targets POSIX systems
            proc.kill()
    except OSError:
        pass


def opencode_command(
    prompt: str, opencode: str = "opencode", model: str = MODEL
) -> List[str]:
    """Return the exact argv used for one opencode review request."""
    if not isinstance(model, str) or not model:
        raise ValueError("model must be a non-empty string")
    return [
        opencode,
        "run",
        "--standalone",
        "--archived",
        "--title",
        SESSION_TITLE,
        "--agent",
        NO_TOOL_AGENT,
        "--model",
        model,
        "--format",
        "json",
        prompt,
    ]


def write_project_config(cwd: Path) -> Path:
    """Write the no-tool project config into the isolated working directory."""
    path = cwd / "opencode.jsonc"
    path.write_text(json.dumps(NO_TOOL_CONFIG, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return path


def run_opencode(
    prompt: str,
    *,
    opencode: str = "opencode",
    timeout: float = OPENCODE_TIMEOUT_SECONDS,
    model: str = MODEL,
) -> str:
    """Ask opencode for one final answer inside an isolated temporary directory."""
    environment = opencode_environment()
    command = opencode_command(prompt, opencode, model)
    with tempfile.TemporaryDirectory(prefix="ordnung-opencode-") as temp:
        write_project_config(Path(temp))
        try:
            proc = subprocess.Popen(
                command,
                cwd=temp,
                env=environment,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
                errors="replace",
                start_new_session=(os.name == "posix"),
            )
        except OSError as exc:
            raise BridgeError("protocol", "cannot start opencode: %s" % exc)
        try:
            stdout, _ = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            _kill_process_tree(proc)
            try:
                proc.communicate(timeout=5)
            except subprocess.TimeoutExpired:  # pragma: no cover - defensive
                pass
            raise BridgeError("timeout", "opencode run timed out after %g seconds" % timeout)
        except BaseException:
            _kill_process_tree(proc)
            raise
    if proc.returncode != 0:
        # stderr is deliberately not echoed: it could contain prompts or tokens.
        raise BridgeError("protocol", "opencode run exited with code %s" % proc.returncode)
    return parse_opencode_events(stdout)


# ---------------------------------------------------------------------------
# Loopback bridge
# ---------------------------------------------------------------------------


class _BridgeHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "OrdnungOpenCodeBridge/1.0"

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return

    def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
        raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        try:
            self.wfile.write(raw)
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def _authorized(self, expected_token: str) -> bool:
        supplied = (self.headers.get("Authorization") or "").encode("utf-8")
        expected = ("Bearer " + expected_token).encode("utf-8")
        return hmac.compare_digest(supplied, expected)

    def do_POST(self) -> None:  # noqa: N802 (stdlib handler API)
        bridge: "BridgeServer" = self.server.bridge  # type: ignore[attr-defined]
        if self.path != "/v1/chat/completions":
            self._send_json(404, {"error": {"message": "not found"}})
            return
        if not self._authorized(bridge.token):
            self._send_json(401, {"error": {"message": "unauthorized"}})
            return
        try:
            length = int(self.headers.get("Content-Length", ""))
        except ValueError:
            length = -1
        if length < 0 or length > MAX_REQUEST_BYTES:
            self._send_json(
                411 if length < 0 else 413,
                {"error": {"message": "invalid or missing Content-Length"}},
            )
            return
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            self._send_json(400, {"error": {"message": "request body is not valid JSON"}})
            return
        if not isinstance(body, dict):
            self._send_json(400, {"error": {"message": "request body must be a JSON object"}})
            return
        try:
            content = bridge.complete(body)
        except BridgeError as exc:
            message = "opencode bridge [%s]: %s" % (exc.category, exc)
            print("opencode-flash: bridge error %s" % message, file=sys.stderr, flush=True)
            self._send_json(
                502,
                {
                    "error": {
                        "message": message,
                        "type": "opencode_bridge_error",
                        "code": exc.category,
                    }
                },
            )
            return
        model = body.get("model")
        self._send_json(
            200,
            {
                "id": "chatcmpl-ordnung-opencode-bridge",
                "object": "chat.completion",
                "model": model if isinstance(model, str) and model else MODEL,
                "choices": [
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": content},
                        "finish_reason": "stop",
                    }
                ],
            },
        )

    def do_GET(self) -> None:  # noqa: N802 (stdlib handler API)
        self._send_json(
            405, {"error": {"message": "only POST /v1/chat/completions is supported"}}
        )


class _HTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


class BridgeServer:
    """Loopback-only OpenAI-compatible facade backed by ``opener(prompt, model)``."""

    def __init__(
        self,
        opener: Opener,
        token: Optional[str] = None,
        *,
        review_effort: str = DEFAULT_EFFORT,
        verify_effort: str = DEFAULT_EFFORT,
    ) -> None:
        self.review_effort = validate_effort(review_effort, "review_effort")
        self.verify_effort = validate_effort(verify_effort, "verify_effort")
        self.token = token or secrets.token_urlsafe(32)
        self._opener = opener
        self._httpd: Optional[_HTTPServer] = None
        self._thread: Optional[threading.Thread] = None
        self.port: Optional[int] = None
        self._counts = {phase: 0 for phase in PHASES}
        self._counts_lock = threading.Lock()

    @property
    def base_url(self) -> str:
        if self.port is None:
            raise RuntimeError("bridge server is not running")
        return "http://127.0.0.1:%d/v1" % self.port

    @property
    def phase_counts(self) -> Dict[str, int]:
        with self._counts_lock:
            return dict(self._counts)

    def phase_model(self, phase: str) -> str:
        return model_for_phase(phase, self.review_effort, self.verify_effort)

    def complete(self, body: Mapping[str, Any]) -> str:
        prompt = build_prompt(body)
        phase = request_phase(body)
        model = self.phase_model(phase)
        with self._counts_lock:
            self._counts[phase] += 1
        content = self._opener(prompt, model)
        if not isinstance(content, str) or not content.strip():
            raise BridgeError("protocol", "bridge opener returned no text")
        return content

    def start(self) -> "BridgeServer":
        httpd = _HTTPServer(("127.0.0.1", 0), _BridgeHandler)
        httpd.bridge = self  # type: ignore[attr-defined]
        self._httpd = httpd
        self.port = int(httpd.server_address[1])
        self._thread = threading.Thread(
            target=httpd.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
        )
        self._thread.start()
        return self

    def stop(self) -> None:
        httpd, thread = self._httpd, self._thread
        self._httpd = None
        self._thread = None
        if httpd is not None:
            httpd.shutdown()
            httpd.server_close()
        if thread is not None:
            thread.join(timeout=5)


# ---------------------------------------------------------------------------
# benchmark.py orchestration and CLI
# ---------------------------------------------------------------------------


def build_benchmark_command(
    base_url: str,
    *,
    ordnung: Optional[str] = None,
    manifest: str = str(DEFAULT_MANIFEST),
    report: str = "-",
    cases: Sequence[str] = (),
    benchmark_script: Path = BENCHMARK_SCRIPT,
) -> List[str]:
    """Build the fixed ``benchmark.py --live`` invocation for this bridge."""
    command = [
        sys.executable,
        str(benchmark_script),
        "--live",
        "--approve-external-api",
        "--base-url",
        base_url,
        "--model",
        MODEL,
        "--api-key-env",
        TOKEN_ENV,
        "--verify",
        "on",
        "--timeout-seconds",
        REQUEST_TIMEOUT_SECONDS,
        "--run-timeout",
        RUN_TIMEOUT_SECONDS,
    ]
    if ordnung:
        command += ["--ordnung", ordnung]
    command += ["--manifest", manifest, "--report", report]
    for case_id in cases:
        command += ["--case", case_id]
    return command


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="opencode_flash.py",
        allow_abbrev=False,
        description=(
            "Run benchmarks/benchmark.py --live through OpenCode Go "
            "(deepseek-v4.1-flash) using a temporary loopback bridge."
        ),
        epilog=(
            "Only use synthetic fixtures you trust and are allowed to send to "
            "OpenCode Go. The bridge needs --approve-opencode-go; without it "
            "nothing is started."
        ),
    )
    parser.add_argument(
        "--approve-opencode-go",
        action="store_true",
        help="required: allow sending the local synthetic benchmark prompts to OpenCode Go via `opencode run`",
    )
    parser.add_argument(
        "--ordnung",
        metavar="PATH",
        help="ordnung binary forwarded to benchmark.py (default: benchmark.py's own discovery)",
    )
    parser.add_argument(
        "--manifest",
        default=str(DEFAULT_MANIFEST),
        metavar="PATH",
        help="case manifest (default: benchmarks/cases.json)",
    )
    parser.add_argument(
        "--report",
        default="-",
        metavar="PATH",
        help="JSON report path forwarded to benchmark.py ('-' = stdout, the default)",
    )
    parser.add_argument(
        "--review-effort",
        choices=EFFORT_CHOICES,
        default=DEFAULT_EFFORT,
        metavar="{%s}" % ",".join(EFFORT_CHOICES),
        help="OpenCode V2 variant for review requests: 'default' keeps the base model, others use #<effort> (default: %(default)s)",
    )
    parser.add_argument(
        "--verify-effort",
        choices=EFFORT_CHOICES,
        default=DEFAULT_EFFORT,
        metavar="{%s}" % ",".join(EFFORT_CHOICES),
        help="OpenCode V2 variant for verify requests (top-level 'candidates' in the user JSON): 'default' keeps the base model, others use #<effort> (default: %(default)s)",
    )
    parser.add_argument(
        "--case",
        action="append",
        default=[],
        metavar="ID",
        help="run only this case id (repeatable)",
    )
    return parser


def effort_status(server: BridgeServer) -> str:
    """Safe stderr summary: chosen effort per phase, model variant, request counts."""
    counts = server.phase_counts
    return (
        "efforts: review=%s (%s), verify=%s (%s); requests per phase: review=%d verify=%d"
        % (
            server.review_effort,
            server.phase_model("review"),
            server.verify_effort,
            server.phase_model("verify"),
            counts["review"],
            counts["verify"],
        )
    )


def run(args: argparse.Namespace, *, opencode: str) -> int:
    """Start the bridge, run benchmark.py with an isolated token, then stop."""
    token = secrets.token_urlsafe(32)
    server = BridgeServer(
        lambda prompt, model: run_opencode(prompt, opencode=opencode, model=model),
        token=token,
        review_effort=args.review_effort,
        verify_effort=args.verify_effort,
    )
    server.start()
    try:
        command = build_benchmark_command(
            server.base_url,
            ordnung=args.ordnung,
            manifest=args.manifest,
            report=args.report,
            cases=args.case,
        )
        command.extend(["--opencode-efforts", server.review_effort, server.verify_effort])
        env = dict(os.environ)
        env[TOKEN_ENV] = token
        print(
            "opencode-flash: running benchmark.py --live through loopback bridge "
            "-> OpenCode Go (base model %s); report: %s; %s"
            % (MODEL, args.report, effort_status(server)),
            file=sys.stderr,
            flush=True,
        )
        proc = subprocess.run(command, env=env, stdin=subprocess.DEVNULL)
        return int(proc.returncode)
    finally:
        print("opencode-flash: %s" % effort_status(server), file=sys.stderr, flush=True)
        server.stop()


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    if not args.approve_opencode_go:
        print(
            "opencode-flash: error: refusing to run without --approve-opencode-go; "
            "it is required before synthetic fixtures are sent to OpenCode Go",
            file=sys.stderr,
        )
        return 2
    if not Path(args.manifest).expanduser().is_file():
        print(
            "opencode-flash: error: manifest not found: %s" % args.manifest,
            file=sys.stderr,
        )
        return 2
    if not BENCHMARK_SCRIPT.is_file():
        print(
            "opencode-flash: error: benchmark.py is missing next to this wrapper",
            file=sys.stderr,
        )
        return 2
    opencode = shutil.which("opencode")
    if not opencode:
        print(
            "opencode-flash: error: `opencode` CLI was not found on PATH",
            file=sys.stderr,
        )
        return 2
    try:
        return run(args, opencode=opencode)
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main())
