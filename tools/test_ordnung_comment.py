#!/usr/bin/env python3
"""Offline-Tests fuer tools/ordnung_comment.py (nur stdlib, keine echten API-Aufrufe)."""

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
import urllib.parse
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import ordnung_comment as oc  # noqa: E402

SCRIPT = os.path.join(HERE, "ordnung_comment.py")
SHA = "a" * 40
SHA_OTHER = "b" * 40
TOKEN = "super-secret-token-value-1234567890"
BOT_GH = "ordnung-bot[bot]"
BOT_GL = "ordnung-bot"


def finding(**overrides):
    base = {
        "path": "src/users.ts",
        "line": 14,
        "severity": "error",
        "rule": "ts.no-explicit-any",
        "message": "Unsicherer Cast auf any.",
        "suggestion": "Typ explizit angeben.",
        "source": "static",
    }
    base.update(overrides)
    return base


def finding_obj(**overrides):
    return oc.Finding(**finding(**overrides))


def report_bytes(findings):
    return json.dumps(findings).encode("utf-8")


def make_target(kind="github", **overrides):
    values = {
        "kind": kind,
        "server_url": "https://github.com" if kind == "github" else "https://gitlab.example",
        "repo": "owner/repo" if kind == "github" else "group/sub/project",
        "number": 7 if kind == "github" else 9,
        "head_sha": SHA,
        "bot_login": BOT_GH if kind == "github" else BOT_GL,
    }
    values.update(overrides)
    return oc.Target(**values)


def target_args(kind="github", repo=None, number=None, sha=None, bot=None, report="report.json"):
    if kind == "github":
        default_repo, default_number, default_bot = "owner/repo", "7", BOT_GH
    else:
        default_repo, default_number, default_bot = "group/sub/project", "9", BOT_GL
    return [
        "--report", report,
        "--kind", kind,
        "--server-url", "https://github.com" if kind == "github" else "https://gitlab.example",
        "--repo", repo or default_repo,
        "--number", number or default_number,
        "--head-sha", sha or SHA,
        "--bot-login", bot or default_bot,
    ]


def json_response(obj, status=200):
    return status, {}, json.dumps(obj).encode("utf-8")


def empty_response(status=204):
    return status, {}, b""


class FakeTransport:
    """Zeichnet Aufrufe auf und beantwortet sie per Handler; echter Netzwerkcode bleibt ungenutzt."""

    def __init__(self, handler):
        self.handler = handler
        self.calls = []

    def request(self, method, url, headers, body=None, timeout=20):
        call = {
            "method": method,
            "url": url,
            "headers": dict(headers),
            "body": body,
        }
        self.calls.append(call)
        result = self.handler(call, len(self.calls))
        if isinstance(result, Exception):
            raise result
        return result


class FakeGitHub:
    def __init__(self, head=SHA, comments=None, head_sequence=None, create_author=None, author=BOT_GH):
        self.default_head = head
        self.head_sequence = list(head_sequence) if head_sequence is not None else None
        self.head_calls = 0
        self.heads_returned = []
        self.comments = [dict(c) for c in (comments or [])]
        self.author = author
        self.create_author = create_author
        self.next_id = max([c["id"] for c in self.comments] + [100]) + 1
        self.writes = []

    @property
    def base(self):
        return "/repos/owner/repo"

    def _json(self, c):
        return {"id": c["id"], "body": c["body"], "user": {"login": c["author"]}}

    def _find(self, comment_id):
        for c in self.comments:
            if c["id"] == comment_id:
                return c
        raise AssertionError("Kommentar nicht gefunden: %s" % comment_id)

    def __call__(self, req, call_no):
        method = req["method"]
        parsed = urllib.parse.urlsplit(req["url"])
        path = parsed.path
        query = urllib.parse.parse_qs(parsed.query)
        if method == "GET" and path == self.base + "/pulls/7":
            self.head_calls += 1
            if self.head_sequence is not None:
                if len(self.head_sequence) > 1:
                    sha = self.head_sequence.pop(0)
                else:
                    sha = self.head_sequence[0]
            else:
                sha = self.default_head
            self.heads_returned.append(sha)
            return json_response({"number": 7, "head": {"sha": sha}})
        if method == "GET" and path == self.base + "/issues/7/comments":
            page = int(query.get("page", ["1"])[0])
            per_page = int(query.get("per_page", ["100"])[0])
            start = (page - 1) * per_page
            return json_response([self._json(c) for c in self.comments[start:start + per_page]])
        if method == "POST" and path == self.base + "/issues/7/comments":
            payload = json.loads(req["body"].decode("utf-8"))
            self.writes.append({"method": "POST", "path": path, "payload": payload})
            comment = {
                "id": self.next_id,
                "body": payload["body"],
                "author": self.create_author or self.author,
            }
            self.next_id += 1
            self.comments.append(comment)
            return json_response(self._json(comment), 201)
        prefix = self.base + "/issues/comments/"
        if method == "PATCH" and path.startswith(prefix):
            comment_id = int(path[len(prefix):])
            payload = json.loads(req["body"].decode("utf-8"))
            self.writes.append({"method": "PATCH", "path": path, "payload": payload})
            comment = self._find(comment_id)
            comment["body"] = payload["body"]
            return json_response(self._json(comment))
        if method == "DELETE" and path.startswith(prefix):
            comment_id = int(path[len(prefix):])
            self.writes.append({"method": "DELETE", "path": path, "payload": None})
            self.comments.remove(self._find(comment_id))
            return empty_response(204)
        raise AssertionError("Unerwarteter Aufruf: %s %s" % (method, parsed))


class FakeGitLab:
    def __init__(self, head=SHA, notes=None, head_sequence=None, create_author=None, author=BOT_GL,
                 diff_head=None, omit_mr_sha=False):
        self.default_head = head
        self.head_sequence = list(head_sequence) if head_sequence is not None else None
        self.head_calls = 0
        self.heads_returned = []
        self.notes = [dict(n) for n in (notes or [])]
        self.author = author
        self.create_author = create_author
        self.diff_head = diff_head
        self.omit_mr_sha = omit_mr_sha
        self.next_id = max([n["id"] for n in self.notes] + [100]) + 1
        self.writes = []

    @property
    def mr(self):
        return "/api/v4/projects/group%2Fsub%2Fproject/merge_requests/9"

    def _json(self, n):
        return {"id": n["id"], "body": n["body"], "author": {"username": n["author"]}}

    def _find(self, note_id):
        for n in self.notes:
            if n["id"] == note_id:
                return n
        raise AssertionError("Note nicht gefunden: %s" % note_id)

    def __call__(self, req, call_no):
        method = req["method"]
        parsed = urllib.parse.urlsplit(req["url"])
        path = parsed.path
        query = urllib.parse.parse_qs(parsed.query)
        if method == "GET" and path == self.mr:
            self.head_calls += 1
            if self.head_sequence is not None:
                if len(self.head_sequence) > 1:
                    sha = self.head_sequence.pop(0)
                else:
                    sha = self.head_sequence[0]
            else:
                sha = self.default_head
            self.heads_returned.append(sha)
            payload = {
                "diff_refs": {
                    "head_sha": self.diff_head if self.diff_head is not None else sha
                }
            }
            if not self.omit_mr_sha:
                payload["sha"] = sha
            return json_response(payload)
        if method == "GET" and path == self.mr + "/notes":
            page = int(query.get("page", ["1"])[0])
            per_page = int(query.get("per_page", ["100"])[0])
            start = (page - 1) * per_page
            return json_response([self._json(n) for n in self.notes[start:start + per_page]])
        if method == "POST" and path == self.mr + "/notes":
            payload = json.loads(req["body"].decode("utf-8"))
            self.writes.append({"method": "POST", "path": path, "payload": payload})
            note = {
                "id": self.next_id,
                "body": payload["body"],
                "author": self.create_author or self.author,
            }
            self.next_id += 1
            self.notes.append(note)
            return json_response(self._json(note), 201)
        prefix = self.mr + "/notes/"
        if method == "PUT" and path.startswith(prefix):
            note_id = int(path[len(prefix):])
            payload = json.loads(req["body"].decode("utf-8"))
            self.writes.append({"method": "PUT", "path": path, "payload": payload})
            note = self._find(note_id)
            note["body"] = payload["body"]
            return json_response(self._json(note))
        if method == "DELETE" and path.startswith(prefix):
            note_id = int(path[len(prefix):])
            self.writes.append({"method": "DELETE", "path": path, "payload": None})
            self.notes.remove(self._find(note_id))
            return empty_response(204)
        raise AssertionError("Unerwarteter Aufruf: %s %s" % (method, parsed))


def run_main(argv, transport=None, env=None):
    stdout = io.StringIO()
    stderr = io.StringIO()
    environment = dict(os.environ)
    environment.pop("ORDNUNG_COMMENT_TOKEN", None)
    if env:
        environment.update(env)
    with mock.patch.dict(os.environ, environment, clear=True):
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = oc.main(argv, transport=transport)
    return code, stdout.getvalue(), stderr.getvalue()


class TempReportMixin:
    def setUp(self):
        super().setUp()
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.report_path = os.path.join(self._tmp.name, "report.json")
        self.write_report([])

    def write_report(self, findings):
        with open(self.report_path, "wb") as handle:
            handle.write(report_bytes(findings))


class RenderTests(unittest.TestCase):
    def test_github_comment_has_marker_links_and_escaped_fields(self):
        target = make_target("github")
        findings = [
            finding_obj(),
            finding_obj(
                path="web/cart.js",
                line=0,
                severity="info",
                rule="repro.setup",
                message="Reproduktion nicht prüfbar.",
                suggestion=None,
                source="repro",
            ),
        ]
        body = oc.render_comment(target, findings)
        self.assertTrue(body.startswith(oc.MARKER + "\n"))
        self.assertIn("## Ordnung Review: 2 offene Befunde", body)
        self.assertIn("Stand: Commit `aaaaaaa` · 1 Fehler · 0 Warnungen · 1 Hinweise", body)
        self.assertIn(
            "[Zeile öffnen](https://github.com/owner/repo/blob/%s/src/users.ts#L14)" % SHA,
            body,
        )
        self.assertIn("Regel: `ts.no-explicit-any` · Quelle: statisch", body)
        self.assertIn("`src/users.ts:14`", body)
        self.assertIn("`web/cart.js` (ohne Zeilenzuordnung)", body)
        self.assertIn("Regel: `repro.setup` · Quelle: Reproduktion", body)
        self.assertNotIn("web/cart.js#L0", body)
        self.assertIn("**Meldung**", body)
        self.assertIn("```text\nUnsicherer Cast auf any.\n```", body)
        self.assertIn("**Vorschlag**", body)
        self.assertIn("```text\nTyp explizit angeben.\n```", body)
        self.assertEqual(body.count("[Zeile öffnen]"), 1)

    def test_comment_marks_ai_verification_distinctly(self):
        target = make_target("github")
        confirmed = finding_obj(source="llm", verification="confirmed")
        unverified = finding_obj(source="llm", verification="unverified")
        legacy = finding_obj(source="llm")
        static_legacy = finding_obj(source="static")

        body = oc.render_comment(target, [confirmed, unverified, legacy, static_legacy])
        self.assertIn("Quelle: KI · KI-Gegenprüfung bestätigt", body)
        self.assertIn("Quelle: KI · KI ohne Gegenprüfung", body)
        self.assertEqual(body.count("KI-Gegenprüfung bestätigt"), 1)
        self.assertEqual(body.count("KI ohne Gegenprüfung"), 1)
        self.assertEqual(body.count("Quelle: KI\n"), 1)
        self.assertIn("Quelle: statisch\n", body)
        self.assertNotIn("Testnachweis", body)
        self.assertNotIn("Quelle: KI ·\n", body)

    def test_singular_and_empty_suggestion(self):
        target = make_target("github")
        body = oc.render_comment(target, [finding_obj(suggestion=None)])
        self.assertIn("## Ordnung Review: 1 offener Befund", body)
        self.assertNotIn("**Vorschlag**", body)

    def test_gitlab_links_encode_path_and_nested_group(self):
        target = make_target("gitlab")
        path = "src/a b#c?.ts"
        body = oc.render_comment(target, [finding_obj(path=path, line=7)])
        self.assertIn(
            "https://gitlab.example/group/sub/project/-/blob/%s/src/a%%20b%%23c%%3F.ts#L7" % SHA,
            body,
        )
        self.assertIn("`%s:7`" % path, body)
        # Auch ein Backtick im Pfad bleibt in einem sicheren Code-Span.
        tricky = "src/`x`}.ts"
        body = oc.render_comment(target, [finding_obj(path=tricky, line=3)])
        self.assertIn(urllib.parse.quote("`x`", safe=""), body)
        self.assertIn("``", body)

    def test_resolved_comment(self):
        target = make_target("github")
        body = oc.render_comment(target, [])
        self.assertTrue(body.startswith(oc.MARKER + "\n"))
        self.assertIn("## Ordnung Review: erledigt", body)
        self.assertIn("Stand: Commit `aaaaaaa`", body)
        self.assertIn("keine offenen Befunde", body)
        self.assertNotIn("### 1.", body)

    def test_untrusted_markdown_cannot_break_out_of_code(self):
        target = make_target("github")
        nasty = "```\n@all <script>alert(1)</script>\n[x](https://evil.example)\n```"
        body = oc.render_comment(
            target,
            [finding_obj(
                rule="rule`mit`backticks",
                message=nasty,
                suggestion="`Vorschlag` **fett** [link](https://evil.example)",
            )],
        )
        # Laengere Fences als jede Backtick-Folge im Inhalt.
        self.assertIn("Regel: ``rule`mit`backticks``", body)
        self.assertIn("````text\n" + nasty + "\n````", body)
        self.assertIn("```text\n`Vorschlag` **fett** [link](https://evil.example)\n```", body)
        # Die einzige echte Markdown-Struktur stammt vom Tool, nicht aus dem Inhalt.
        self.assertEqual(body.count("### "), 1)
        self.assertEqual(body.count("[Zeile öffnen]"), 1)

    def test_control_and_bidi_characters_are_removed(self):
        target = make_target("github")
        body = oc.render_comment(
            target,
            [finding_obj(
                rule="a\u202eb\u200bc",
                message="eins\u202ezwei\x00\x1b[31m drei\u2028vier",
                suggestion="\u2066x\u2069",
            )],
        )
        for forbidden in ("\u202e", "\u200b", "\x00", "\x1b", "\u2028", "\u2066", "\u2069"):
            self.assertNotIn(forbidden, body)
        self.assertIn("```text\neinszwei[31m drei\nvier\n```", body)

    def test_inline_code_delimiter_and_longest_fence(self):
        self.assertEqual(oc.inline_code("abc"), "`abc`")
        self.assertEqual(oc.inline_code("a`b"), "``a`b``")
        self.assertEqual(oc.inline_code("`x"), "`` `x ``")
        self.assertEqual(oc.inline_code("x`"), "`` x` ``")
        self.assertEqual(oc.inline_code("a``b"), "```a``b```")
        self.assertEqual(oc.inline_code(" a "), "`  a  `")
        self.assertEqual(oc.fenced_code("a````b"), "`````text\na````b\n`````")

    def test_large_report_is_truncated_below_platform_limit(self):
        target = make_target("github")
        findings = [
            oc.Finding(
                path="src/file%d.ts" % i,
                line=i + 1,
                severity="error",
                rule="rule",
                message="x" * 8000,
                suggestion="y" * 8000,
                source="static",
            )
            for i in range(12)
        ]
        body = oc.render_comment(target, findings)
        self.assertLessEqual(len(body), oc.MAX_BODY_CHARS)
        self.assertTrue(body.startswith(oc.MARKER + "\n"))
        self.assertIn("12 offene Befunde", body)
        self.assertIn("weitere Befunde passen nicht in die Kommentargröße", body)
        self.assertIn("src/file0.ts:1", body)


class ValidationTests(unittest.TestCase):
    def test_parse_valid_report_roundtrip(self):
        raw = [
            finding(suggestion=None),
            finding(path="app/Order.php", line=42, severity="warning", source="llm"),
        ]
        parsed = oc._parse_report_bytes(report_bytes(raw))
        self.assertEqual(len(parsed), 2)
        self.assertIsNone(parsed[0].suggestion)
        self.assertEqual(parsed[1].path, "app/Order.php")
        self.assertIsNone(parsed[0].verification)
        self.assertIsNone(parsed[1].verification)
        self.assertEqual(oc._parse_report_bytes(b"[]"), [])

    def test_parse_optional_llm_verification(self):
        raw = [
            finding(source="llm", verification="confirmed"),
            finding(source="llm", verification="unverified"),
            finding(source="static"),
            finding(source="repro"),
        ]
        parsed = oc._parse_report_bytes(report_bytes(raw))
        self.assertEqual([item.verification for item in parsed], ["confirmed", "unverified", None, None])

        # Altes JSON ohne Feld bleibt fuer jede Quelle gueltig.
        for source in ("static", "llm", "repro"):
            with self.subTest(source=source):
                old = oc._parse_report_bytes(report_bytes([finding(source=source)]))
                self.assertEqual(len(old), 1)
                self.assertIsNone(old[0].verification)

    def test_report_rejects_invalid_verification(self):
        cases = [
            finding(source="llm", verification=None),
            finding(source="llm", verification="Confirmed"),
            finding(source="llm", verification="refuted"),
            finding(source="llm", verification=""),
            finding(source="llm", verification=True),
            finding(source="llm", verification=1),
            finding(source="llm", verification=[]),
            finding(source="llm", verification={}),
            finding(source="static", verification="confirmed"),
            finding(source="static", verification="unverified"),
            finding(source="repro", verification="confirmed"),
            finding(source="llm", verification="confirmed", extra=1),
            {k: v for k, v in finding(source="llm", verification="confirmed").items() if k != "suggestion"},
        ]
        for payload in cases:
            with self.subTest(payload=payload):
                with self.assertRaises(oc.UserError):
                    oc._parse_report_bytes(report_bytes([payload]))

    def test_report_rejects_malformed_entries(self):
        cases = [
            b"{}",
            b"not json",
            b"\xff",
            report_bytes([finding()])[:-1],
            report_bytes([1]),
            report_bytes([finding(extra=1)]),
            report_bytes([{k: v for k, v in finding().items() if k != "suggestion"}]),
            report_bytes([finding(severity="major")]),
            report_bytes([finding(source="bot")]),
            report_bytes([finding(line=True)]),
            report_bytes([finding(line=-1)]),
            report_bytes([finding(line="14")]),
            report_bytes([finding(message=123)]),
            report_bytes([finding(rule="")]),
            report_bytes([finding(rule="x" * 257)]),
            report_bytes([finding(message="x" * 8001)]),
            report_bytes([finding(suggestion=[])]),
            report_bytes([finding(path="/etc/passwd")]),
            report_bytes([finding(path="src/../secret.ts")]),
            report_bytes([finding(path="src\\secret.ts")]),
            report_bytes([finding(path="src//x.ts")]),
            report_bytes([finding(path="src/\x1b.ts")]),
            report_bytes([finding(path="src/\u202e.ts")]),
            report_bytes([finding(path="")]),
            b"[" + b" " * (oc.MAX_REPORT_BYTES + 1),
        ]
        for payload in cases:
            with self.subTest(payload=payload[:40]):
                with self.assertRaises(oc.UserError):
                    oc._parse_report_bytes(payload)

    def test_report_accepts_general_finding_without_line(self):
        parsed = oc._parse_report_bytes(report_bytes([finding(line=0, path="Reproduktion")]))
        self.assertEqual(parsed[0].line, 0)

    def test_too_many_findings_rejected(self):
        rows = [finding(line=0, path="Reproduktion")] * (oc.MAX_FINDINGS + 1)
        with self.assertRaises(oc.UserError):
            oc._parse_report_bytes(report_bytes(rows))

    def test_target_parameter_validation(self):
        self.assertEqual(oc._validate_sha("A" * 40), "a" * 40)
        self.assertEqual(len(oc._validate_sha("0" * 64)), 64)
        for bad in ("abc", "g" * 40, "a" * 39, "a" * 41, ""):
            with self.assertRaises(oc.UserError):
                oc._validate_sha(bad)

        self.assertEqual(oc._validate_repo("gitlab", "group/sub/proj"), "group/sub/proj")
        for kind, bad in [
            ("github", "owner"),
            ("github", "owner/repo/extra"),
            ("github", "owner/.."),
            ("gitlab", "group"),
            ("gitlab", "group//proj"),
            ("gitlab", "group/proj?x=1"),
            ("gitlab", "group/proj name"),
        ]:
            with self.assertRaises(oc.UserError):
                oc._validate_repo(kind, bad)

        self.assertEqual(
            oc._validate_server_url("https://GitHub.com/"), "https://github.com"
        )
        self.assertEqual(
            oc._validate_server_url("https://gitlab.example/sub/"),
            "https://gitlab.example/sub",
        )
        for bad in (
            "http://github.com",
            "https://user:pass@github.com",
            "https://github.com/?x=1",
            "https://github.com/#frag",
            "https://github.com/a/../b",
            "https://github.com//a",
            "ftp://example.org",
            "https://",
            "https://github.com:99999",
            "https://github.com/\n",
        ):
            with self.subTest(url=bad):
                with self.assertRaises(oc.UserError):
                    oc._validate_server_url(bad)

        self.assertEqual(oc._validate_bot_login("ordnung-bot[bot]"), "ordnung-bot[bot]")
        for bad in ("", "bot name", "bot\n", "x" * 101, "..", "a/b"):
            with self.assertRaises(oc.UserError):
                oc._validate_bot_login(bad)

        self.assertEqual(oc._validate_token_env("ORDNUNG_COMMENT_TOKEN"), "ORDNUNG_COMMENT_TOKEN")
        for bad in ("", "1TOKEN", "TOKEN-NAME", "A B", "A=B"):
            with self.assertRaises(oc.UserError):
                oc._validate_token_env(bad)

    def test_incomplete_check_exit_code_blocks_render_and_publish(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = os.path.join(tmp, "report.json")
            out = os.path.join(tmp, "out.md")
            with open(report, "wb") as handle:
                handle.write(b"[]")
            args = ["render"] + target_args(report=report) + [
                "--check-exit-code", "2", "--output", out,
            ]
            code, stdout, stderr = run_main(args)
            self.assertEqual(code, 2)
            self.assertEqual(stdout, "")
            self.assertIn("Exit-Code 2", stderr)
            self.assertFalse(os.path.exists(out))

            fake = FakeTransport(lambda req, n: (_ for _ in ()).throw(AssertionError("Netzwerk")))
            code, stdout, stderr = run_main(
                ["publish"] + target_args(report=report) + ["--check-exit-code", "2", "--apply"],
                transport=fake,
                env={"ORDNUNG_COMMENT_TOKEN": TOKEN},
            )
            self.assertEqual(code, 2)
            self.assertEqual(stdout, "")
            self.assertIn("Exit-Code 2", stderr)
            self.assertEqual(fake.calls, [])

    def test_report_symlink_and_non_regular_file_are_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            real = os.path.join(tmp, "real.json")
            link = os.path.join(tmp, "report.json")
            with open(real, "wb") as handle:
                handle.write(b"[]")
            os.symlink(real, link)
            for path in (link, tmp):
                with self.subTest(path=path):
                    with self.assertRaises(oc.UserError):
                        oc.read_report(path)
            code, stdout, stderr = run_main(["render"] + target_args(report=link))
            self.assertEqual(code, 2)
            self.assertEqual(stdout, "")
            self.assertIn("Symlink", stderr)
            code, stdout, stderr = run_main(["render"] + target_args(report=tmp))
            self.assertEqual(code, 2)
            self.assertIn("regulaere Datei", stderr)

    def test_invalid_exit_code_value_rejected(self):
        code, _, stderr = run_main(["render"] + target_args() + ["--check-exit-code", "3"])
        self.assertEqual(code, 2)
        self.assertIn("0, 1 oder 2", stderr)


class DryRunAndCliTests(TempReportMixin, unittest.TestCase):
    def test_dry_run_is_default_and_touches_neither_token_nor_network(self):
        self.write_report([finding()])
        args = ["publish"] + target_args(report=self.report_path)
        with mock.patch.object(oc, "UrllibTransport", side_effect=AssertionError("Transport")):
            with mock.patch.object(oc, "read_token", side_effect=AssertionError("Token gelesen")):
                code, stdout, stderr = run_main(args)
        self.assertEqual(code, 0, stderr)
        self.assertTrue(stdout.startswith(oc.MARKER + "\n"))
        self.assertIn("src/users.ts#L14", stdout)
        self.assertIn("Dry-Run", stderr)
        self.assertNotIn(TOKEN, stdout + stderr)

    def test_explicit_dry_run_flag_and_conflict_with_apply(self):
        self.write_report([finding()])
        with mock.patch.object(oc, "UrllibTransport", side_effect=AssertionError("Transport")):
            code, stdout, stderr = run_main(
                ["publish"] + target_args(report=self.report_path) + ["--dry-run"]
            )
            self.assertEqual(code, 0, stderr)
            self.assertTrue(stdout.startswith(oc.MARKER))
            code, stdout, stderr = run_main(
                ["publish"] + target_args(report=self.report_path) + ["--apply", "--dry-run"],
                env={"ORDNUNG_COMMENT_TOKEN": TOKEN},
            )
            self.assertEqual(code, 2)
            self.assertEqual(stdout, "")
            self.assertIn("schliessen sich", stderr)

    def test_publish_apply_requires_exit_code_0_or_1(self):
        for findings in ([], [finding()]):
            with self.subTest(has_findings=bool(findings)):
                self.write_report(findings)
                fake = FakeTransport(lambda req, n: (_ for _ in ()).throw(AssertionError("Netzwerk")))
                code, stdout, stderr = run_main(
                    ["publish"] + target_args(report=self.report_path) + ["--apply"],
                    transport=fake,
                    env={"ORDNUNG_COMMENT_TOKEN": TOKEN},
                )
                self.assertEqual(code, 2)
                self.assertEqual(stdout, "")
                self.assertIn("--check-exit-code", stderr)
                self.assertIn("zwingend", stderr)
                self.assertEqual(fake.calls, [])
                self.assertNotIn(TOKEN, stderr)

    def test_publish_dry_run_stays_possible_without_exit_code(self):
        self.write_report([finding()])
        code, stdout, stderr = run_main(
            ["publish"] + target_args(report=self.report_path)
        )
        self.assertEqual(code, 0, stderr)
        self.assertTrue(stdout.startswith(oc.MARKER + "\n"))
        self.assertIn("Dry-Run", stderr)

    def test_empty_report_with_exit_code_1_is_rejected(self):
        self.write_report([])
        # Offline-Modi
        for command in ("render", "publish"):
            with self.subTest(command=command):
                with mock.patch.object(oc, "UrllibTransport", side_effect=AssertionError("Transport")):
                    code, stdout, stderr = run_main(
                        [command] + target_args(report=self.report_path)
                        + ["--check-exit-code", "1"]
                    )
                self.assertEqual(code, 2)
                self.assertEqual(stdout, "")
                self.assertIn("leeren Befundbericht", stderr)
        # Apply-Modus: kein Tokenzugriff, kein Transport
        fake = FakeTransport(lambda req, n: (_ for _ in ()).throw(AssertionError("Netzwerk")))
        with mock.patch.object(oc, "read_token", side_effect=AssertionError("Token gelesen")):
            code, stdout, stderr = run_main(
                ["publish"] + target_args(report=self.report_path)
                + ["--apply", "--check-exit-code", "1"],
                transport=fake,
                env={"ORDNUNG_COMMENT_TOKEN": TOKEN},
            )
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("leeren Befundbericht", stderr)
        self.assertEqual(fake.calls, [])
        self.assertNotIn(TOKEN, stderr)

    def test_nonempty_report_with_exit_code_0_or_1_or_render_is_allowed(self):
        self.write_report([finding()])
        for code_value in ("0", "1"):
            with self.subTest(exit_code=code_value):
                code, stdout, stderr = run_main(
                    ["render"] + target_args(report=self.report_path)
                    + ["--check-exit-code", code_value]
                )
                self.assertEqual(code, 0, stderr)
                self.assertTrue(stdout.startswith(oc.MARKER + "\n"))

    def test_empty_report_with_exit_code_0_is_allowed_in_dry_run(self):
        self.write_report([])
        code, stdout, stderr = run_main(
            ["publish"] + target_args(report=self.report_path) + ["--check-exit-code", "0"]
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("## Ordnung Review: erledigt", stdout)

    def test_apply_without_token_fails_before_any_network(self):
        self.write_report([finding()])
        with mock.patch.object(oc, "UrllibTransport", side_effect=AssertionError("Transport")):
            code, stdout, stderr = run_main(
                ["publish"] + target_args(report=self.report_path)
                + ["--apply", "--check-exit-code", "0"]
            )
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("ORDNUNG_COMMENT_TOKEN", stderr)
        self.assertNotIn(TOKEN, stderr)

    def test_invalid_report_never_creates_transport(self):
        self.write_report([finding(rule="")])
        fake = FakeTransport(lambda req, n: (_ for _ in ()).throw(AssertionError("Netzwerk")))
        code, stdout, stderr = run_main(
            ["publish"] + target_args(report=self.report_path)
            + ["--apply", "--check-exit-code", "0"],
            transport=fake,
            env={"ORDNUNG_COMMENT_TOKEN": TOKEN},
        )
        self.assertEqual(code, 2)
        self.assertEqual(fake.calls, [])
        self.assertIn("Befund", stderr)

    def test_render_writes_output_file_and_stdout_has_no_trailing_noise(self):
        self.write_report([finding()])
        out = os.path.join(self._tmp.name, "comment.md")
        code, stdout, stderr = run_main(
            ["render"] + target_args(report=self.report_path) + ["--output", out]
        )
        self.assertEqual(code, 0, stderr)
        self.assertEqual(stdout, "")
        with open(out, encoding="utf-8") as handle:
            content = handle.read()
        self.assertTrue(content.startswith(oc.MARKER + "\n"))
        self.assertTrue(content.endswith("\n"))

    def test_unrecognized_token_flag_is_not_echoed(self):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr), contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaises(SystemExit) as caught:
                oc.main(["publish"] + target_args() + ["--token", TOKEN])
        self.assertEqual(caught.exception.code, 2)
        self.assertIn("unrecognized arguments", stderr.getvalue())
        self.assertNotIn(TOKEN, stderr.getvalue())

    def test_report_from_stdin(self):
        self.write_report([finding()])
        with open(self.report_path, "rb") as handle:
            data = handle.read()
        stdin = io.TextIOWrapper(io.BytesIO(data), encoding="utf-8")
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(sys, "stdin", stdin):
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = oc.main(["render"] + target_args(report="-"))
        # target_args setzt --report bereits; fuer stdin den Wert ersetzen.
        self.assertEqual(code, 0)
        self.assertTrue(stdout.getvalue().startswith(oc.MARKER))

    def test_cli_render_and_publish_dry_run_subprocess(self):
        self.write_report([finding()])
        env = {"PATH": os.environ.get("PATH", "")}
        for command in ("render", "publish"):
            with self.subTest(command=command):
                result = subprocess.run(
                    [sys.executable, SCRIPT, command] + target_args(report=self.report_path),
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    env=env,
                    encoding="utf-8",
                    timeout=30,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(result.stdout.startswith(oc.MARKER + "\n"))
                self.assertIn("https://github.com/owner/repo/blob/%s/src/users.ts#L14" % SHA, result.stdout)
                if command == "publish":
                    self.assertIn("Dry-Run", result.stderr)


class GitHubPublishTests(TempReportMixin, unittest.TestCase):
    def apply(self, fake, findings, extra=None, exit_code="auto"):
        self.write_report(findings)
        argv = ["publish"] + target_args(kind="github", report=self.report_path) + ["--apply"]
        if exit_code == "auto":
            exit_code = "1" if findings else "0"
        if exit_code is not None:
            argv += ["--check-exit-code", str(exit_code)]
        if extra:
            argv += extra
        return run_main(argv, transport=fake, env={"ORDNUNG_COMMENT_TOKEN": TOKEN})

    def assert_token_only_in_header(self, fake):
        for call in fake.calls:
            self.assertNotIn(TOKEN, call["url"])
            self.assertEqual(call["headers"].get("Authorization"), "Bearer " + TOKEN)
            if call["body"] is not None:
                self.assertNotIn(TOKEN.encode("utf-8"), call["body"])

    def test_creates_single_comment_after_head_check(self):
        fake = FakeTransport(FakeGitHub())
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertIn("Kommentar 101 erstellt", stdout)
        self.assertEqual([w["method"] for w in fake.handler.writes], ["POST"])
        self.assertEqual(len(fake.handler.comments), 1)
        body = fake.handler.comments[0]["body"]
        self.assertTrue(body.startswith(oc.MARKER + "\n"))
        self.assertIn("src/users.ts#L14", body)
        # Head wird vor dem Auflisten und unmittelbar vor dem Schreiben geprueft.
        self.assertEqual(fake.handler.head_calls, 2)
        self.assertEqual(
            [(c["method"], urllib.parse.urlsplit(c["url"]).path) for c in fake.calls],
            [
                ("GET", "/repos/owner/repo/pulls/7"),
                ("GET", "/repos/owner/repo/issues/7/comments"),
                ("GET", "/repos/owner/repo/pulls/7"),
                ("POST", "/repos/owner/repo/issues/7/comments"),
            ],
        )
        self.assert_token_only_in_header(fake)
        self.assertNotIn(TOKEN, stdout + stderr)

    def test_second_run_with_same_report_only_updates_nothing(self):
        self.write_report([finding()])
        initial = FakeGitHub()
        fake1 = FakeTransport(initial)
        code, _, stderr = self.apply(fake1, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertEqual(len(initial.writes), 1)

        fake2 = FakeTransport(initial)
        code, stdout, stderr = self.apply(fake2, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertIn("bereits aktuell", stdout)
        self.assertEqual(initial.writes[-1]["method"], "POST")
        self.assertFalse(any(w["method"] in ("POST", "PATCH", "DELETE") for w in initial.writes[1:]))
        self.assertEqual(len(initial.comments), 1)
        self.assertEqual(len([w for w in fake2.calls if w["method"] != "GET"]), 0)
        self.assertNotIn(TOKEN, stdout + stderr)

    def test_updates_existing_bot_comment_in_place(self):
        old_body = oc.MARKER + "\n## Ordnung Review: 1 offener Befund\n\nAlt"
        gh = FakeGitHub(comments=[{"id": 42, "author": BOT_GH, "body": old_body}])
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding(), finding(line=99, path="b.ts")])
        self.assertEqual(code, 0, stderr)
        self.assertIn("Kommentar 42 aktualisiert (2 offene Befunde)", stdout)
        self.assertEqual([w["method"] for w in gh.writes], ["PATCH"])
        self.assertTrue(gh.writes[0]["path"].endswith("/issues/comments/42"))
        self.assertEqual(len(gh.comments), 1)
        self.assertEqual(gh.comments[0]["id"], 42)
        self.assertIn("2 offene Befunde", gh.comments[0]["body"])
        self.assertIn("src/users.ts#L14", gh.comments[0]["body"])
        self.assert_token_only_in_header(fake)

    def test_marks_comment_resolved_after_fix_without_creating_new_one(self):
        old_body = oc.MARKER + "\n## Ordnung Review: 1 offener Befund\n\nAlt"
        gh = FakeGitHub(comments=[{"id": 42, "author": BOT_GH, "body": old_body}])
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [])
        self.assertEqual(code, 0, stderr)
        self.assertIn("Kommentar 42 auf erledigt gesetzt", stdout)
        self.assertEqual([w["method"] for w in gh.writes], ["PATCH"])
        self.assertEqual(len(gh.comments), 1)
        self.assertIn("## Ordnung Review: erledigt", gh.comments[0]["body"])
        self.assertNotIn("Alt", gh.comments[0]["body"])
        # Ein weiterer sauberer Lauf (auch mit neuer SHA) aktualisiert den erledigten Kommentar nicht endlos.
        gh.default_head = SHA_OTHER
        self.write_report([])
        fake2 = FakeTransport(gh)
        argv = [
            "publish",
            "--report", self.report_path,
            "--kind", "github",
            "--server-url", "https://github.com",
            "--repo", "owner/repo",
            "--number", "7",
            "--head-sha", SHA_OTHER,
            "--bot-login", BOT_GH,
            "--check-exit-code", "0",
            "--apply",
        ]
        code, stdout, stderr = run_main(
            argv, transport=fake2, env={"ORDNUNG_COMMENT_TOKEN": TOKEN}
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("bereits aktuell", stdout)
        self.assertEqual(len(gh.writes), 1)
        self.assertEqual([c["method"] for c in fake2.calls], ["GET", "GET"])

    def test_resolved_comment_is_reopened_when_findings_return(self):
        resolved = oc.render_comment(make_target("github"), [])
        gh = FakeGitHub(comments=[{"id": 7, "author": BOT_GH, "body": resolved}])
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertIn("Kommentar 7 aktualisiert (1 offene Befunde)", stdout)
        self.assertEqual([w["method"] for w in gh.writes], ["PATCH"])
        self.assertEqual(len(gh.comments), 1)
        self.assertIn("## Ordnung Review: 1 offener Befund", gh.comments[0]["body"])
        self.assertNotIn("erledigt", gh.comments[0]["body"].splitlines()[1])

    def test_apply_accepts_nonempty_report_with_exit_code_0(self):
        gh = FakeGitHub()
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding()], exit_code=0)
        self.assertEqual(code, 0, stderr)
        self.assertIn("erstellt", stdout)
        self.assertEqual([w["method"] for w in gh.writes], ["POST"])

    def test_apply_rejects_empty_report_with_exit_code_1_without_network(self):
        gh = FakeGitHub()
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [], exit_code=1)
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("leeren Befundbericht", stderr)
        self.assertEqual(fake.calls, [])
        self.assertEqual(gh.writes, [])

    def test_clean_pr_without_existing_comment_creates_nothing(self):
        gh = FakeGitHub()
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [])
        self.assertEqual(code, 0, stderr)
        self.assertIn("nichts zu tun", stdout)
        self.assertEqual(gh.writes, [])
        self.assertEqual(gh.comments, [])
        self.assertEqual(gh.head_calls, 1)

    def test_only_own_bot_marked_comments_are_considered(self):
        gh = FakeGitHub(comments=[
            {"id": 10, "author": "human-reviewer", "body": oc.MARKER + "\nFake"},
            {"id": 11, "author": BOT_GH, "body": "Manueller Bot-Kommentar ohne Marker"},
            {"id": 12, "author": BOT_GH, "body": "Text\n" + oc.MARKER + "\nMarker nicht in Zeile 1"},
        ])
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertIn("erstellt", stdout)
        self.assertEqual([w["method"] for w in gh.writes], ["POST"])
        self.assertEqual([c["id"] for c in gh.comments], [10, 11, 12, 101])
        self.assertEqual(gh.comments[0]["body"], oc.MARKER + "\nFake")
        self.assertEqual(gh.comments[1]["body"], "Manueller Bot-Kommentar ohne Marker")

    def test_other_author_cannot_be_resolved_or_updated(self):
        gh = FakeGitHub(comments=[
            {"id": 10, "author": "attacker", "body": oc.MARKER + "\n## Ordnung Review: erledigt\n"},
        ])
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [])
        self.assertEqual(code, 0, stderr)
        self.assertIn("nichts zu tun", stdout)
        self.assertEqual(gh.writes, [])
        self.assertEqual(gh.comments[0]["author"], "attacker")

    def test_mismatched_head_sha_aborts_before_writes(self):
        for head in (SHA_OTHER, "c" * 64):
            with self.subTest(head=head):
                gh = FakeGitHub(head=head)
                fake = FakeTransport(gh)
                code, stdout, stderr = self.apply(fake, [finding()])
                self.assertEqual(code, 2)
                self.assertEqual(stdout, "")
                self.assertIn("Head-SHA", stderr)
                self.assertEqual(gh.writes, [])
                self.assertEqual(gh.head_calls, 1)
                self.assertEqual([c["method"] for c in fake.calls], ["GET"])
                self.assertNotIn(TOKEN, stderr)

    def test_head_change_between_list_and_write_aborts_without_mutation(self):
        gh = FakeGitHub(head_sequence=[SHA, SHA_OTHER])
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("Head-SHA", stderr)
        self.assertEqual(gh.writes, [])
        self.assertEqual(gh.comments, [])
        self.assertEqual(gh.heads_returned, [SHA, SHA_OTHER])
        self.assertEqual([c["method"] for c in fake.calls], ["GET", "GET", "GET"])
        self.assertNotIn(TOKEN, stderr)

    def test_existing_bot_comment_not_updated_if_head_moved_before_write(self):
        old_body = oc.MARKER + "\nAlt"
        gh = FakeGitHub(
            comments=[{"id": 42, "author": BOT_GH, "body": old_body}],
            head_sequence=[SHA, SHA_OTHER],
        )
        fake = FakeTransport(gh)
        code, _, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertEqual(gh.writes, [])
        self.assertEqual(gh.comments[0]["body"], old_body)

    def test_paginates_comments_and_finds_bot_comment_on_later_page(self):
        comments = [{"id": i, "author": "human", "body": "Kommentar %d" % i} for i in range(1, 101)]
        comments.append({"id": 500, "author": BOT_GH, "body": oc.MARKER + "\nAlt"})
        gh = FakeGitHub(comments=comments)
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertEqual([w["method"] for w in gh.writes], ["PATCH"])
        self.assertTrue(gh.writes[0]["path"].endswith("/issues/comments/500"))
        self.assertEqual(len(gh.comments), 101)
        list_paths = [c["url"] for c in fake.calls if "/issues/7/comments" in c["url"] and c["method"] == "GET"]
        self.assertEqual(len(list_paths), 2)
        self.assertIn("page=1", list_paths[0])
        self.assertIn("page=2", list_paths[1])

    def test_duplicate_bot_comments_are_consolidated(self):
        gh = FakeGitHub(comments=[
            {"id": 9, "author": BOT_GH, "body": oc.MARKER + "\nAlt B"},
            {"id": 5, "author": BOT_GH, "body": oc.MARKER + "\nAlt A"},
            {"id": 3, "author": "human", "body": oc.MARKER + "\nFremd"},
        ])
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertIn("doppelte Kommentare des Bots entfernt", stdout)
        self.assertEqual([(w["method"], w["path"].rsplit("/", 1)[1]) for w in gh.writes], [("PATCH", "5"), ("DELETE", "9")])
        self.assertEqual(sorted(c["id"] for c in gh.comments), [3, 5])
        self.assertEqual(gh.head_calls, 2)

    def test_wrong_created_author_is_deleted_and_reported(self):
        gh = FakeGitHub(create_author="not-the-bot")
        fake = FakeTransport(gh)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("gehoert nicht", stderr)
        self.assertEqual([w["method"] for w in gh.writes], ["POST", "DELETE"])
        self.assertEqual(gh.comments, [])
        self.assertNotIn(TOKEN, stderr)

    def test_api_error_detail_is_redacted(self):
        payload = (
            "server echoed " + TOKEN + "\nAuthorization: Bearer " + TOKEN + "\x1b[31m"
        ).encode("utf-8")
        fake = FakeTransport(lambda req, n: (500, {}, payload))
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("HTTP 500", stderr)
        self.assertIn("[REDACTED]", stderr)
        self.assertNotIn(TOKEN, stderr)
        self.assertNotIn("Bearer " + TOKEN, stderr)
        self.assertNotIn("\x1b", stderr)
        self.assertEqual(len(stderr.splitlines()), 1)

    def test_network_exception_message_is_redacted(self):
        fake = FakeTransport(lambda req, n: oc.ApiError("boom " + TOKEN))
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertNotIn(TOKEN, stderr)
        self.assertIn("[REDACTED]", stderr)


class GitLabPublishTests(TempReportMixin, unittest.TestCase):
    def apply(self, fake, findings, extra=None, exit_code="auto"):
        self.write_report(findings)
        argv = ["publish"] + target_args(kind="gitlab", report=self.report_path) + ["--apply"]
        if exit_code == "auto":
            exit_code = "1" if findings else "0"
        if exit_code is not None:
            argv += ["--check-exit-code", str(exit_code)]
        if extra:
            argv += extra
        return run_main(argv, transport=fake, env={"ORDNUNG_COMMENT_TOKEN": TOKEN})

    def test_creates_note_with_private_token_header(self):
        gl = FakeGitLab()
        fake = FakeTransport(gl)
        code, stdout, stderr = self.apply(fake, [finding(path="src/app.php", line=4, severity="warning", source="llm")])
        self.assertEqual(code, 0, stderr)
        self.assertIn("Kommentar 101 erstellt", stdout)
        self.assertEqual([w["method"] for w in gl.writes], ["POST"])
        self.assertEqual(len(gl.notes), 1)
        body = gl.notes[0]["body"]
        self.assertTrue(body.startswith(oc.MARKER + "\n"))
        self.assertIn("## Ordnung Review: 1 offener Befund", body)
        self.assertIn(
            "https://gitlab.example/group/sub/project/-/blob/%s/src/app.php#L4" % SHA,
            body,
        )
        self.assertIn("Quelle: KI", body)
        for call in fake.calls:
            self.assertEqual(call["headers"].get("PRIVATE-TOKEN"), TOKEN)
            self.assertNotIn("Authorization", call["headers"])
            self.assertNotIn(TOKEN, call["url"])
            self.assertTrue(call["url"].startswith("https://gitlab.example/api/v4/projects/group%2Fsub%2Fproject/merge_requests/9"))
        self.assertEqual(
            [(c["method"], urllib.parse.urlsplit(c["url"]).path) for c in fake.calls],
            [
                ("GET", "/api/v4/projects/group%2Fsub%2Fproject/merge_requests/9"),
                ("GET", "/api/v4/projects/group%2Fsub%2Fproject/merge_requests/9/notes"),
                ("GET", "/api/v4/projects/group%2Fsub%2Fproject/merge_requests/9"),
                ("POST", "/api/v4/projects/group%2Fsub%2Fproject/merge_requests/9/notes"),
            ],
        )
        self.assertNotIn(TOKEN, stdout + stderr)

    def test_updates_and_resolves_existing_bot_note(self):
        gl = FakeGitLab(notes=[
            {"id": 4, "author": BOT_GL, "body": oc.MARKER + "\n## Ordnung Review: 2 offene Befunde\n\nAlt"},
            {"id": 3, "author": "someone-else", "body": oc.MARKER + "\nFremd"},
        ])
        fake = FakeTransport(gl)
        code, stdout, stderr = self.apply(fake, [])
        self.assertEqual(code, 0, stderr)
        self.assertIn("Kommentar 4 auf erledigt gesetzt", stdout)
        self.assertEqual([w["method"] for w in gl.writes], ["PUT"])
        self.assertTrue(gl.writes[0]["path"].endswith("/notes/4"))
        self.assertEqual(len(gl.notes), 2)
        self.assertIn("## Ordnung Review: erledigt", gl.notes[0]["body"])
        self.assertEqual(gl.notes[1]["body"], oc.MARKER + "\nFremd")

    def test_gitlab_prefers_current_mr_sha_over_stale_diff_refs(self):
        gl = FakeGitLab(head=SHA, diff_head=SHA_OTHER)
        fake = FakeTransport(gl)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertIn("erstellt", stdout)
        self.assertEqual([w["method"] for w in gl.writes], ["POST"])
        self.assertEqual(gl.heads_returned, [SHA, SHA])

    def test_gitlab_rejects_when_current_mr_sha_differs_even_if_diff_refs_matches(self):
        gl = FakeGitLab(head=SHA_OTHER, diff_head=SHA)
        fake = FakeTransport(gl)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("Head-SHA", stderr)
        self.assertEqual(fake.handler.writes, [])
        self.assertEqual([c["method"] for c in fake.calls], ["GET"])

    def test_gitlab_falls_back_to_diff_refs_if_mr_sha_missing(self):
        gl = FakeGitLab(head=SHA, diff_head=SHA, omit_mr_sha=True)
        fake = FakeTransport(gl)
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 0, stderr)
        self.assertEqual(gl.heads_returned, [SHA, SHA])

    def test_gitlab_empty_report_with_exit_code_1_rejected_without_network(self):
        gl = FakeGitLab(notes=[{"id": 4, "author": BOT_GL, "body": oc.MARKER + "\nAlt"}])
        fake = FakeTransport(gl)
        code, stdout, stderr = self.apply(fake, [], exit_code=1)
        self.assertEqual(code, 2)
        self.assertEqual(stdout, "")
        self.assertIn("leeren Befundbericht", stderr)
        self.assertEqual(fake.calls, [])
        self.assertEqual(gl.writes, [])

    def test_gitlab_apply_requires_exit_code(self):
        gl = FakeGitLab()
        fake = FakeTransport(gl)
        code, stdout, stderr = self.apply(fake, [finding()], exit_code=None)
        self.assertEqual(code, 2)
        self.assertIn("--check-exit-code", stderr)
        self.assertEqual(fake.calls, [])

    def test_gitlab_head_sha_mismatch_aborts(self):
        gl = FakeGitLab(head=SHA_OTHER)
        fake = FakeTransport(gl)
        code, _, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertIn("Head-SHA", stderr)
        self.assertEqual(gl.writes, [])
        self.assertEqual([c["method"] for c in fake.calls], ["GET"])

    def test_gitlab_second_head_check_before_write(self):
        gl = FakeGitLab(head_sequence=[SHA, SHA_OTHER])
        fake = FakeTransport(gl)
        code, _, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertEqual(gl.writes, [])
        self.assertEqual(gl.heads_returned, [SHA, SHA_OTHER])

    def test_gitlab_api_error_redacts_token(self):
        payload = ("invalid token " + TOKEN).encode("utf-8")
        fake = FakeTransport(lambda req, n: (401, {}, payload))
        code, stdout, stderr = self.apply(fake, [finding()])
        self.assertEqual(code, 2)
        self.assertIn("HTTP 401", stderr)
        self.assertIn("[REDACTED]", stderr)
        self.assertNotIn(TOKEN, stderr)
        self.assertNotIn(TOKEN, stdout)


if __name__ == "__main__":
    unittest.main()
