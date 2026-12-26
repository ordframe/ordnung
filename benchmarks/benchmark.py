#!/usr/bin/env python3
"""Run the ordnung AI-review quality benchmark through the real CLI.

Offline (default): starts a loopback-only, scripted OpenAI-compatible server
and runs ``ordnung check --llm --config ... --format json --diff ...`` against
every synthetic defect/fix pair. No external network request is made.

Live (optional): sends the same fixtures to a user-supplied model endpoint
through ordnung, only after the explicit runtime approval flags described in
README.md.

Uses only the Python standard library (compatible with Python 3.9+).
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple
from urllib.parse import urlsplit

try:  # package import (tests) or direct script execution
    from . import mock_api, scoring
except ImportError:  # pragma: no cover - exercised by direct CLI use
    import mock_api  # type: ignore
    import scoring  # type: ignore


BENCH_DIR = Path(__file__).resolve().parent
REPO_DIR = BENCH_DIR.parent
DEFAULT_MANIFEST = BENCH_DIR / "cases.json"
DEFAULT_CONFIG = BENCH_DIR / "configs" / "benchmark.toml"
DEFAULT_GUIDE = BENCH_DIR / "configs" / "ORDNUNG.md"
REPORT_SCHEMA_VERSION = 1
OFFLINE_SCRIPTS = ("oracle", "noisy", "empty", "http-error", "malformed")
VERIFY_MODES = ("default", "on", "off")
LOCAL_HOSTS = ("localhost", "127.0.0.1", "::1")


class BenchmarkSetupError(Exception):
    """A precondition failed before any benchmark run could be scored."""


# ---------------------------------------------------------------------------
# Fixtures and manifest
# ---------------------------------------------------------------------------


def parse_added_lines(diff_text: str) -> Dict[str, Dict[int, str]]:
    """Return {path: {new_line_number: text}} for added lines in a unified diff."""
    files: Dict[str, Dict[int, str]] = {}
    current: Optional[str] = None
    new_line: Optional[int] = None
    in_hunk = False
    for raw in diff_text.splitlines():
        if raw.startswith("diff --git "):
            current = None
            in_hunk = False
            new_line = None
        elif raw.startswith("+++ b/"):
            current = raw[6:]
            files.setdefault(current, {})
        elif raw.startswith("+++ "):
            current = None
        elif raw.startswith("@@ ") and current is not None:
            match = re.match(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@", raw)
            if not match:
                raise ValueError("invalid hunk header: %r" % raw)
            new_line = int(match.group(1))
            in_hunk = True
        elif in_hunk and current is not None:
            if raw.startswith("+"):
                if new_line is None:
                    raise ValueError("added line without hunk position")
                files[current][new_line] = raw[1:]
                new_line += 1
            elif raw.startswith(" "):
                if new_line is None:
                    raise ValueError("context line without hunk position")
                new_line += 1
            elif raw.startswith("-") or raw.startswith("\\"):
                continue
            else:
                in_hunk = False
    return files


def _validate_case_defect(
    case_id: str,
    defect: Any,
    defect_added: Dict[str, Dict[int, str]],
    label: str,
    seen_anchors: set,
) -> None:
    if not isinstance(defect, dict):
        raise BenchmarkSetupError("%s: %s must be an object" % (case_id, label))
    summary = defect.get("summary")
    if not isinstance(summary, str) or not summary.strip():
        raise BenchmarkSetupError("%s: %s has no summary" % (case_id, label))
    locations = defect.get("locations")
    if not isinstance(locations, list) or not locations:
        raise BenchmarkSetupError(
            "%s: %s has no acceptable locations" % (case_id, label)
        )
    local_keys = set()
    for location in locations:
        if not isinstance(location, dict):
            raise BenchmarkSetupError(
                "%s: invalid %s location" % (case_id, label)
            )
        loc_path = location.get("path")
        loc_line = location.get("line")
        code = location.get("code")
        if (
            not isinstance(loc_path, str)
            or not loc_path
            or not isinstance(loc_line, int)
            or isinstance(loc_line, bool)
        ):
            raise BenchmarkSetupError(
                "%s: %s location needs path and integer line" % (case_id, label)
            )
        if loc_path not in defect_added or loc_line not in defect_added[loc_path]:
            raise BenchmarkSetupError(
                "%s: %s location %s:%s is not an added line in defect.diff"
                % (case_id, label, loc_path, loc_line)
            )
        if isinstance(code, str) and code not in defect_added[loc_path][loc_line]:
            raise BenchmarkSetupError(
                "%s: %s location %s:%s does not contain expected code %r"
                % (case_id, label, loc_path, loc_line, code)
            )
        key = (loc_path, loc_line)
        if key in seen_anchors and key not in local_keys:
            raise BenchmarkSetupError(
                "%s: %s anchor %s:%s overlaps an acceptable anchor of another defect"
                % (case_id, label, loc_path, loc_line)
            )
        local_keys.add(key)
    seen_anchors.update(local_keys)
    oracle = defect.get("oracle")
    if not isinstance(oracle, dict):
        raise BenchmarkSetupError("%s: %s has no oracle object" % (case_id, label))
    for field in ("severity", "rule", "message"):
        if not isinstance(oracle.get(field), str) or not oracle.get(field):
            raise BenchmarkSetupError(
                "%s: %s oracle missing %s" % (case_id, label, field)
            )
    if oracle["severity"] not in scoring.SEVERITIES:
        raise BenchmarkSetupError(
            "%s: %s oracle severity is invalid" % (case_id, label)
        )


def load_manifest(path: Path) -> Dict[str, Any]:
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise BenchmarkSetupError("cannot read manifest %s: %s" % (path, exc))
    except ValueError as exc:
        raise BenchmarkSetupError("manifest %s is not valid JSON: %s" % (path, exc))
    if not isinstance(manifest, dict):
        raise BenchmarkSetupError("manifest must be a JSON object")
    if manifest.get("schema_version") != 1:
        raise BenchmarkSetupError("unsupported manifest schema_version")
    cases = manifest.get("cases")
    if not isinstance(cases, list) or not cases:
        raise BenchmarkSetupError("manifest has no cases")
    if len(cases) < 10:
        raise BenchmarkSetupError(
            "manifest must contain at least 10 defect/fix pairs, found %d" % len(cases)
        )
    base = path.parent
    seen = set()
    for index, case in enumerate(cases):
        if not isinstance(case, dict):
            raise BenchmarkSetupError("case %d is not an object" % index)
        case_id = case.get("id")
        if not isinstance(case_id, str) or not case_id:
            raise BenchmarkSetupError("case %d has no id" % index)
        if case_id in seen:
            raise BenchmarkSetupError("duplicate case id %r" % case_id)
        seen.add(case_id)
        for field in ("title", "language", "category", "defect_diff", "fix_diff"):
            if not isinstance(case.get(field), str) or not case.get(field):
                raise BenchmarkSetupError("%s: missing string field %s" % (case_id, field))
        defect_path = base / case["defect_diff"]
        fix_path = base / case["fix_diff"]
        if not defect_path.is_file():
            raise BenchmarkSetupError("%s: missing %s" % (case_id, defect_path))
        if not fix_path.is_file():
            raise BenchmarkSetupError("%s: missing %s" % (case_id, fix_path))
        try:
            defect_text = defect_path.read_text(encoding="utf-8")
            fix_text = fix_path.read_text(encoding="utf-8")
            if defect_text == fix_text:
                raise BenchmarkSetupError("%s: defect and fix diffs are identical" % case_id)
            defect_added = parse_added_lines(defect_text)
            fix_added = parse_added_lines(fix_text)
        except (OSError, UnicodeDecodeError, ValueError) as exc:
            raise BenchmarkSetupError("%s: cannot parse fixture diffs: %s" % (case_id, exc))
        if not any(defect_added.values()):
            raise BenchmarkSetupError("%s: defect diff has no added lines" % case_id)
        if not any(fix_added.values()):
            raise BenchmarkSetupError("%s: fix diff has no added lines" % case_id)
        defect = case.get("defect")
        if not isinstance(defect, dict):
            raise BenchmarkSetupError("%s: missing defect object" % case_id)
        seen_anchors: set = set()
        _validate_case_defect(case_id, defect, defect_added, "defect", seen_anchors)
        additional = case.get("additional_defects", [])
        if additional is None:
            additional = []
        if not isinstance(additional, list):
            raise BenchmarkSetupError(
                "%s: additional_defects must be a list of defect objects" % case_id
            )
        for add_index, add_defect in enumerate(additional):
            _validate_case_defect(
                case_id,
                add_defect,
                defect_added,
                "additional_defects[%d]" % add_index,
                seen_anchors,
            )
        if case.get("negative_expectation") != "no_llm_findings":
            raise BenchmarkSetupError(
                "%s: negative_expectation must be 'no_llm_findings'" % case_id
            )
    return manifest


def select_cases(manifest: Dict[str, Any], requested: Sequence[str]) -> List[Dict[str, Any]]:
    cases = manifest["cases"]
    if not requested:
        return list(cases)
    known = {case["id"] for case in cases}
    unknown = [case_id for case_id in requested if case_id not in known]
    if unknown:
        raise BenchmarkSetupError("unknown case id(s): %s" % ", ".join(unknown))
    wanted = set(requested)
    return [case for case in cases if case["id"] in wanted]


def _acceptable_set(case: Dict[str, Any]) -> set:
    return {
        (str(p), int(n)) for p, n in scoring.all_acceptable_locations(case)
    }


def oracle_finding(case: Dict[str, Any], defect_index: int = 0) -> Dict[str, Any]:
    defects = scoring.case_defects(case)
    if defect_index < 0 or defect_index >= len(defects):
        raise BenchmarkSetupError(
            "case %s has no expected defect at index %d"
            % (case.get("id", "?"), defect_index)
        )
    defect = defects[defect_index]
    location = defect["locations"][0]
    oracle = defect["oracle"]
    return {
        "path": location["path"],
        "line": int(location["line"]),
        "severity": oracle["severity"],
        "rule": oracle["rule"],
        "message": oracle["message"],
        "suggestion": oracle.get("suggestion"),
    }


def oracle_findings(case: Dict[str, Any]) -> List[Dict[str, Any]]:
    """One scripted oracle finding per expected defect (primary anchor)."""
    return [
        oracle_finding(case, index)
        for index in range(len(scoring.case_defects(case)))
    ]


def noise_finding(diff_text: str, avoid_locations: Iterable[Tuple[str, int]]) -> Dict[str, Any]:
    """Pick a valid but unrelated added line for the scripted noisy model."""
    avoid = set(avoid_locations)
    added = parse_added_lines(diff_text)
    for path, lines in added.items():
        for line in sorted(lines):
            if (path, line) not in avoid:
                return {
                    "path": path,
                    "line": line,
                    "severity": "info",
                    "rule": "benchmark-noise",
                    "message": "Style preference: consider renaming this identifier.",
                    "suggestion": None,
                }
    raise BenchmarkSetupError("no added line available for the scripted noise finding")


def build_scripted_scenario(
    case: Dict[str, Any], variant: str, script: str, fixtures_dir: Path
) -> Dict[str, Any]:
    """Create the loopback model script for one case run.

    oracle:    defect run returns one expected finding per expected defect
               (primary anchor each); fix run returns none.
    noisy:     stage one adds one unrelated candidate to every run. Stage two
               confirms only candidates at acceptable defect anchors of any
               expected defect, so the verifier removes the noise when
               verification is enabled.
    empty:     the scripted model never reports anything (recall probe).
    http-error: endpoint returns HTTP 503 (operational-error probe).
    malformed: review stage returns non-JSON content (operational-error probe).
    """
    scenario: Dict[str, Any] = {
        "review_findings": [],
        "confirm_locations": [],
        "http_status": None,
        "malformed_stage": None,
    }
    if script == "http-error":
        scenario["http_status"] = 503
        return scenario
    if script == "malformed":
        scenario["malformed_stage"] = "review"
        if variant == "defect":
            scenario["review_findings"] = oracle_findings(case)
        return scenario
    if script == "empty":
        return scenario

    if script == "oracle":
        if variant == "defect":
            scenario["review_findings"] = oracle_findings(case)
    elif script == "noisy":
        # Only the noisy script needs an unrelated added line. An oracle-only
        # case may legitimately have every added line as an expected anchor.
        reference_avoid = _acceptable_set(case) if variant == "defect" else set()
        diff_path = fixtures_dir / (
            case["defect_diff"] if variant == "defect" else case["fix_diff"]
        )
        diff_text = diff_path.read_text(encoding="utf-8")
        noise = noise_finding(diff_text, reference_avoid)
        if variant == "defect":
            scenario["review_findings"] = oracle_findings(case) + [noise]
        else:
            scenario["review_findings"] = [noise]
    else:  # pragma: no cover - argparse restricts choices
        raise BenchmarkSetupError("unknown offline script %r" % script)

    if variant == "defect":
        scenario["confirm_locations"] = [
            [path, line] for path, line in scoring.all_acceptable_locations(case)
        ]
    return scenario


# ---------------------------------------------------------------------------
# Binary, config and verification probing
# ---------------------------------------------------------------------------


def resolve_binary(explicit: Optional[str]) -> Path:
    candidates: List[Path] = []
    if explicit:
        candidates = [Path(explicit).expanduser()]
    elif os.environ.get("ORDNUNG_BIN"):
        candidates = [Path(os.environ["ORDNUNG_BIN"]).expanduser()]
    else:
        found = shutil.which("ordnung")
        if found:
            candidates.append(Path(found))
        candidates.extend(
            [
                REPO_DIR / "target" / "release" / "ordnung",
                REPO_DIR / "target" / "debug" / "ordnung",
            ]
        )
    for candidate in candidates:
        if candidate.is_file() and os.access(str(candidate), os.X_OK):
            return candidate.resolve()
    searched = ", ".join(str(c) for c in candidates) or "(nothing on PATH)"
    raise BenchmarkSetupError(
        "no executable ordnung binary found (searched: %s); install it on PATH or pass --ordnung PATH"
        % searched
    )


def inspect_binary(binary: Path) -> Dict[str, Any]:
    try:
        version_proc = subprocess.run(
            [str(binary), "--version"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=15,
        )
        rules_proc = subprocess.run(
            [str(binary), "rules"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise BenchmarkSetupError("cannot execute %s: %s" % (binary, exc))
    if version_proc.returncode != 0:
        raise BenchmarkSetupError(
            "%s --version failed with exit code %s: %s"
            % (binary, version_proc.returncode, version_proc.stderr.strip())
        )
    if rules_proc.returncode != 0:
        raise BenchmarkSetupError(
            "%s rules failed with exit code %s: %s"
            % (binary, rules_proc.returncode, rules_proc.stderr.strip())
        )
    version = (version_proc.stdout or "").strip().splitlines()
    rules = [line.strip() for line in (rules_proc.stdout or "").splitlines() if line.strip()]
    if not rules:
        raise BenchmarkSetupError("ordnung rules returned no static rule IDs")
    return {"version": version[0] if version else "unknown", "rules": rules}


def _toml_value(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    return json.dumps(str(value), ensure_ascii=False)


def compose_runtime_config(
    base_text: str,
    known_rules: Sequence[str],
    llm_overrides: Dict[str, Any],
    verify_mode: str,
) -> str:
    """Render a temporary policy from the checked-in benchmark config.

    - all rules reported by ``ordnung rules`` are disabled in [rules]
    - [llm] values are replaced with the runtime endpoint/model/auth settings
    - verify is omitted for "default" (binary default), or set true/false
    - context_bytes is rejected and never emitted: this benchmark uses --diff
    """
    if re.search(r"(?m)^\s*context_bytes\s*=", base_text):
        raise BenchmarkSetupError(
            "benchmark config must not set context_bytes: it is Git-review-only and this benchmark uses --diff"
        )
    if verify_mode not in VERIFY_MODES:
        raise BenchmarkSetupError("invalid verify mode %r" % verify_mode)
    lines = base_text.splitlines()
    try:
        llm_index = next(i for i, line in enumerate(lines) if line.strip() == "[llm]")
    except StopIteration:
        raise BenchmarkSetupError("benchmark config has no [llm] table")

    # Verify that [rules] is the active table immediately before [llm].
    last_table = None
    configured_off = set()
    for line in lines[:llm_index]:
        stripped = line.strip()
        table = re.match(r"^\[([^\[\]]+)\]$", stripped)
        if table:
            last_table = table.group(1).strip()
        rule_match = re.match(r'^\s*"([^"]+)"\s*=\s*"off"\s*(?:#.*)?$', line)
        if last_table == "rules" and rule_match:
            configured_off.add(rule_match.group(1))
    if last_table != "rules":
        raise BenchmarkSetupError("benchmark config must place [rules] directly before [llm]")

    missing_rules = [rule for rule in known_rules if rule not in configured_off]
    for rule in missing_rules:
        lines.insert(llm_index, '"%s" = "off"' % rule)
        llm_index += 1

    overrides = dict(llm_overrides)
    # Numeric/boolean overrides may be added from CLI flags.
    for key, value in list(overrides.items()):
        if value is None:
            del overrides[key]

    verify_replace = None
    if verify_mode == "on":
        verify_replace = True
    elif verify_mode == "off":
        verify_replace = False

    key_order = [
        "base_url",
        "model",
        "api_key_env",
        "max_input_bytes",
        "max_output_tokens",
        "timeout_seconds",
        "reasoning",
        "require_complete",
    ]
    ordered_keys = [key for key in key_order if key in overrides]
    ordered_keys.extend(sorted(key for key in overrides if key not in key_order))
    emitted = {key: False for key in overrides}

    out: List[str] = list(lines[: llm_index + 1])
    in_llm = True
    verify_seen = False
    verify_emitted = False
    for line in lines[llm_index + 1 :]:
        stripped = line.strip()
        if re.match(r"^\[[^\[\]]+\]$", stripped):
            in_llm = False
        if not in_llm:
            out.append(line)
            continue
        match = re.match(r"^(\s*)([A-Za-z0-9_-]+)\s*=", line)
        if not match or stripped.startswith("#"):
            out.append(line)
            continue
        key = match.group(2)
        if key == "context_bytes":
            raise BenchmarkSetupError("context_bytes must not appear in the benchmark config")
        if key == "verify":
            if verify_seen:
                continue
            verify_seen = True
            if verify_replace is not None:
                out.append("verify = %s" % _toml_value(verify_replace))
                verify_emitted = True
            # default mode omits verify so the binary's own default applies.
            continue
        if key in overrides:
            if not emitted[key]:
                out.append("%s = %s" % (key, _toml_value(overrides[key])))
                emitted[key] = True
            continue
        out.append(line)

    # Append overrides that were not present in the template, still inside [llm].
    extra_lines: List[str] = []
    for key in ordered_keys:
        if not emitted[key]:
            extra_lines.append("%s = %s" % (key, _toml_value(overrides[key])))
            emitted[key] = True
    if verify_replace is not None and not verify_emitted:
        extra_lines.append("verify = %s" % _toml_value(verify_replace))
    if extra_lines:
        # [llm] is expected to be the last table in the checked-in config. If
        # another table existed after it, insert before that table instead.
        next_table = next(
            (i for i, line in enumerate(out) if i > llm_index and line.strip().startswith("[")),
            None,
        )
        if next_table is None:
            while out and not out[-1].strip():
                out.pop()
            out.extend(extra_lines)
            out.append("")
        else:
            for offset, extra in enumerate(extra_lines):
                out.insert(next_table + offset, extra)

    rendered = "\n".join(out).rstrip() + "\n"
    if re.search(r"(?m)^\s*context_bytes\s*=", rendered):
        raise BenchmarkSetupError("context_bytes must not appear in rendered benchmark config")
    if len(re.findall(r"(?m)^\s*verify\s*=", rendered)) > 1:
        raise BenchmarkSetupError("rendered benchmark config contains duplicate verify keys")
    return rendered


def probe_verify_support(
    binary: Path,
    base_text: str,
    known_rules: Sequence[str],
    guide_path: Path,
    verify_mode: str,
) -> Tuple[bool, str]:
    """Check whether the binary accepts the requested [llm] verify setting.

    The probe diff only touches an unsupported file type, so ordnung loads the
    config but makes no model request.
    """
    with tempfile.TemporaryDirectory(prefix="ordnung-benchmark-probe-") as temp:
        temp_dir = Path(temp)
        config_text = compose_runtime_config(
            base_text,
            known_rules,
            {
                "base_url": "http://127.0.0.1:9/v1",
                "model": "verify-probe",
                "api_key_env": "",
            },
            verify_mode,
        )
        (temp_dir / "config.toml").write_text(config_text, encoding="utf-8")
        shutil.copyfile(guide_path, temp_dir / "ORDNUNG.md")
        (temp_dir / "probe.diff").write_text(
            "diff --git a/probe.txt b/probe.txt\n"
            "new file mode 100644\n"
            "--- /dev/null\n"
            "+++ b/probe.txt\n"
            "@@ -0,0 +1 @@\n"
            "+probe\n",
            encoding="utf-8",
        )
        command = [
            str(binary),
            "check",
            "--llm",
            "--config",
            str(temp_dir / "config.toml"),
            "--format",
            "json",
            "--diff",
            str(temp_dir / "probe.diff"),
        ]
        try:
            proc = subprocess.run(
                command,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=20,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            return False, str(exc)
        supported = proc.returncode == 0 and proc.stdout.strip() == "[]"
        return supported, (proc.stderr or "").strip()


# ---------------------------------------------------------------------------
# Live-mode validation and explicit approval
# ---------------------------------------------------------------------------


def _is_loopback_url(parsed: Any) -> bool:
    host = (parsed.hostname or "").lower().rstrip(".")
    return host in LOCAL_HOSTS


def validate_live_options(args: argparse.Namespace) -> Dict[str, Any]:
    """Validate explicit live-run approval and endpoint settings.

    This runs before any server or subprocess starts. It never prints or stores
    the API key value.
    """
    if not args.live:
        if args.approve_external_api:
            raise BenchmarkSetupError("--approve-external-api is only valid together with --live")
        for flag, value in (
            ("--base-url", args.base_url),
            ("--model", args.model),
            ("--api-key-env", args.api_key_env),
            ("--max-input-bytes", args.max_input_bytes),
            ("--max-output-tokens", args.max_output_tokens),
            ("--timeout-seconds", args.timeout_seconds),
        ):
            if value is not None:
                raise BenchmarkSetupError("%s is only valid together with --live" % flag)
        return {}
    if not args.approve_external_api:
        raise BenchmarkSetupError(
            "live mode is disabled without explicit runtime approval: pass --live --approve-external-api"
        )
    if args.script != "oracle":
        raise BenchmarkSetupError("--script is only valid in offline mode")
    base_url = (args.base_url or "").strip()
    model = (args.model or "").strip()
    if not base_url:
        raise BenchmarkSetupError("--live requires --base-url")
    if not model:
        raise BenchmarkSetupError("--live requires --model")
    parsed = urlsplit(base_url)
    scheme = (parsed.scheme or "").lower()
    if scheme == "https":
        pass
    elif scheme == "http" and _is_loopback_url(parsed):
        pass
    else:
        raise BenchmarkSetupError(
            "--base-url must use https:// (plain http is accepted only for localhost/loopback)"
        )
    if parsed.username is not None or parsed.password is not None:
        raise BenchmarkSetupError("--base-url must not contain embedded credentials")
    if parsed.query or parsed.fragment or base_url.endswith(("?", "#")):
        raise BenchmarkSetupError("--base-url must not contain a query string or fragment")
    api_key_env = "ORDNUNG_API_KEY" if args.api_key_env is None else args.api_key_env
    if not api_key_env and not _is_loopback_url(parsed):
        raise BenchmarkSetupError(
            "remote --base-url requires --api-key-env naming an environment variable"
        )
    if api_key_env:
        if not os.environ.get(api_key_env, "").strip():
            raise BenchmarkSetupError(
                "environment variable %r named by --api-key-env is not set or empty"
                % api_key_env
            )
    for flag, value in (
        ("--max-input-bytes", args.max_input_bytes),
        ("--max-output-tokens", args.max_output_tokens),
        ("--timeout-seconds", args.timeout_seconds),
    ):
        if value is not None and value <= 0:
            raise BenchmarkSetupError("%s must be greater than 0" % flag)
    return {
        "base_url": base_url,
        "model": model,
        "api_key_env": api_key_env,
        "loopback": _is_loopback_url(parsed),
    }


def request_live_approval(live: Dict[str, Any], case_count: int) -> None:
    """Second, interactive confirmation when a human is at the terminal."""
    run_count = case_count * 2
    print(
        "Live API approval: ordnung will send %d synthetic fixture runs (up to 2 requests each) "
        "to %s with model %s. The API key is read by ordnung from the named environment variable."
        % (run_count, live["base_url"], live["model"]),
        file=sys.stderr,
    )
    if sys.stdin.isatty():
        try:
            answer = input("Type APPROVE to allow these external requests: ")
        except EOFError:
            answer = ""
        if answer.strip() != "APPROVE":
            raise BenchmarkSetupError("live run was not approved interactively")


# ---------------------------------------------------------------------------
# CLI execution and scoring
# ---------------------------------------------------------------------------


def _excerpt(text: str, limit: int = 2000) -> str:
    text = text or ""
    if len(text) <= limit:
        return text
    return text[:limit] + "... [truncated]"


def _requests_summary(requests: Optional[List[Dict[str, Any]]]) -> Optional[List[str]]:
    if requests is None:
        return None
    return [str(item.get("stage")) for item in requests]


def execute_run(
    binary: Path,
    diff_path: Path,
    config_path: Path,
    timeout_seconds: float,
    server: Optional[mock_api.ScriptedModelServer],
    case_id: str,
    variant: str,
    diff_label: str,
) -> Dict[str, Any]:
    """Run one real ordnung CLI invocation and classify its result.

    The returned dict is a run record. ``valid`` is true only for exit 0/1,
    valid JSON findings, exit-code consistency and zero static/repro findings.
    Operational errors are preserved as errors and never converted to an empty
    finding list or a clean fix.
    """
    command = [
        str(binary),
        "check",
        "--llm",
        "--config",
        str(config_path),
        "--format",
        "json",
        "--fail-on",
        "info",
        "--diff",
        str(diff_path),
    ]
    run: Dict[str, Any] = {
        "case_id": case_id,
        "variant": variant,
        "diff": diff_label,
        "command": command,
        "exit_code": None,
        "valid": False,
        "error_kind": None,
        "error": None,
        "runtime_ms": None,
        "findings": [],
        "source_counts": {"static": 0, "llm": 0, "repro": 0},
        "stderr": "",
        "http_requests": None,
        "stage_sequence": None,
    }
    start = time.perf_counter()
    proc: Optional[subprocess.CompletedProcess] = None
    failure: Optional[Tuple[str, str]] = None
    try:
        proc = subprocess.run(
            command,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout_seconds,
        )
    except subprocess.TimeoutExpired as exc:
        failure = (
            "operational_error",
            "ordnung timed out after %.1f seconds" % timeout_seconds,
        )
        stdout = exc.stdout.decode("utf-8", "replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        stderr = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
        proc = None
    except OSError as exc:
        failure = ("operational_error", "could not execute ordnung: %s" % exc)
        stdout = ""
        stderr = ""
        proc = None
    else:
        stdout = proc.stdout or ""
        stderr = proc.stderr or ""
    elapsed = time.perf_counter() - start
    run["runtime_ms"] = round(elapsed * 1000.0, 3)
    run["stderr"] = _excerpt(stderr.strip(), 4000)

    if server is not None:
        requests = server.snapshot_requests()
        run["http_requests"] = requests
        run["stage_sequence"] = _requests_summary(requests)

    if failure is not None:
        run["error_kind"], run["error"] = failure
        run["stdout_excerpt"] = _excerpt(stdout)
        return run

    assert proc is not None
    run["exit_code"] = proc.returncode

    # An exit code other than 0/1 is an operational failure by the CLI
    # contract. Record it as such before trying to interpret stdout.
    if proc.returncode not in (0, 1):
        run["error_kind"] = "operational_error"
        detail = (stderr.strip() or "no stderr").replace("\n", " | ")
        run["error"] = "ordnung exited with code %s (operational error); stderr: %s" % (
            proc.returncode,
            _excerpt(detail, 1000),
        )
        run["stdout_excerpt"] = _excerpt(stdout)
        try:
            partial = scoring.validate_findings(json.loads(stdout))
        except (ValueError, TypeError):
            partial = []
        if partial:
            run["findings"] = partial
            groups = scoring.split_by_source(partial)
            run["source_counts"] = {
                source: len(groups[source]) for source in scoring.SOURCES
            }
        return run

    try:
        parsed_payload = json.loads(stdout)
    except ValueError as exc:
        run["error_kind"] = "protocol_error"
        run["error"] = "stdout is not valid JSON (exit code %s): %s" % (proc.returncode, exc)
        run["stdout_excerpt"] = _excerpt(stdout)
        return run
    try:
        findings = scoring.validate_findings(parsed_payload)
    except ValueError as exc:
        run["error_kind"] = "protocol_error"
        run["error"] = "invalid finding schema (exit code %s): %s" % (proc.returncode, exc)
        run["stdout_excerpt"] = _excerpt(stdout)
        return run

    run["findings"] = findings
    groups = scoring.split_by_source(findings)
    run["source_counts"] = {source: len(groups[source]) for source in scoring.SOURCES}

    expected_exit = 1 if findings else 0
    if proc.returncode != expected_exit:
        run["error_kind"] = "protocol_error"
        run["error"] = (
            "exit code %s is inconsistent with %d finding(s) under --fail-on info (expected %s)"
            % (proc.returncode, len(findings), expected_exit)
        )
        run["stdout_excerpt"] = _excerpt(stdout)
        return run

    if groups["static"] or groups["repro"]:
        run["error_kind"] = "policy_violation"
        run["error"] = (
            "unexpected non-AI findings: %d static, %d repro; benchmark config must disable static rules"
            % (len(groups["static"]), len(groups["repro"]))
        )
        run["stdout_excerpt"] = _excerpt(stdout)
        return run

    run["valid"] = True
    return run


def _empty_source_counts() -> Dict[str, int]:
    return {"static": 0, "llm": 0, "repro": 0}


def _missing_run(case_id: str, variant: str, diff_label: str) -> Dict[str, Any]:
    return {
        "case_id": case_id,
        "variant": variant,
        "diff": diff_label,
        "command": [],
        "exit_code": None,
        "valid": False,
        "error_kind": "operational_error",
        "error": "run was not executed",
        "runtime_ms": None,
        "findings": [],
        "source_counts": _empty_source_counts(),
        "stderr": "",
        "http_requests": None,
        "stage_sequence": None,
    }


def _public_finding(finding: Dict[str, Any]) -> Dict[str, Any]:
    return {
        "path": finding["path"],
        "line": finding["line"],
        "rule": finding["rule"],
        "severity": finding["severity"],
        "source": finding["source"],
        "message": finding["message"],
    }


def _public_locations_for_defect(defect: Dict[str, Any]) -> List[Dict[str, Any]]:
    return [
        {"path": item["path"], "line": item["line"], "code": item.get("code", "")}
        for item in defect["locations"]
    ]


def _public_locations(case: Dict[str, Any]) -> List[Dict[str, Any]]:
    return _public_locations_for_defect(case["defect"])


def _public_defect_descriptor(index: int, defect: Dict[str, Any]) -> Dict[str, Any]:
    oracle = defect["oracle"]
    primary = defect["locations"][0]
    return {
        "index": index,
        "summary": defect.get("summary", ""),
        "locations": _public_locations_for_defect(defect),
        "primary_anchor": {
            "path": primary["path"],
            "line": int(primary["line"]),
        },
        "oracle": {
            "severity": oracle.get("severity"),
            "rule": oracle.get("rule"),
            "message": oracle.get("message"),
            "suggestion": oracle.get("suggestion"),
        },
    }


def build_report(
    *,
    args: argparse.Namespace,
    manifest: Dict[str, Any],
    cases: Sequence[Dict[str, Any]],
    fixtures_dir: Path,
    binary: Path,
    binary_info: Dict[str, Any],
    config_path: Path,
    runtime_config_path: Path,
    verify_mode: str,
    verify_supported: Optional[bool],
    live: Dict[str, Any],
    server: Optional[mock_api.ScriptedModelServer],
    run_timeout: float,
    started_at: str,
    benchmark_started: float,
    runtime_config_text: str,
) -> Dict[str, Any]:
    runtime_dir = runtime_config_path.parent
    case_reports: List[Dict[str, Any]] = []
    run_reports: List[Dict[str, Any]] = []

    for case in cases:
        case_id = case["id"]
        runs: Dict[str, Dict[str, Any]] = {}
        for variant in ("defect", "fix"):
            diff_rel = case["defect_diff"] if variant == "defect" else case["fix_diff"]
            diff_path = fixtures_dir / diff_rel
            if server is not None:
                scenario = build_scripted_scenario(case, variant, args.script, fixtures_dir)
                server.set_scenario(scenario)
            run = execute_run(
                binary=binary,
                diff_path=diff_path,
                config_path=runtime_config_path,
                timeout_seconds=run_timeout,
                server=server,
                case_id=case_id,
                variant=variant,
                diff_label=diff_rel,
            )
            runs[variant] = run
            run_reports.append(run)

        defect_run = runs["defect"]
        fix_run = runs["fix"]
        outcome = scoring.score_case(
            case,
            defect_run["findings"] if defect_run["valid"] else [],
            fix_run["findings"] if fix_run["valid"] else [],
            defect_run_valid=bool(defect_run["valid"]),
            fix_run_valid=bool(fix_run["valid"]),
        )
        manual_review = (
            list(outcome["matched_details"])
            + list(outcome["missed_defect_details"])
            + list(outcome["spurious_llm_details"])
            + list(outcome["fix_false_alarm_details"])
        )
        defects = scoring.case_defects(case)
        case_reports.append(
            {
                "id": case_id,
                "title": case["title"],
                "language": case["language"],
                "category": case["category"],
                "tags": case.get("tags", []),
                "multi_file": bool(case.get("multi_file")),
                "defect_count": len(defects),
                "multi_defect": len(defects) > 1,
                "defect_summary": case["defect"]["summary"],
                "fix_summary": case.get("fix_summary", ""),
                "expected_locations": _public_locations(case),
                "primary_expected_anchor": {
                    "path": case["defect"]["locations"][0]["path"],
                    "line": int(case["defect"]["locations"][0]["line"]),
                },
                "defects": [
                    _public_defect_descriptor(index, defect)
                    for index, defect in enumerate(defects)
                ],
                "runs": runs,
                "outcome": {
                    "expected_defects": outcome["expected_defects"],
                    "matched_count": outcome["matched_count"],
                    "missed_count": outcome["missed_count"],
                    "matched_findings": [
                        _public_finding(item) for item in outcome["matched_findings"]
                    ],
                    "matched_anchor": outcome["matched_anchor"],
                    "matched_anchors": outcome["matched_anchors"],
                    "matched_defect_indices": outcome["matched_defect_indices"],
                    "missed_defect_indices": outcome["missed_defect_indices"],
                    "defects": [
                        {
                            "index": item["index"],
                            "summary": item["summary"],
                            "locations": item["locations"],
                            "oracle": item["oracle"],
                            "matched": item["matched"],
                            "matched_finding": (
                                _public_finding(item["matched_finding"])
                                if item["matched_finding"] is not None
                                else None
                            ),
                            "matched_anchor": item["matched_anchor"],
                        }
                        for item in outcome["defects"]
                    ],
                    "missed_defects": outcome["missed_defects"],
                    "matched_details": outcome["matched_details"],
                    "missed_defect_details": outcome["missed_defect_details"],
                    "spurious_llm_count": outcome["spurious_llm_count"],
                    "spurious_llm_findings": [
                        _public_finding(item) for item in outcome["spurious_llm_findings"]
                    ],
                    "spurious_llm_details": outcome["spurious_llm_details"],
                    "false_alarms": outcome["false_alarms"],
                    "fix_llm_findings": [
                        _public_finding(item) for item in outcome["fix_llm_findings"]
                    ],
                    "fix_false_alarm_details": outcome["fix_false_alarm_details"],
                    "defect_caught": outcome["defect_caught"],
                    "fix_clean": outcome["fix_clean"],
                    "resolved": outcome["resolved"],
                    "defect_run_valid": outcome["defect_run_valid"],
                    "fix_run_valid": outcome["fix_run_valid"],
                    "match_basis": "path_line_localization_only",
                    "semantic_agreement_checked": False,
                },
                "manual_review": manual_review,
            }
        )

    metrics_base = scoring.aggregate_metrics(case_reports, run_reports)

    # Overall status: operational/protocol/policy failures always win.
    if metrics_base["operational_errors"] > 0:
        status = "operational_error"
    elif metrics_base["protocol_errors"] > 0:
        status = "protocol_error"
    elif metrics_base["policy_violations"] > 0:
        status = "policy_violation"
    else:
        status = "complete"
    complete = status == "complete"
    metrics: Dict[str, Any] = {
        "valid": complete,
        "complete": complete,
    }
    metrics.update(metrics_base)

    errors = []
    for run in run_reports:
        if run.get("error_kind"):
            errors.append(
                {
                    "case_id": run["case_id"],
                    "variant": run["variant"],
                    "error_kind": run["error_kind"],
                    "exit_code": run.get("exit_code"),
                    "message": run.get("error"),
                }
            )

    # Verification observability. Offline requests are logged by the loopback
    # mock; live mode has no transport log and reports counts as null.
    if server is not None:
        all_requests = [
            request
            for run in run_reports
            for request in (run.get("http_requests") or [])
        ]
        review_requests = sum(1 for r in all_requests if r.get("stage") == "review")
        verify_requests = sum(1 for r in all_requests if r.get("stage") == "verify")
        runs_with_verify = sum(
            1
            for run in run_reports
            if "verify" in (run.get("stage_sequence") or [])
        )
        sequence_counts = Counter(
            ",".join(run.get("stage_sequence") or []) or "(no request)"
            for run in run_reports
        )
        verification = {
            "requested_mode": verify_mode,
            "config_verify_setting": (
                True if verify_mode == "on" else False if verify_mode == "off" else None
            ),
            "binary_supports_verify_setting": verify_supported,
            "stage_observability": "loopback_mock",
            "review_requests": review_requests,
            "verify_requests": verify_requests,
            "runs_with_verify_stage": runs_with_verify,
            "stage_sequence_counts": dict(sorted(sequence_counts.items())),
            "note": (
                "Counts come from requests received by the loopback mock. "
                "With verification enabled, a run normally sends a second request only when stage one returned candidates."
            ),
        }
    else:
        verification = {
            "requested_mode": verify_mode,
            "config_verify_setting": (
                True if verify_mode == "on" else False if verify_mode == "off" else None
            ),
            "binary_supports_verify_setting": verify_supported,
            "stage_observability": "unavailable_in_live_mode",
            "review_requests": None,
            "verify_requests": None,
            "runs_with_verify_stage": None,
            "stage_sequence_counts": None,
            "note": (
                "The CLI JSON report does not expose model request counts; stage counts are not inferred in live mode."
            ),
        }

    runtime = scoring.summarize_runtime(run_reports)
    runtime["benchmark_elapsed_seconds"] = round(time.perf_counter() - benchmark_started, 6)
    runtime["measurement"] = (
        "Wall clock around each ordnung subprocess, including process startup and all model requests. "
        "Report generation and mock-server startup are excluded from per-run timings."
    )

    source_separation = {
        "ai_metric_sources": ["llm"],
        "non_ai_sources": ["static", "repro"],
        "static_rules_disabled": list(binary_info["rules"]),
        "static_findings_seen": metrics["static_findings_seen"],
        "repro_findings_seen": metrics["repro_findings_seen"],
        "llm_findings_seen": metrics["llm_findings_seen"],
        "llm_findings_scored": metrics["llm_findings_scored"],
        "unexpected_non_ai_findings": metrics["static_findings_seen"]
        + metrics["repro_findings_seen"],
        "policy": (
            "Only findings with source == 'llm' enter recall, precision and false-alarm counts. "
            "All static rules reported by `ordnung rules` are set to 'off' in the rendered config and no custom rules are defined. "
            "Any static/repro finding invalidates the run and the report instead of being scored as an AI success."
        ),
    }

    if server is not None:
        mode_section = {
            "kind": "offline",
            "model_quality_measured": False,
            "offline_script": args.script,
            "transport": "loopback scripted OpenAI-compatible mock (127.0.0.1 only)",
            "interpretation": (
                "Offline results exercise the real ordnung CLI, config, JSON report and scoring harness with a deterministic scripted model. "
                "They are not evidence of the semantic review quality of a language model; use --live for that."
            ),
        }
    else:
        mode_section = {
            "kind": "live",
            "model_quality_measured": True,
            "offline_script": None,
            "transport": "ordnung -> user-supplied OpenAI-compatible endpoint (explicit runtime approval)",
            "interpretation": (
                "Live results measure the configured model and endpoint on the synthetic fixtures at run time. "
                "Stage-level request counts are not observable from the CLI JSON report."
            ),
        }

    llm_public: Dict[str, Any] = {
        "base_url": live["base_url"] if live else (server.base_url if server else ""),
        "model": live["model"] if live else "scripted-offline-%s" % args.script,
        "api_key_env": live["api_key_env"] if live else "",
        "context_bytes_configured": False,
        "verify_mode": verify_mode,
    }
    # Adapter settings describe the requested CLI variants, not a guarantee
    # about the provider's internal reasoning budget.
    if live and live["loopback"] and getattr(args, "opencode_efforts", None):
        llm_public["opencode_variants"] = {
            stage: live["model"] + ("" if effort == "default" else "#" + effort)
            for stage, effort in zip(("review", "verify"), args.opencode_efforts)
        }
    # Pull non-secret numeric limits out of the rendered config for auditability.
    for key in (
        "max_input_bytes",
        "max_output_tokens",
        "timeout_seconds",
        "reasoning",
        "require_complete",
    ):
        match = re.search(r"(?m)^\s*%s\s*=\s*(.+?)\s*$" % re.escape(key), runtime_config_text)
        if match:
            raw = match.group(1)
            if raw in ("true", "false"):
                llm_public[key] = raw == "true"
            elif re.match(r"^\d+$", raw):
                llm_public[key] = int(raw)

    gate_failures: List[str] = []
    gate_enabled = any(
        value is not None
        for value in (
            args.min_recall,
            args.min_precision,
            args.max_false_alarms,
        )
    )
    if gate_enabled:
        if not complete:
            gate_failures.append("benchmark is incomplete (%s); thresholds are not satisfied" % status)
        if args.min_recall is not None:
            if metrics["recall"] is None or metrics["recall"] < args.min_recall:
                gate_failures.append(
                    "recall %s is below required %.4f"
                    % (_fmt_rate(metrics["recall"]), args.min_recall)
                )
        if args.min_precision is not None:
            if metrics["precision"] is None or metrics["precision"] < args.min_precision:
                gate_failures.append(
                    "precision %s is below required %.4f"
                    % (_fmt_rate(metrics["precision"]), args.min_precision)
                )
        if args.max_false_alarms is not None and metrics["false_alarms_on_fixes"] > args.max_false_alarms:
            gate_failures.append(
                "false alarms on fixes %d exceed allowed %d"
                % (metrics["false_alarms_on_fixes"], args.max_false_alarms)
            )
    if not complete:
        exit_code = 2
    elif gate_enabled and gate_failures:
        exit_code = 1
    else:
        exit_code = 0

    report: Dict[str, Any] = {
        "schema_version": REPORT_SCHEMA_VERSION,
        "benchmark": manifest.get("name", "ordnung-ai-review-quality"),
        "generated_at": started_at,
        "status": status,
        "exit_code": exit_code,
        "mode": mode_section,
        "ordnung": {
            "binary": str(binary),
            "version": binary_info["version"],
            "static_rules_disabled": list(binary_info["rules"]),
        },
        "config": {
            "template": str(config_path),
            "template_relative": (
                os.path.relpath(config_path, REPO_DIR)
                if str(config_path).startswith(str(REPO_DIR))
                else str(config_path)
            ),
            "fail_on": "info",
            "context_bytes_configured": False,
            "verify_mode": verify_mode,
            "llm": llm_public,
        },
        "verification": verification,
        "scoring": {
            "unit": "case_defect_anchor",
            "unit_per_defect": "defect_anchor",
            "match_basis": "path_line_localization_only",
            "semantic_agreement_checked": False,
            "one_match_per_defect": True,
            "one_defect_per_finding": True,
            "alternative_anchor_policy": (
                "At most one LLM finding matches each expected defect (case.defect plus case.additional_defects), even when the manifest lists several acceptable anchors per defect. "
                "Each finding matches at most one defect. The first finding at any acceptable anchor of an unmatched defect matches it; every additional LLM finding, including one at another acceptable anchor or a duplicate, is spurious and counts as a false positive."
            ),
            "multi_defect_policy": (
                "case.defect is the first expected defect; optional case.additional_defects are independent defects with separate acceptable anchors. "
                "A case is caught/resolved only when all expected defects are matched and the fix is clean. "
                "An exact pair additionally requires zero extra LLM findings on the defect run."
            ),
            "manual_review": (
                "Every case has manual_review entries with expected summary, oracle rule/message, observed rule/message, match basis and reasons, including missed_defect_localization entries for unmatched expected defects. "
                "Clean fixes expect no findings; any LLM finding on a fix is a false alarm."
            ),
            "manual_review_entries_total": sum(len(case["manual_review"]) for case in case_reports),
            "manual_review_entries_by_type": dict(
                sorted(
                    Counter(
                        entry["type"]
                        for case in case_reports
                        for entry in case["manual_review"]
                    ).items()
                )
            ),
        },
        "source_separation": source_separation,
        "metrics": metrics,
        "runtime": runtime,
        "quality_gate": {
            "enabled": gate_enabled,
            "passed": (not gate_failures) if gate_enabled else None,
            "thresholds": {
                "min_recall": args.min_recall,
                "min_precision": args.min_precision,
                "max_false_alarms": args.max_false_alarms,
            },
            "failures": gate_failures,
        },
        "breakdown": {
            "by_language": scoring.breakdown_by(case_reports, "language"),
            "by_category": scoring.breakdown_by(case_reports, "category"),
        },
        "errors": errors,
        "cases": case_reports,
    }
    return report


# ---------------------------------------------------------------------------
# Output and CLI
# ---------------------------------------------------------------------------


def _fmt_rate(value: Optional[float]) -> str:
    return "n/a" if value is None else "%.2f%%" % (value * 100.0)


def render_summary(report: Dict[str, Any], report_target: Optional[str] = None) -> str:
    metrics = report["metrics"]
    runtime = report["runtime"]
    verification = report["verification"]
    mode = report["mode"]
    lines = []
    lines.append(
        "ordnung AI-review benchmark: %s (exit %s)"
        % (report["status"].upper(), report["exit_code"])
    )
    if mode["kind"] == "offline":
        lines.append(
            "mode: offline / scripted=%s (model quality measured: no)"
            % mode["offline_script"]
        )
    else:
        lines.append("mode: live custom endpoint (model quality measured: yes)")
    lines.append(
        "cases: %d (%d runs) | recall %s (%d/%d) | precision %s | false positives %d"
        % (
            metrics["cases_total"],
            metrics["runs_attempted"],
            _fmt_rate(metrics["recall"]),
            metrics["true_positives"],
            metrics["expected_defects"],
            _fmt_rate(metrics["precision"]),
            metrics["false_positives_total"],
        )
    )
    lines.append(
        "defect runs: %d spurious LLM | fix runs: %d false alarms | resolved cases: %d/%d | exact pairs: %d/%d"
        % (
            metrics["spurious_llm_findings_on_defects"],
            metrics["false_alarms_on_fixes"],
            metrics["resolved_cases"],
            metrics["cases_total"],
            metrics["exact_pairs"],
            metrics["cases_total"],
        )
    )
    lines.append(
        "operational errors: %d | protocol errors: %d | policy violations: %d | static/repro findings seen: %d/%d"
        % (
            metrics["operational_errors"],
            metrics["protocol_errors"],
            metrics["policy_violations"],
            metrics["static_findings_seen"],
            metrics["repro_findings_seen"],
        )
    )
    if verification["stage_observability"] == "loopback_mock":
        lines.append(
            "requests: %d review, %d verify; runs with verify stage: %d"
            % (
                verification["review_requests"],
                verification["verify_requests"],
                verification["runs_with_verify_stage"],
            )
        )
    else:
        lines.append("requests: not observable in live mode")
    lines.append(
        "runtime: total %.3fs | median %.3fms | p95 %.3fms"
        % (
            runtime["ordnung_process_seconds_total"],
            runtime["ordnung_process_ms_median"] or 0.0,
            runtime["ordnung_process_ms_p95"] or 0.0,
        )
    )
    if report["errors"]:
        lines.append("errors (not hidden by scoring):")
        for error in report["errors"][:12]:
            lines.append(
                "  - %s/%s [%s]: %s"
                % (
                    error["case_id"],
                    error["variant"],
                    error["error_kind"],
                    error["message"],
                )
            )
        if len(report["errors"]) > 12:
            lines.append("  - ... %d more in report.errors" % (len(report["errors"]) - 12))
    gate = report["quality_gate"]
    if gate["enabled"]:
        lines.append(
            "quality gate: %s%s"
            % (
                "passed" if gate["passed"] else "FAILED",
                "" if gate["passed"] else " (%s)" % "; ".join(gate["failures"]),
            )
        )
    if report_target and report_target != "-":
        lines.append("report: %s" % report_target)
    return "\n".join(lines)


def write_report_file(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent,
                                         prefix=".ordnung-", delete=False) as report:
            temp = Path(report.name)
            report.write(text)
        os.replace(str(temp), str(path))
    finally:
        try:
            if temp is not None and temp.exists():
                temp.unlink()
        except OSError:
            pass


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="ordnung AI-review benchmark",
        description=(
            "Quality benchmark for ordnung check --llm using real CLI invocations. "
            "Offline by default with a loopback scripted model; live endpoint use needs explicit runtime approval."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Offline example:\n"
            "  python3 benchmarks/benchmark.py --ordnung target/debug/ordnung --report benchmarks/results/offline.json\n\n"
            "Live example (explicit approval; may contact the configured endpoint):\n"
            "  python3 benchmarks/benchmark.py --ordnung ordnung --live --approve-external-api \\\n"
            "    --base-url https://model.example/v1 --model my-model --api-key-env MY_MODEL_KEY \\\n"
            "    --report benchmarks/results/live.json\n"
        ),
    )
    parser.add_argument("--ordnung", metavar="PATH", help="ordnung binary (default: ORDNUNG_BIN, PATH, then target/{release,debug})")
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST), metavar="PATH", help="case manifest (default: %(default)s)")
    parser.add_argument("--config", default=str(DEFAULT_CONFIG), metavar="PATH", help="base policy TOML (default: %(default)s)")
    parser.add_argument("--report", default="-", metavar="PATH", help="write machine-readable JSON report here ('-' = stdout, the default)")
    parser.add_argument(
        "--verify",
        choices=VERIFY_MODES,
        default="default",
        help="[llm] verify handling: default=omit field, on=true, off=false (on/off require binary support)",
    )
    parser.add_argument("--case", action="append", default=[], metavar="ID", help="run only this case id (repeatable)")
    parser.add_argument(
        "--script",
        choices=OFFLINE_SCRIPTS,
        default="oracle",
        help="offline loopback model script (default: %(default)s)",
    )
    parser.add_argument("--run-timeout", type=float, default=120.0, metavar="SECONDS", help="timeout per ordnung invocation (default: %(default)s)")
    parser.add_argument("--live", action="store_true", help="use a real custom model API instead of the loopback mock")
    parser.add_argument(
        "--approve-external-api",
        action="store_true",
        help="explicit runtime approval required with --live before any fixture is sent",
    )
    parser.add_argument("--base-url", help="live model OpenAI-compatible base URL (https, or http for loopback only)")
    parser.add_argument("--model", help="live model name")
    parser.add_argument("--opencode-efforts", nargs=2, choices=("default", "low", "high", "max"),
                        help=argparse.SUPPRESS)
    parser.add_argument("--api-key-env", help="live environment variable holding the API key (default: ORDNUNG_API_KEY; use '' for loopback without auth)")
    parser.add_argument("--max-input-bytes", type=int, help="live override for [llm] max_input_bytes")
    parser.add_argument("--max-output-tokens", type=int, help="live override for [llm] max_output_tokens")
    parser.add_argument("--timeout-seconds", type=int, help="live override for [llm] timeout_seconds")
    parser.add_argument("--min-recall", type=float, metavar="RATE", help="optional CI gate: fail (exit 1) when recall is below RATE (0..1)")
    parser.add_argument("--min-precision", type=float, metavar="RATE", help="optional CI gate: fail (exit 1) when precision is below RATE (0..1)")
    parser.add_argument("--max-false-alarms", type=int, metavar="N", help="optional CI gate: fail (exit 1) when fix-run false alarms exceed N")
    return parser


def validate_thresholds(args: argparse.Namespace) -> None:
    for flag, value in (("--min-recall", args.min_recall), ("--min-precision", args.min_precision)):
        if value is not None and not (0.0 <= value <= 1.0):
            raise BenchmarkSetupError("%s must be between 0 and 1" % flag)
    if args.max_false_alarms is not None and args.max_false_alarms < 0:
        raise BenchmarkSetupError("--max-false-alarms must not be negative")
    if args.run_timeout <= 0:
        raise BenchmarkSetupError("--run-timeout must be greater than 0")


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        validate_thresholds(args)
        manifest_path = Path(args.manifest).expanduser().resolve()
        config_path = Path(args.config).expanduser().resolve()
        manifest = load_manifest(manifest_path)
        fixtures_dir = manifest_path.parent
        cases = select_cases(manifest, args.case)

        binary = resolve_binary(args.ordnung)
        binary_info = inspect_binary(binary)

        if not config_path.is_file():
            raise BenchmarkSetupError("config template not found: %s" % config_path)
        base_text = config_path.read_text(encoding="utf-8")
        if re.search(r"(?m)^\s*context_bytes\s*=", base_text):
            raise BenchmarkSetupError(
                "benchmark config must not set context_bytes: it is Git-review-only and this benchmark uses --diff"
            )
        guide_path = config_path.parent / "ORDNUNG.md"
        if not guide_path.is_file():
            raise BenchmarkSetupError(
                "review standards %s is missing next to the config template" % guide_path
            )

        live = validate_live_options(args)
        if args.live:
            request_live_approval(live, len(cases))

        verify_supported: Optional[bool] = None
        if args.verify in ("on", "off"):
            verify_supported, probe_stderr = probe_verify_support(
                binary, base_text, binary_info["rules"], guide_path, args.verify
            )
            if not verify_supported:
                raise BenchmarkSetupError(
                    "installed ordnung does not accept [llm] verify=%s with this benchmark config; "
                    "rebuild the binary or use --verify default. Probe stderr: %s"
                    % ("true" if args.verify == "on" else "false", _excerpt(probe_stderr, 500))
                )

        started_at = (
            datetime.datetime.now(datetime.timezone.utc)
            .replace(microsecond=0)
            .isoformat()
            .replace("+00:00", "Z")
        )
        benchmark_started = time.perf_counter()

        if args.live:
            overrides: Dict[str, Any] = {
                "base_url": live["base_url"],
                "model": live["model"],
                "api_key_env": live["api_key_env"],
            }
            if args.max_input_bytes is not None:
                overrides["max_input_bytes"] = args.max_input_bytes
            if args.max_output_tokens is not None:
                overrides["max_output_tokens"] = args.max_output_tokens
            if args.timeout_seconds is not None:
                overrides["timeout_seconds"] = args.timeout_seconds
            runtime_config_text = compose_runtime_config(
                base_text, binary_info["rules"], overrides, args.verify
            )
            server: Optional[mock_api.ScriptedModelServer] = None
            with tempfile.TemporaryDirectory(prefix="ordnung-benchmark-") as temp:
                temp_dir = Path(temp)
                (temp_dir / "config.toml").write_text(runtime_config_text, encoding="utf-8")
                shutil.copyfile(guide_path, temp_dir / "ORDNUNG.md")
                report = build_report(
                    args=args,
                    manifest=manifest,
                    cases=cases,
                    fixtures_dir=fixtures_dir,
                    binary=binary,
                    binary_info=binary_info,
                    config_path=config_path,
                    runtime_config_path=temp_dir / "config.toml",
                    verify_mode=args.verify,
                    verify_supported=verify_supported,
                    live=live,
                    server=None,
                    run_timeout=args.run_timeout,
                    started_at=started_at,
                    benchmark_started=benchmark_started,
                    runtime_config_text=runtime_config_text,
                )
        else:
            server = mock_api.ScriptedModelServer()
            try:
                server.start()
                overrides = {
                    "base_url": server.base_url,
                    "model": "scripted-offline-%s" % args.script,
                    "api_key_env": "",
                }
                runtime_config_text = compose_runtime_config(
                    base_text, binary_info["rules"], overrides, args.verify
                )
                with tempfile.TemporaryDirectory(prefix="ordnung-benchmark-") as temp:
                    temp_dir = Path(temp)
                    (temp_dir / "config.toml").write_text(runtime_config_text, encoding="utf-8")
                    shutil.copyfile(guide_path, temp_dir / "ORDNUNG.md")
                    report = build_report(
                        args=args,
                        manifest=manifest,
                        cases=cases,
                        fixtures_dir=fixtures_dir,
                        binary=binary,
                        binary_info=binary_info,
                        config_path=config_path,
                        runtime_config_path=temp_dir / "config.toml",
                        verify_mode=args.verify,
                        verify_supported=verify_supported,
                        live={},
                        server=server,
                        run_timeout=args.run_timeout,
                        started_at=started_at,
                        benchmark_started=benchmark_started,
                        runtime_config_text=runtime_config_text,
                    )
            finally:
                server.stop()

        report["config"]["template"] = str(config_path)
        report["config"]["template_relative"] = (
            os.path.relpath(str(config_path), str(REPO_DIR))
            if str(config_path).startswith(str(REPO_DIR))
            else str(config_path)
        )

        report_text = json.dumps(report, indent=2, ensure_ascii=False) + "\n"
        if args.report in (None, "-"):
            sys.stdout.write(report_text)
            sys.stdout.flush()
            print(render_summary(report), file=sys.stderr)
        else:
            target = Path(args.report).expanduser()
            if str(target) == "-":
                sys.stdout.write(report_text)
                sys.stdout.flush()
                print(render_summary(report), file=sys.stderr)
            else:
                write_report_file(target, report_text)
                print(render_summary(report, str(target)))
        return int(report["exit_code"])
    except BenchmarkSetupError as exc:
        print("ordnung-benchmark: error: %s" % exc, file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
