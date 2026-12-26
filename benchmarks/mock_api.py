"""Loopback OpenAI-compatible mock server for the offline benchmark.

The offline benchmark must exercise the real ``ordnung check --llm`` code path
without contacting an external model. This server binds only to 127.0.0.1,
speaks enough of POST /v1/chat/completions for ordnung, and returns scripted
JSON based on the request stage:

* stage one ("review"): user payload has ``files`` and no ``candidates``;
  response is ``{"findings": [...]}``.
* stage two ("verify"): user payload has a ``candidates`` array; response is
  ``{"verdicts": [{"id": ..., "verdict": "confirmed"|"refuted", ...}]}``.
  ``confirm_locations`` may list acceptable anchors of any number of expected
  defects; each candidate at one of those anchors is confirmed.

For multi-defect cases the benchmark scripts one oracle finding per expected
defect in stage one and lists every acceptable anchor of every defect in
``confirm_locations``, so the mock oracle covers all defects.

The script is deterministic. It is an oracle for CLI/plumbing tests, not a
language model and not evidence of real AI review quality. Uses only the
Python standard library and never makes outbound requests.
"""

from __future__ import annotations

import copy
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Dict, List, Optional, Tuple


MAX_REQUEST_BYTES = 4 * 1024 * 1024


def _text_content(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: List[str] = []
        for part in content:
            if isinstance(part, dict) and isinstance(part.get("text"), str):
                kind = part.get("type")
                if kind is None or kind in ("text", "output_text"):
                    parts.append(part["text"])
            elif isinstance(part, str):
                parts.append(part)
        return "".join(parts)
    return ""


def _extract_json_object(text: str) -> Optional[Dict[str, Any]]:
    stripped = text.strip().lstrip("\ufeff")
    if stripped.startswith("```"):
        first_newline = stripped.find("\n")
        if first_newline != -1:
            stripped = stripped[first_newline + 1 :]
        if stripped.endswith("```"):
            stripped = stripped[:-3].strip()
    try:
        value = json.loads(stripped)
        return value if isinstance(value, dict) else None
    except (ValueError, TypeError):
        pass
    start = stripped.find("{")
    end = stripped.rfind("}")
    if start != -1 and end > start:
        try:
            value = json.loads(stripped[start : end + 1])
            return value if isinstance(value, dict) else None
        except (ValueError, TypeError):
            return None
    return None


def classify_request(body: Dict[str, Any]) -> Dict[str, Any]:
    """Identify the review or verification stage from an OpenAI-style request."""
    messages = body.get("messages")
    roles: List[str] = []
    system_parts: List[str] = []
    user_payloads: List[Optional[Dict[str, Any]]] = []
    user_chars = 0
    if isinstance(messages, list):
        for message in messages:
            if not isinstance(message, dict):
                continue
            role = message.get("role")
            roles.append(str(role))
            text = _text_content(message.get("content"))
            if role in ("system", "developer"):
                system_parts.append(text)
            elif role == "user":
                user_chars += len(text)
                user_payloads.append(_extract_json_object(text))
    system = "\n".join(system_parts)
    candidates: Optional[List[Any]] = None
    payload_keys: List[str] = []
    for payload in user_payloads:
        if payload is None:
            continue
        payload_keys = sorted(str(key) for key in payload.keys())
        if isinstance(payload.get("candidates"), list):
            candidates = payload["candidates"]
            break
    is_verifier_prompt = (
        "Gegenprüfer" in system
        or "verdicts" in system
        or "Widerlege" in system
    )
    stage = "verify" if candidates is not None or is_verifier_prompt else "review"
    return {
        "stage": stage,
        "roles": roles,
        "system": system,
        "user_chars": user_chars,
        "payload_keys": payload_keys,
        "candidates": candidates,
    }


def _chat_envelope(content: str, finish_reason: str = "stop") -> Dict[str, Any]:
    return {
        "id": "chatcmpl-ordnung-benchmark",
        "object": "chat.completion",
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": finish_reason,
            }
        ],
    }


class _Handler(BaseHTTPRequestHandler):
    server_version = "OrdnungBenchmarkMock/1.0"
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return

    def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
        raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            self.wfile.write(raw)
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_POST(self) -> None:  # noqa: N802 (stdlib handler API)
        model_server: "ScriptedModelServer" = self.server.model_server  # type: ignore[attr-defined]
        length_header = self.headers.get("Content-Length")
        try:
            length = int(length_header) if length_header is not None else -1
        except ValueError:
            length = -1
        if length < 0 or length > MAX_REQUEST_BYTES:
            self._send_json(
                413 if length > MAX_REQUEST_BYTES else 411,
                {"error": {"message": "invalid or missing Content-Length"}},
            )
            return
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw.decode("utf-8"))
            if not isinstance(body, dict):
                raise ValueError("request body is not a JSON object")
        except (ValueError, UnicodeDecodeError) as exc:
            self._send_json(400, {"error": {"message": "invalid JSON: %s" % exc}})
            return

        status, payload, delay = model_server.handle_request(
            body, len(raw), self.path
        )
        if delay > 0:
            time.sleep(delay)
        self._send_json(status, payload)

    def do_GET(self) -> None:  # noqa: N802
        self._send_json(405, {"error": {"message": "only POST is supported"}})


class _HTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


class ScriptedModelServer:
    """Thread-backed scripted model endpoint bound to loopback only."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._scenario: Optional[Dict[str, Any]] = None
        self._requests: List[Dict[str, Any]] = []
        self._httpd = _HTTPServer(("127.0.0.1", 0), _Handler)
        self._httpd.model_server = self  # type: ignore[attr-defined]
        self._thread = threading.Thread(
            target=self._httpd.serve_forever,
            name="ordnung-benchmark-mock",
            daemon=True,
        )
        self._started = False

    @property
    def port(self) -> int:
        return int(self._httpd.server_address[1])

    @property
    def base_url(self) -> str:
        return "http://127.0.0.1:%d/v1" % self.port

    def start(self) -> "ScriptedModelServer":
        if not self._started:
            self._thread.start()
            self._started = True
        return self

    def stop(self) -> None:
        if self._started:
            self._httpd.shutdown()
            self._httpd.server_close()
            self._thread.join(timeout=5)
            self._started = False

    def __enter__(self) -> "ScriptedModelServer":
        return self.start()

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.stop()

    def set_scenario(self, scenario: Dict[str, Any]) -> None:
        """Install the script for the next CLI invocation and clear request logs."""
        clean = copy.deepcopy(scenario)
        clean.setdefault("review_findings", [])
        clean.setdefault("confirm_locations", [])
        clean.setdefault("finish_reason", "stop")
        clean.setdefault("delay_seconds", 0.0)
        clean.setdefault("http_status", None)
        clean.setdefault("malformed_stage", None)
        with self._lock:
            self._scenario = clean
            self._requests = []

    def snapshot_requests(self) -> List[Dict[str, Any]]:
        with self._lock:
            return copy.deepcopy(self._requests)

    def handle_request(
        self, body: Dict[str, Any], raw_length: int, path: str
    ) -> Tuple[int, Dict[str, Any], float]:
        """Classify, record and answer one request. Never raises for bad input."""
        with self._lock:
            scenario = copy.deepcopy(self._scenario)
            if scenario is None:
                return (
                    500,
                    {"error": {"message": "no benchmark scenario configured"}},
                    0.0,
                )
            info = classify_request(body)
            stage = info["stage"]
            candidates = info["candidates"] or []
            record: Dict[str, Any] = {
                "sequence": len(self._requests) + 1,
                "method": "POST",
                "path": path,
                "stage": stage,
                "request_bytes": raw_length,
                "model": body.get("model"),
                "message_roles": info["roles"],
                "message_count": len(info["roles"]),
                "system_chars": len(info["system"]),
                "user_chars": info["user_chars"],
                "user_payload_keys": info["payload_keys"],
                "candidate_count": len(candidates) if stage == "verify" else None,
                "candidate_ids": [
                    c.get("id") for c in candidates if isinstance(c, dict)
                ]
                if stage == "verify"
                else None,
            }
            self._requests.append(record)
            delay = float(scenario.get("delay_seconds") or 0.0)
            configured_status = scenario.get("http_status")
            if configured_status:
                status = int(configured_status)
                record["response_kind"] = "http_error"
                record["response_status"] = status
                return (
                    status,
                    {
                        "error": {
                            "message": "scripted model endpoint failure",
                            "type": "benchmark_injected_error",
                        }
                    },
                    delay,
                )

            finish_reason = str(scenario.get("finish_reason") or "stop")
            if scenario.get("malformed_stage") == stage:
                record["response_kind"] = "malformed"
                record["response_status"] = 200
                return (
                    200,
                    _chat_envelope("this is not a JSON object", finish_reason),
                    delay,
                )

            if stage == "verify":
                confirmed_locations = {
                    (str(item[0]), int(item[1]))
                    for item in scenario.get("confirm_locations", [])
                }
                verdicts: List[Dict[str, Any]] = []
                confirmed_ids: List[int] = []
                refuted_ids: List[int] = []
                for index, candidate in enumerate(candidates):
                    if not isinstance(candidate, dict):
                        continue
                    candidate_id = candidate.get("id")
                    if not isinstance(candidate_id, int) or isinstance(candidate_id, bool):
                        candidate_id = index + 1
                    try:
                        location = (str(candidate.get("path")), int(candidate.get("line")))
                    except (TypeError, ValueError):
                        location = ("", -1)
                    if location in confirmed_locations:
                        verdict = "confirmed"
                        reason = "The defect follows concretely from the added line."
                        confirmed_ids.append(candidate_id)
                    else:
                        verdict = "refuted"
                        reason = "The claimed problem is not a concrete defect on this added line."
                        refuted_ids.append(candidate_id)
                    verdicts.append(
                        {
                            "id": candidate_id,
                            "verdict": verdict,
                            "reason": reason,
                        }
                    )
                record["response_kind"] = "verdicts"
                record["confirmed_ids"] = confirmed_ids
                record["refuted_ids"] = refuted_ids
                record["response_status"] = 200
                content = json.dumps({"verdicts": verdicts}, ensure_ascii=False)
                return 200, _chat_envelope(content, finish_reason), delay

            findings = scenario.get("review_findings", [])
            record["response_kind"] = "findings"
            record["response_finding_count"] = len(findings)
            record["response_status"] = 200
            content = json.dumps({"findings": findings}, ensure_ascii=False)
            return 200, _chat_envelope(content, finish_reason), delay
