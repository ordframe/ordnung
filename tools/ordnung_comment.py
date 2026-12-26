#!/usr/bin/env python3
"""Optionales Hilfstool: Ordnung-Befunde als einen PR/MR-Kommentar veröffentlichen.

Nur Python-3-Standardbibliothek. Standard ist ein reiner Dry-Run ohne Netzwerk
und ohne Token; Schreibzugriffe erfolgen ausschliesslich mit ``--apply`` in
einem vertrauenswuerdigen Job.
"""

from __future__ import annotations

import argparse
import dataclasses
import errno
import json
import os
import re
import ssl
import stat
import sys
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Callable, Dict, List, Mapping, Optional, Sequence, Tuple

MARKER = "<!-- ordnung:review-comment v1 -->"

class _SafeArgumentParser(argparse.ArgumentParser):
    """Verhindert, dass versehentlich als Argument uebergebene Geheimnisse im Log landen."""

    def __init__(self, *args: Any, **kwargs: Any) -> None:
        kwargs.setdefault("allow_abbrev", False)
        super().__init__(*args, **kwargs)

    def error(self, message: str) -> None:  # type: ignore[override]
        if message.startswith("unrecognized arguments:"):
            message = "unrecognized arguments (values redacted)"
        message = re.sub(
            r"(?i)(--?[a-z0-9-]*token[a-z0-9-]*)(?:=|\s+)\S+",
            r"\1 [REDACTED]",
            message,
        )
        super().error(message)
USER_AGENT = "ordnung-comment/1"
MAX_BODY_CHARS = 60_000
MAX_REPORT_BYTES = 8 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_ERROR_BODY = 2_048
MAX_FINDINGS = 5_000
PAGE_SIZE = 100
MAX_PAGES = 20
HTTP_TIMEOUT_SECONDS = 20

SEVERITIES = ("info", "warning", "error")
SOURCES = ("static", "llm", "repro")
VERIFICATIONS = ("confirmed", "unverified")
SEVERITY_LABELS = {"info": "Hinweis", "warning": "Warnung", "error": "Fehler"}
SOURCE_LABELS = {"static": "statisch", "llm": "KI", "repro": "Reproduktion"}
VERIFICATION_LABELS = {
    "confirmed": "KI-Gegenprüfung bestätigt",
    "unverified": "KI ohne Gegenprüfung",
}
REPORT_FIELDS = frozenset(
    {"path", "line", "severity", "rule", "message", "suggestion", "source"}
)
OPTIONAL_REPORT_FIELDS = frozenset({"verification"})

_HEX_SHA = re.compile(r"(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})")
_REPO_SEGMENT = re.compile(r"[A-Za-z0-9_.-]+")
_BOT_LOGIN = re.compile(r"[A-Za-z0-9_.\-\[\]]{1,100}")
_ENV_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


class UserError(Exception):
    """Erwarteter Fehler mit sicher auszugebender Meldung."""


class ApiError(Exception):
    """Fehler bei der API-Kommunikation (Meldung wird vor Ausgabe redigiert)."""

    def __init__(self, message: str, status: Optional[int] = None) -> None:
        super().__init__(message)
        self.status = status


@dataclasses.dataclass(frozen=True)
class Finding:
    path: str
    line: int
    severity: str
    rule: str
    message: str
    suggestion: Optional[str]
    source: str
    verification: Optional[str] = None


@dataclasses.dataclass(frozen=True)
class Target:
    kind: str  # "github" oder "gitlab"
    server_url: str
    repo: str
    number: int
    head_sha: str
    bot_login: str

    @property
    def short_sha(self) -> str:
        return self.head_sha[:7]


@dataclasses.dataclass(frozen=True)
class Comment:
    id: int
    author: str
    body: str


@dataclasses.dataclass(frozen=True)
class PublishResult:
    action: str  # created, updated, resolved, unchanged, noop
    comment_id: Optional[int]
    removed_duplicates: int
    open_findings: int


# ---------------------------------------------------------------------------
# Eingaben validieren
# ---------------------------------------------------------------------------


def _validate_sha(raw: str) -> str:
    if not isinstance(raw, str) or not _HEX_SHA.fullmatch(raw):
        raise UserError(
            "--head-sha muss ein vollstaendiger Git-Commit-Hash sein (40 oder 64 Hex-Zeichen)"
        )
    return raw.lower()


def _validate_repo(kind: str, raw: str) -> str:
    if not isinstance(raw, str) or not raw or len(raw) > 200:
        raise UserError("--repo/--project fehlt oder ist zu lang")
    parts = raw.split("/")
    if kind == "github" and len(parts) != 2:
        raise UserError("--repo muss bei GitHub die Form owner/repo haben")
    if len(parts) < 2:
        raise UserError("--repo/--project muss die Form Gruppe/Projekt haben")
    for part in parts:
        if (
            not part
            or not _REPO_SEGMENT.fullmatch(part)
            or part in (".", "..")
            or len(part) > 100
        ):
            raise UserError(
                "--repo/--project enthaelt ein ungueltiges Pfadsegment "
                "(erlaubt: Buchstaben, Ziffern, _, ., -)"
            )
    return raw


def _validate_server_url(raw: str) -> str:
    if not isinstance(raw, str) or not raw or len(raw) > 512:
        raise UserError("--server-url fehlt oder ist zu lang")
    if any(ord(ch) <= 0x20 or ord(ch) == 0x7F for ch in raw):
        raise UserError("--server-url enthaelt Leer- oder Steuerzeichen")
    parts = urllib.parse.urlsplit(raw)
    if parts.scheme.lower() != "https":
        raise UserError("--server-url muss https:// verwenden")
    if parts.username is not None or parts.password is not None:
        raise UserError("--server-url darf keine Zugangsdaten enthalten")
    if not parts.hostname:
        raise UserError("--server-url enthaelt keinen Host")
    try:
        parts.port  # löst ValueError bei ungueltigem Port aus
    except ValueError:
        raise UserError("--server-url enthaelt einen ungueltigen Port") from None
    if parts.query or parts.fragment:
        raise UserError("--server-url darf keine Query und kein Fragment enthalten")
    path = parts.path.rstrip("/")
    if path:
        if not path.startswith("/"):
            raise UserError("--server-url enthaelt einen ungueltigen Pfad")
        segments = path.split("/")[1:]
        if any(seg in ("", ".", "..") for seg in segments):
            raise UserError("--server-url enthaelt einen ungueltigen Pfad")
    netloc = parts.netloc.lower()
    return "https://" + netloc + path


def _validate_number(raw: Any) -> int:
    text = str(raw)
    if not re.fullmatch(r"[1-9][0-9]{0,9}", text):
        raise UserError("--number muss eine positive ganze Zahl sein")
    value = int(text)
    if value > 2_147_483_647:
        raise UserError("--number ist zu gross")
    return value


def _validate_bot_login(raw: str) -> str:
    if not isinstance(raw, str) or not _BOT_LOGIN.fullmatch(raw) or raw in (".", ".."):
        raise UserError(
            "--bot-login ist ungueltig (erlaubt: Buchstaben, Ziffern, _, ., -, [ ])"
        )
    return raw


def _validate_token_env(raw: str) -> str:
    if not isinstance(raw, str) or not _ENV_NAME.fullmatch(raw):
        raise UserError(
            "--token-env muss ein gueltiger Umgebungsvariablenname sein, z. B. ORDNUNG_COMMENT_TOKEN"
        )
    return raw


def build_target(args: argparse.Namespace) -> Target:
    kind = args.kind
    server_url = _validate_server_url(args.server_url)
    repo = _validate_repo(kind, args.repo)
    number = _validate_number(args.number)
    head_sha = _validate_sha(args.head_sha)
    bot_login = _validate_bot_login(args.bot_login)
    return Target(
        kind=kind,
        server_url=server_url,
        repo=repo,
        number=number,
        head_sha=head_sha,
        bot_login=bot_login,
    )


def _validate_finding_path(path: Any) -> str:
    if not isinstance(path, str) or not path or len(path) > 1024:
        raise UserError("Befund enthaelt einen ungueltigen Dateipfad")
    if path.startswith("/") or path.endswith("/") or "\\" in path:
        raise UserError("Befund enthaelt einen ungueltigen Dateipfad")
    for ch in path:
        category = unicodedata.category(ch)
        if ord(ch) < 0x20 or ord(ch) == 0x7F or category in ("Cc", "Cf", "Cs", "Zl", "Zp"):
            raise UserError("Befund enthaelt einen ungueltigen Dateipfad")
    for segment in path.split("/"):
        if segment in ("", ".", ".."):
            raise UserError("Befund enthaelt einen ungueltigen Dateipfad")
    return path


def _require_text(value: Any, field: str, max_length: int, allow_empty: bool = True) -> str:
    if not isinstance(value, str):
        raise UserError("Befund: Feld '%s' muss eine Zeichenkette sein" % field)
    if len(value) > max_length:
        raise UserError("Befund: Feld '%s' ist zu lang" % field)
    if not allow_empty and not value:
        raise UserError("Befund: Feld '%s' darf nicht leer sein" % field)
    return value


def _parse_report_bytes(raw: bytes) -> List[Finding]:
    if len(raw) > MAX_REPORT_BYTES:
        raise UserError("Bericht ist groesser als 8 MiB")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise UserError("Bericht ist kein gueltiges UTF-8") from None
    try:
        data = json.loads(
            text,
            parse_constant=lambda value: (_ for _ in ()).throw(ValueError("Nicht endliche Zahl")),
        )
    except (ValueError, RecursionError):
        raise UserError("Bericht ist kein gueltiges JSON") from None
    if not isinstance(data, list):
        raise UserError("Bericht muss ein JSON-Array von Befunden sein")
    if len(data) > MAX_FINDINGS:
        raise UserError("Bericht enthaelt zu viele Befunde (maximal %d)" % MAX_FINDINGS)
    findings: List[Finding] = []
    for index, item in enumerate(data, 1):
        if not isinstance(item, dict):
            raise UserError("Befund %d ist kein JSON-Objekt" % index)
        keys = set(item.keys())
        allowed_fields = REPORT_FIELDS | OPTIONAL_REPORT_FIELDS
        if not REPORT_FIELDS.issubset(keys) or not keys.issubset(allowed_fields):
            raise UserError(
                "Befund %d hat nicht genau die erwarteten Felder %s (optional: %s)"
                % (
                    index,
                    ", ".join(sorted(REPORT_FIELDS)),
                    ", ".join(sorted(OPTIONAL_REPORT_FIELDS)),
                )
            )
        path = _validate_finding_path(item["path"])
        line = item["line"]
        if isinstance(line, bool) or not isinstance(line, int):
            raise UserError("Befund %d: Feld 'line' muss eine ganze Zahl sein" % index)
        if line < 0 or line > 2_000_000_000:
            raise UserError("Befund %d: Feld 'line' liegt ausserhalb des erlaubten Bereichs" % index)
        severity = item["severity"]
        if not isinstance(severity, str) or severity not in SEVERITIES:
            raise UserError("Befund %d: unbekannter Schweregrad" % index)
        source = item["source"]
        if not isinstance(source, str) or source not in SOURCES:
            raise UserError("Befund %d: unbekannte Quelle" % index)
        verification: Optional[str] = None
        if "verification" in item:
            raw_verification = item["verification"]
            if not isinstance(raw_verification, str) or raw_verification not in VERIFICATIONS:
                raise UserError("Befund %d: ungueltiger Gegenpruefungsstatus" % index)
            if source != "llm":
                raise UserError(
                    "Befund %d: Gegenpruefung ist nur bei Quelle 'llm' erlaubt" % index
                )
            verification = raw_verification
        rule = _require_text(item["rule"], "rule", 256, allow_empty=False)
        message = _require_text(item["message"], "message", 8_000)
        suggestion = item["suggestion"]
        if suggestion is None:
            parsed_suggestion = None
        else:
            parsed_suggestion = _require_text(suggestion, "suggestion", 8_000)
        findings.append(
            Finding(
                path=path,
                line=line,
                severity=severity,
                rule=rule,
                message=message,
                suggestion=parsed_suggestion,
                source=source,
                verification=verification,
            )
        )
    return findings


def read_report(path: str) -> List[Finding]:
    if path == "-":
        stream = getattr(sys.stdin, "buffer", sys.stdin)
        try:
            raw = stream.read(MAX_REPORT_BYTES + 1)
        except OSError:
            raise UserError("Bericht konnte nicht von stdin gelesen werden") from None
        if isinstance(raw, str):
            raw = raw.encode("utf-8")
    else:
        fd = -1
        try:
            if os.path.islink(path):
                raise UserError("Berichtspfad darf kein Symlink sein: %s" % path)
            flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
            fd = os.open(path, flags)
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                raise UserError("Bericht muss eine regulaere Datei sein: %s" % path)
            handle = os.fdopen(fd, "rb")
            fd = -1
            with handle:
                raw = handle.read(MAX_REPORT_BYTES + 1)
        except UserError:
            raise
        except OSError as exc:
            if exc.errno == errno.ELOOP:
                raise UserError("Berichtspfad darf kein Symlink sein: %s" % path) from None
            raise UserError("Bericht konnte nicht gelesen werden: %s" % path) from None
        finally:
            if fd >= 0:
                os.close(fd)
    return _parse_report_bytes(raw)


# ---------------------------------------------------------------------------
# Sicheres Markdown-Rendering
# ---------------------------------------------------------------------------


def _clean_text(value: str, multiline: bool) -> str:
    value = value.replace("\r\n", "\n").replace("\r", "\n")
    out: List[str] = []
    for ch in value:
        if ch == "\n":
            out.append("\n")
            continue
        if ch == "\t":
            out.append("    ")
            continue
        if ch in ("\u2028", "\u2029", "\u0085"):
            out.append("\n")
            continue
        category = unicodedata.category(ch)
        if category.startswith("C") or category in ("Zl", "Zp"):
            continue
        out.append(ch)
    text = "".join(out)
    if not multiline:
        text = text.replace("\n", " ")
    return text


def _backtick_fence(text: str, minimum: int) -> str:
    longest = 0
    for match in re.finditer(r"`+", text):
        longest = max(longest, len(match.group(0)))
    return "`" * max(minimum, longest + 1)


def inline_code(value: str) -> str:
    """Untrusted Text als Markdown-Code-Span (nie als HTML oder Link)."""
    text = _clean_text(value, multiline=False)
    if not text:
        return "` `"
    fence = _backtick_fence(text, 1)
    # Padding verhindert, dass Inhalt und Delimiter zu einer laengeren Backtick-Folge verschmelzen
    # und erhaelt fuehrende/nachfolgende Leerzeichen.
    needs_padding = (
        text.startswith("`")
        or text.endswith("`")
        or (text.startswith(" ") and text.endswith(" ") and bool(text.strip(" ")))
    )
    if needs_padding:
        return fence + " " + text + " " + fence
    return fence + text + fence


def fenced_code(value: str) -> str:
    """Untrusted Text als Fenced Code Block; Delimiter laenger als jeder Inhalt."""
    text = _clean_text(value, multiline=True).strip("\n")
    fence = _backtick_fence(text, 3)
    return fence + "text\n" + text + "\n" + fence


def _encoded_path(path: str) -> str:
    return "/".join(urllib.parse.quote(segment, safe="") for segment in path.split("/"))


def line_url(target: Target, finding: Finding) -> Optional[str]:
    if finding.line <= 0:
        return None
    encoded = _encoded_path(finding.path)
    if target.kind == "github":
        return "%s/%s/blob/%s/%s#L%d" % (
            target.server_url,
            target.repo,
            target.head_sha,
            encoded,
            finding.line,
        )
    return "%s/%s/-/blob/%s/%s#L%d" % (
        target.server_url,
        target.repo,
        target.head_sha,
        encoded,
        finding.line,
    )


def _render_finding(target: Target, index: int, finding: Finding) -> str:
    if finding.line > 0:
        location = inline_code("%s:%d" % (finding.path, finding.line))
    else:
        location = inline_code(finding.path) + " (ohne Zeilenzuordnung)"
    lines = [
        "### %d. %s · %s" % (index, SEVERITY_LABELS[finding.severity], location),
        "",
    ]
    meta: List[str] = []
    url = line_url(target, finding)
    if url is not None:
        meta.append("[Zeile öffnen](%s)" % url)
    meta.append("Regel: %s" % inline_code(finding.rule))
    meta.append("Quelle: %s" % SOURCE_LABELS[finding.source])
    if finding.source == "llm" and finding.verification in VERIFICATION_LABELS:
        meta.append(VERIFICATION_LABELS[finding.verification])
    lines.append(" · ".join(meta))
    lines.append("")
    lines.append("**Meldung**")
    lines.append("")
    lines.append(fenced_code(finding.message))
    if finding.suggestion is not None and finding.suggestion.strip() != "":
        lines.append("")
        lines.append("**Vorschlag**")
        lines.append("")
        lines.append(fenced_code(finding.suggestion))
    return "\n".join(lines) + "\n\n"


def render_open_comment(target: Target, findings: Sequence[Finding]) -> str:
    counts = {
        "error": sum(1 for f in findings if f.severity == "error"),
        "warning": sum(1 for f in findings if f.severity == "warning"),
        "info": sum(1 for f in findings if f.severity == "info"),
    }
    total = len(findings)
    title = "1 offener Befund" if total == 1 else "%d offene Befunde" % total
    header = "\n".join(
        [
            MARKER,
            "## Ordnung Review: %s" % title,
            "",
            "Stand: Commit %s · %d Fehler · %d Warnungen · %d Hinweise"
            % (
                inline_code(target.short_sha),
                counts["error"],
                counts["warning"],
                counts["info"],
            ),
            "",
            "",
        ]
    )
    blocks: List[str] = []
    used = len(header)
    omitted = 0
    reserve = 256
    for index, finding in enumerate(findings, 1):
        block = _render_finding(target, index, finding)
        if used + len(block) + reserve > MAX_BODY_CHARS:
            omitted = total - index + 1
            break
        blocks.append(block)
        used += len(block)
    body = header + "".join(blocks)
    if omitted:
        body += (
            "_Hinweis: %d weitere Befunde passen nicht in die Kommentargröße "
            "und wurden hier ausgelassen._\n" % omitted
        )
    if len(body) > MAX_BODY_CHARS:
        raise UserError("Kommentartext ueberschreitet die Groessengrenze")
    return body


def render_resolved_comment(target: Target) -> str:
    return "\n".join(
        [
            MARKER,
            "## Ordnung Review: erledigt",
            "",
            "Stand: Commit %s" % inline_code(target.short_sha),
            "",
            "Für diesen Stand meldet `ordnung check` keine offenen Befunde. "
            "Frühere Hinweise in diesem Kommentar sind erledigt.",
            "",
        ]
    )


def render_comment(target: Target, findings: Sequence[Finding]) -> str:
    if findings:
        return render_open_comment(target, findings)
    return render_resolved_comment(target)


def is_marked(body: str) -> bool:
    """Erkennt nur unseren versteckten Marker in der ersten Zeile."""
    lines = body.lstrip("\ufeff").splitlines()
    return bool(lines) and lines[0].strip() == MARKER


def is_resolved_body(body: str) -> bool:
    lines = body.lstrip("\ufeff").splitlines()
    return len(lines) >= 2 and lines[1].strip() == "## Ordnung Review: erledigt"


# ---------------------------------------------------------------------------
# HTTP-Transport (nur https, keine Redirects, Token nie in URL oder Logs)
# ---------------------------------------------------------------------------


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: D401
        # Redirects ablehnen, damit Authorization/PRIVATE-TOKEN nie an ein anderes Ziel geht.
        return None


class UrllibTransport:
    """Minimaler Transport; fuer Tests wird stattdessen ein Mock injiziert."""

    def request(
        self,
        method: str,
        url: str,
        headers: Mapping[str, str],
        body: Optional[bytes] = None,
        timeout: float = HTTP_TIMEOUT_SECONDS,
    ) -> Tuple[int, Mapping[str, str], bytes]:
        if not url.startswith("https://"):
            raise ApiError("Unsicherer API-URL abgelehnt (nur https)")
        request = urllib.request.Request(
            url, data=body, headers=dict(headers), method=method
        )
        opener = urllib.request.build_opener(
            urllib.request.HTTPSHandler(context=ssl.create_default_context()),
            _NoRedirect(),
        )
        try:
            with opener.open(request, timeout=timeout) as response:
                data = response.read(MAX_RESPONSE_BYTES + 1)
                if len(data) > MAX_RESPONSE_BYTES:
                    raise ApiError("Antwort des Servers ist zu gross")
                return response.status, dict(response.headers.items()), data
        except urllib.error.HTTPError as exc:
            try:
                raw = exc.read(MAX_ERROR_BODY + 1)
            except Exception:
                raw = b""
            detail = raw[:MAX_ERROR_BODY].decode("utf-8", "replace")
            detail = " ".join(detail.split())[:300]
            message = "HTTP %d" % exc.code
            if detail:
                message += ": " + detail
            raise ApiError(message, exc.code) from None
        except (urllib.error.URLError, OSError, TimeoutError) as exc:
            reason = getattr(exc, "reason", None) or str(exc)
            raise ApiError("Netzwerkfehler: %s" % str(reason)[:300]) from None


class BaseClient:
    api_base: str
    accept: str

    def __init__(
        self,
        transport: Any,
        server_url: str,
        repo: str,
        number: int,
        token: str,
    ) -> None:
        self.transport = transport
        self.server_url = server_url
        self.repo = repo
        self.number = number
        self._token_env = token  # nur fuer Header, nie fuer Ausgaben

    def _auth_headers(self) -> Dict[str, str]:
        raise NotImplementedError

    def _request_json(
        self, method: str, path: str, payload: Optional[Mapping[str, Any]] = None
    ) -> Any:
        url = self.api_base + path
        headers = {
            "Accept": self.accept,
            "User-Agent": USER_AGENT,
        }
        headers.update(self._auth_headers())
        body: Optional[bytes] = None
        if payload is not None:
            body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            headers["Content-Type"] = "application/json; charset=utf-8"
        status, _response_headers, raw = self.transport.request(
            method, url, headers, body
        )
        if not isinstance(status, int) or not (200 <= status < 300):
            detail = raw[:300].decode("utf-8", "replace") if raw else ""
            raise ApiError(
                "HTTP %s: %s" % (status, " ".join(detail.split())),
                status if isinstance(status, int) else None,
            )
        if not raw:
            return None
        try:
            return json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError, RecursionError):
            raise ApiError("Ungueltige JSON-Antwort vom Server", status) from None

    def _list_pages(
        self,
        path_for_page: Callable[[int], str],
        extract: Callable[[Any], Comment],
    ) -> List[Comment]:
        comments: List[Comment] = []
        for page in range(1, MAX_PAGES + 1):
            data = self._request_json("GET", path_for_page(page))
            if not isinstance(data, list):
                raise ApiError("Unerwartetes Antwortformat beim Auflisten der Kommentare")
            for item in data:
                comments.append(extract(item))
            if len(data) < PAGE_SIZE:
                return comments
        raise ApiError(
            "Zu viele Kommentare auf dem PR/MR (mehr als %d Seiten)" % MAX_PAGES
        )

    def current_head_sha(self) -> str:
        raise NotImplementedError

    def list_comments(self) -> List[Comment]:
        raise NotImplementedError

    def create_comment(self, body: str) -> Comment:
        raise NotImplementedError

    def update_comment(self, comment_id: int, body: str) -> Comment:
        raise NotImplementedError

    def delete_comment(self, comment_id: int) -> None:
        raise NotImplementedError


def _comment_id(value: Any) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        raise ApiError("Unerwartete Kommentar-ID in der API-Antwort")
    return value


def _comment_body(value: Any) -> str:
    if value is None:
        return ""
    if not isinstance(value, str):
        raise ApiError("Unerwarteter Kommentartext in der API-Antwort")
    return value


class GitHubClient(BaseClient):
    accept = "application/vnd.github+json"

    def __init__(
        self,
        transport: Any,
        server_url: str,
        repo: str,
        number: int,
        token: str,
    ) -> None:
        super().__init__(transport, server_url, repo, number, token)
        parsed = urllib.parse.urlsplit(server_url)
        if (
            parsed.hostname == "github.com"
            and parsed.port in (None, 443)
            and parsed.path == ""
        ):
            self.api_base = "https://api.github.com"
        else:
            self.api_base = server_url + "/api/v3"

    def _auth_headers(self) -> Dict[str, str]:
        return {
            "Authorization": "Bearer " + self._token_env,
            "X-GitHub-Api-Version": "2022-11-28",
        }

    @staticmethod
    def _extract_comment(item: Any) -> Comment:
        if not isinstance(item, dict):
            raise ApiError("Unerwartetes Kommentarformat in der API-Antwort")
        user = item.get("user")
        author = ""
        if isinstance(user, dict) and isinstance(user.get("login"), str):
            author = user["login"]
        return Comment(
            id=_comment_id(item.get("id")),
            author=author,
            body=_comment_body(item.get("body")),
        )

    def current_head_sha(self) -> str:
        data = self._request_json(
            "GET", "/repos/%s/pulls/%d" % (self.repo, self.number)
        )
        if not isinstance(data, dict):
            raise ApiError("Unerwartete PR-Antwort der API")
        head = data.get("head")
        sha = head.get("sha") if isinstance(head, dict) else None
        if not isinstance(sha, str) or not _HEX_SHA.fullmatch(sha):
            raise ApiError("API-Antwort enthaelt keine gueltige Head-SHA")
        return sha.lower()

    def list_comments(self) -> List[Comment]:
        return self._list_pages(
            lambda page: "/repos/%s/issues/%d/comments?per_page=%d&page=%d"
            % (self.repo, self.number, PAGE_SIZE, page),
            self._extract_comment,
        )

    def create_comment(self, body: str) -> Comment:
        data = self._request_json(
            "POST",
            "/repos/%s/issues/%d/comments" % (self.repo, self.number),
            {"body": body},
        )
        return self._extract_comment(data)

    def update_comment(self, comment_id: int, body: str) -> Comment:
        data = self._request_json(
            "PATCH",
            "/repos/%s/issues/comments/%d" % (self.repo, comment_id),
            {"body": body},
        )
        return self._extract_comment(data)

    def delete_comment(self, comment_id: int) -> None:
        self._request_json(
            "DELETE", "/repos/%s/issues/comments/%d" % (self.repo, comment_id)
        )


class GitLabClient(BaseClient):
    accept = "application/json"

    def __init__(
        self,
        transport: Any,
        server_url: str,
        repo: str,
        number: int,
        token: str,
    ) -> None:
        super().__init__(transport, server_url, repo, number, token)
        self.api_base = server_url + "/api/v4"
        self._project = urllib.parse.quote(repo, safe="")
        self._mr = "/projects/%s/merge_requests/%d" % (self._project, number)

    def _auth_headers(self) -> Dict[str, str]:
        return {"PRIVATE-TOKEN": self._token_env}

    @staticmethod
    def _extract_comment(item: Any) -> Comment:
        if not isinstance(item, dict):
            raise ApiError("Unerwartetes Kommentarformat in der API-Antwort")
        author = item.get("author")
        username = ""
        if isinstance(author, dict) and isinstance(author.get("username"), str):
            username = author["username"]
        return Comment(
            id=_comment_id(item.get("id")),
            author=username,
            body=_comment_body(item.get("body")),
        )

    def current_head_sha(self) -> str:
        data = self._request_json("GET", self._mr)
        if not isinstance(data, dict):
            raise ApiError("Unerwartete MR-Antwort der API")
        # Der aktuelle MR-SHA ist massgeblich; diff_refs kann nach einem Push veraltet sein.
        sha = data.get("sha")
        if not isinstance(sha, str) or not _HEX_SHA.fullmatch(sha):
            diff_refs = data.get("diff_refs")
            sha = diff_refs.get("head_sha") if isinstance(diff_refs, dict) else None
        if not isinstance(sha, str) or not _HEX_SHA.fullmatch(sha):
            raise ApiError("API-Antwort enthaelt keine gueltige Head-SHA")
        return sha.lower()

    def list_comments(self) -> List[Comment]:
        return self._list_pages(
            lambda page: "%s/notes?per_page=%d&page=%d"
            % (self._mr, PAGE_SIZE, page),
            self._extract_comment,
        )

    def create_comment(self, body: str) -> Comment:
        data = self._request_json("POST", self._mr + "/notes", {"body": body})
        return self._extract_comment(data)

    def update_comment(self, comment_id: int, body: str) -> Comment:
        data = self._request_json(
            "PUT", "%s/notes/%d" % (self._mr, comment_id), {"body": body}
        )
        return self._extract_comment(data)

    def delete_comment(self, comment_id: int) -> None:
        self._request_json("DELETE", "%s/notes/%d" % (self._mr, comment_id))


def make_client(transport: Any, target: Target, token: str) -> BaseClient:
    if target.kind == "github":
        return GitHubClient(
            transport, target.server_url, target.repo, target.number, token
        )
    return GitLabClient(transport, target.server_url, target.repo, target.number, token)


# ---------------------------------------------------------------------------
# Veroeffentlichen / Aktualisieren
# ---------------------------------------------------------------------------


def _verify_head(client: BaseClient, target: Target) -> None:
    current = client.current_head_sha()
    if current.lower() != target.head_sha:
        raise UserError(
            "Head-SHA stimmt nicht mit --head-sha ueberein "
            "(erwartet %s, aktuell %s). Nichts veroeffentlicht."
            % (target.head_sha[:12], current[:12])
        )


def publish(
    client: BaseClient, target: Target, findings: Sequence[Finding]
) -> PublishResult:
    desired = render_comment(target, findings)
    _verify_head(client, target)
    comments = client.list_comments()

    bot = target.bot_login.casefold()
    own = sorted(
        (
            comment
            for comment in comments
            if comment.author.casefold() == bot and is_marked(comment.body)
        ),
        key=lambda comment: comment.id,
    )
    canonical = own[0] if own else None
    extras = own[1:]

    write = False
    if findings:
        if canonical is None:
            action = "created"
            write = True
        elif canonical.body == desired:
            action = "unchanged"
        else:
            action = "updated"
            write = True
    else:
        if canonical is None:
            action = "noop"
        elif canonical.body == desired or is_resolved_body(canonical.body):
            # Ein bereits erledigter Kommentar bleibt bei weiteren sauberen Staenden unveraendert.
            action = "unchanged"
        else:
            action = "resolved"
            write = True

    # Zweite Head-Pruefung unmittelbar vor Schreibzugriffen.
    if write or extras:
        _verify_head(client, target)

    comment_id: Optional[int] = canonical.id if canonical else None
    if action == "created":
        created = client.create_comment(desired)
        if created.author.casefold() != bot:
            try:
                client.delete_comment(created.id)
            except Exception:
                pass
            raise UserError(
                "Der erstellte Kommentar gehoert nicht zum angegebenen --bot-login "
                "und wurde entfernt."
            )
        comment_id = created.id
    elif write and canonical is not None:
        updated = client.update_comment(canonical.id, desired)
        if updated.author.casefold() != bot:
            raise UserError(
                "Der aktualisierte Kommentar gehoert nicht zum angegebenen --bot-login."
            )

    removed = 0
    for extra in extras:
        client.delete_comment(extra.id)
        removed += 1

    return PublishResult(
        action=action,
        comment_id=comment_id,
        removed_duplicates=removed,
        open_findings=len(findings),
    )


def read_token(env_name: str) -> str:
    token = os.environ.get(env_name)
    if token is None or token.strip() == "":
        raise UserError(
            "Umgebungsvariable %s enthaelt kein Token (nur fuer --apply noetig)" % env_name
        )
    token = token.strip()
    if len(token) > 4096:
        raise UserError("Token aus %s ist zu lang" % env_name)
    if any(ord(ch) <= 0x20 or ord(ch) == 0x7F for ch in token):
        raise UserError("Token aus %s enthaelt unerwartete Zeichen" % env_name)
    return token


def redact(text: str, token: Optional[str]) -> str:
    """Entfernt Token und bekannte Auth-Header aus Fehlermeldungen."""
    if token:
        text = text.replace(token, "[REDACTED]")
    text = re.sub(
        r"(?i)\b(authorization|private-token|bearer)\b\s*[:=]?\s*\S+",
        r"\1: [REDACTED]",
        text,
    )
    text = _clean_text(text, multiline=False)
    return text[:1000]


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _add_target_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument(
        "--report", required=True, help="JSON-Ausgabe von 'ordnung check --format json' oder -"
    )
    parser.add_argument(
        "--kind", required=True, choices=("github", "gitlab"), help="Zielplattform"
    )
    parser.add_argument(
        "--server-url",
        required=True,
        help="Vertrauenswuerdige Web-Basis, z. B. https://github.com oder https://gitlab.example",
    )
    parser.add_argument("--repo", required=True, help="owner/repo bzw. Gruppe/Projekt")
    parser.add_argument("--number", required=True, help="PR-Nummer bzw. MR-IID")
    parser.add_argument(
        "--head-sha",
        required=True,
        help="Vollstaendige Commit-SHA, die ordnung geprueft hat (vom vertrauenswuerdigen Event)",
    )
    parser.add_argument(
        "--bot-login",
        required=True,
        help="Exakter Login des eigenen Bot-Kontos (nur dessen Kommentare werden geaendert)",
    )
    parser.add_argument(
        "--check-exit-code",
        type=int,
        default=None,
        help=(
            "Exit-Code von ordnung check; bei publish --apply zwingend 0 oder 1. "
            "2, fehlende Angabe bei --apply und leeres Ergebnis mit 1 werden abgelehnt"
        ),
    )
    parser.add_argument(
        "--output", default=None, help="Kommentartext zusätzlich in Datei schreiben"
    )


def build_parser() -> argparse.ArgumentParser:
    parser = _SafeArgumentParser(
        prog="ordnung_comment.py",
        description=(
            "Erzeugt aus 'ordnung check --format json' einen einzigen "
            "aktualisierbaren PR/MR-Kommentar. Standard ist Dry-Run ohne Netzwerk."
        ),
    )
    sub = parser.add_subparsers(dest="command", required=True)

    render = sub.add_parser(
        "render",
        help="Kommentartext offline erzeugen (für readonly Check-Jobs)",
    )
    _add_target_arguments(render)

    publish = sub.add_parser(
        "publish",
        help="Kommentar veröffentlichen (Dry-Run, sofern nicht --apply gesetzt ist)",
    )
    _add_target_arguments(publish)
    publish.add_argument(
        "--apply",
        action="store_true",
        help="Schreibzugriffe wirklich ausführen; nur in vertrauenswürdigem Job mit Token",
    )
    publish.add_argument(
        "--dry-run",
        action="store_true",
        help="Expliziter Dry-Run (Standard); keine Netzwerk- oder Tokenzugriffe",
    )
    publish.add_argument(
        "--token-env",
        default="ORDNUNG_COMMENT_TOKEN",
        help="Name der Umgebungsvariable mit dem API-Token (Standard: ORDNUNG_COMMENT_TOKEN)",
    )
    return parser


def _write_output(body: str, output: Optional[str]) -> None:
    if output is None or output == "-":
        sys.stdout.write(body)
        if not body.endswith("\n"):
            sys.stdout.write("\n")
        sys.stdout.flush()
        return
    try:
        with open(output, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(body)
    except OSError:
        raise UserError("Ausgabe konnte nicht geschrieben werden: %s" % output) from None


def _ensure_exit_code(args: argparse.Namespace, *, required: bool) -> None:
    code = args.check_exit_code
    if code is not None and code not in (0, 1, 2):
        raise UserError("--check-exit-code muss 0, 1 oder 2 sein")
    if code == 2:
        raise UserError(
            "ordnung check war unvollstaendig (Exit-Code 2); Bericht wird nicht "
            "veröffentlicht oder als erledigt markiert."
        )
    if required and code is None:
        raise UserError(
            "--check-exit-code ist bei publish --apply zwingend erforderlich (0 oder 1)"
        )


def _ensure_report_matches_exit_code(args: argparse.Namespace, findings: Sequence[Finding]) -> None:
    if args.check_exit_code == 1 and not findings:
        raise UserError(
            "--check-exit-code 1 passt nicht zu einem leeren Befundbericht; "
            "Bericht wird nicht veröffentlicht oder als erledigt markiert."
        )


def _run_render(args: argparse.Namespace) -> int:
    _ensure_exit_code(args, required=False)
    target = build_target(args)
    findings = read_report(args.report)
    _ensure_report_matches_exit_code(args, findings)
    body = render_comment(target, findings)
    _write_output(body, args.output)
    return 0


def _run_publish(args: argparse.Namespace, transport: Any = None) -> int:
    if args.apply and args.dry_run:
        raise UserError("--apply und --dry-run schliessen sich gegenseitig aus")
    _ensure_exit_code(args, required=bool(args.apply))
    target = build_target(args)
    findings = read_report(args.report)
    _ensure_report_matches_exit_code(args, findings)
    body = render_comment(target, findings)

    if not args.apply:
        # Dry-Run: kein Token lesen, keinen Transport erzeugen, kein Netzwerk.
        _write_output(body, args.output)
        print(
            "ordnung-comment: Dry-Run für %s %s#%d (Commit %s) – keine API-Aufrufe, "
            "kein Token gelesen. Mit --apply veröffentlichen."
            % (target.kind, target.repo, target.number, target.short_sha),
            file=sys.stderr,
        )
        return 0

    env_name = _validate_token_env(args.token_env)
    token: Optional[str] = None
    try:
        token = read_token(env_name)
        client_transport = transport if transport is not None else UrllibTransport()
        client = make_client(client_transport, target, token)
        result = publish(client, target, findings)
    except UserError as exc:
        if token is not None:
            raise UserError(redact(str(exc), token)) from None
        raise
    except ApiError as exc:
        raise UserError(redact(str(exc), token)) from None
    except Exception as exc:  # unerwartete Fehler ohne Stacktrace/Token ausgeben
        raise UserError(
            redact("Unerwarteter Fehler: %s: %s" % (type(exc).__name__, exc), token)
        ) from None

    if args.output:
        _write_output(body, args.output)
    messages = {
        "created": "Kommentar %s erstellt (%d offene Befunde).",
        "updated": "Kommentar %s aktualisiert (%d offene Befunde).",
        "resolved": "Kommentar %s auf erledigt gesetzt.",
        "unchanged": "Kommentar %s ist bereits aktuell; nichts geändert.",
        "noop": "Kein Ordnung-Kommentar vorhanden und keine Befunde; nichts zu tun.",
    }
    if result.action == "noop":
        line = messages["noop"]
    elif result.action == "resolved":
        line = messages["resolved"] % result.comment_id
    elif result.action == "unchanged":
        line = messages["unchanged"] % result.comment_id
    else:
        line = messages[result.action] % (result.comment_id, result.open_findings)
    if result.removed_duplicates:
        line += " %d doppelte Kommentare des Bots entfernt." % result.removed_duplicates
    print(line)
    return 0


def main(argv: Optional[Sequence[str]] = None, transport: Any = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "render":
            return _run_render(args)
        return _run_publish(args, transport=transport)
    except UserError as exc:
        print("ordnung-comment: %s" % exc, file=sys.stderr)
        return 2
    except OSError as exc:
        print(
            "ordnung-comment: Ein-/Ausgabefehler: %s" % exc.__class__.__name__,
            file=sys.stderr,
        )
        return 2


def cli() -> int:
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            try:
                reconfigure(encoding="utf-8")
            except Exception:
                pass
    return main()


if __name__ == "__main__":
    sys.exit(cli())
