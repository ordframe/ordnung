#!/usr/bin/env python3
"""Independent behavior counterexamples for benchmarks/production.

For each case the runner rebuilds ``defect.diff`` and ``fix.diff`` as new-file
trees in temporary directories and runs the case's standalone harness:

* every expected defect (``case.defect`` and every entry in
  ``case.additional_defects``) is probed by rule name through the
  ``ORDNUNG_CHECK_RULE`` environment variable against the defect tree. That
  targeted probe must finish with exit code 1 and a non-empty
  ``CHECK_FAIL: <rule>: ...`` assertion line on stdout, without any
  ``CHECK_ERROR`` line;
* the complete harness runs without a rule filter against the fix tree and
  must finish with exit code 0 and an exact ``CHECK_OK`` line, without any
  ``CHECK_FAIL``, ``CHECK_ERROR`` or ``CHECK_NO_FAILURE`` line.

Harness and protocol problems (an unexpected exception or panic, a missing
probe rule, or any other harness failure) must print
``CHECK_ERROR: <rule>: ...`` and exit with code 2. They are never accepted as
defect evidence. ``CHECK_NO_FAILURE: <rule>`` with exit code 0 means a targeted
probe completed without an assertion failure and is also rejected as defect
evidence.

Each defect therefore has its own executable counterexample, even when one PR
contains two defects. Harnesses execute code from both diffs on the host and
use only local runtimes (node, php with pdo_sqlite, rustc). They never call a
model, the ordnung binary, or the network.

Usage:
    python3 benchmarks/production/checks/run_checks.py
    python3 benchmarks/production/checks/run_checks.py --verbose
    python3 benchmarks/production/checks/run_checks.py --case js-webhook-inbox-outbox
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path, PurePosixPath
from typing import Any, Dict, List, Optional, Sequence, Tuple

DEFAULT_MANIFEST = Path(__file__).resolve().parent.parent / "cases.json"
FAIL_MARKER = "CHECK_FAIL:"
ERROR_MARKER = "CHECK_ERROR:"
OK_MARKER = "CHECK_OK"
NO_FAILURE_MARKER = "CHECK_NO_FAILURE:"
RULE_ENV = "ORDNUNG_CHECK_RULE"
ASSERTION_EXIT_CODE = 1
HARNESS_ERROR_EXIT_CODE = 2


def stdout_lines(text: str) -> List[str]:
    return [line.rstrip("\r") for line in text.splitlines()]


def has_nonempty_assertion_failure(stdout: str, rule: str) -> bool:
    prefix = "%s %s:" % (FAIL_MARKER, rule)
    for line in stdout_lines(stdout):
        if line.startswith(prefix) and line[len(prefix):].strip():
            return True
    return False


def has_harness_error(stdout: str) -> bool:
    return any(line.startswith(ERROR_MARKER + " ") for line in stdout_lines(stdout))


def has_no_failure_marker(stdout: str) -> bool:
    return any(line.startswith(NO_FAILURE_MARKER + " ") for line in stdout_lines(stdout))


def has_failure_or_error_line(stdout: str) -> bool:
    return any(
        line.startswith(FAIL_MARKER + " ") or line.startswith(ERROR_MARKER + " ")
        for line in stdout_lines(stdout)
    )


class CheckSetupError(Exception):
    pass


def parse_new_files(diff_text: str) -> Dict[str, str]:
    """Rebuild new-file contents from an ordnung/Git new-file unified diff."""
    files: Dict[str, List[str]] = {}
    current: Optional[str] = None
    in_hunk = False
    for raw in diff_text.splitlines():
        if raw.startswith("diff --git "):
            current = None
            in_hunk = False
        elif raw.startswith("+++ b/"):
            current = raw[6:]
            if current in files:
                raise CheckSetupError("duplicate file in diff: %r" % current)
            files.setdefault(current, [])
        elif raw.startswith("+++ "):
            current = None
        elif raw.startswith("@@ ") and current is not None:
            if not raw.startswith("@@ -0,"):
                raise CheckSetupError("only new-file hunks are supported: %r" % raw)
            in_hunk = True
        elif in_hunk and current is not None:
            if raw.startswith("+"):
                files[current].append(raw[1:])
            elif raw.startswith(" "):
                files[current].append(raw[1:])
            elif raw.startswith("-") or raw.startswith("\\"):
                continue
            else:
                in_hunk = False
    result = {path: "\n".join(lines) + "\n" for path, lines in files.items()}
    if not result:
        raise CheckSetupError("diff contains no new files")
    return result


def safe_destination(root: Path, relative: str) -> Path:
    posix = PurePosixPath(relative)
    if posix.is_absolute() or ".." in posix.parts or not posix.parts:
        raise CheckSetupError("unsafe fixture path %r" % relative)
    return root.joinpath(*posix.parts)


def write_tree(root: Path, files: Dict[str, str]) -> None:
    for relative, content in files.items():
        destination = safe_destination(root, relative)
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(content, encoding="utf-8")


def expected_defects(case: Dict[str, Any]) -> List[Dict[str, Any]]:
    defects = [case["defect"]]
    additional = case.get("additional_defects", [])
    if not isinstance(additional, list):
        raise CheckSetupError("%s: additional_defects must be a list" % case["id"])
    defects.extend(additional)
    return defects


def validate_manifest(manifest: Any) -> List[Dict[str, Any]]:
    if not isinstance(manifest, dict) or manifest.get("schema_version") != 1:
        raise CheckSetupError("manifest must be a schema_version 1 object")
    cases = manifest.get("cases")
    if not isinstance(cases, list) or not cases:
        raise CheckSetupError("manifest has no cases")
    for index, case in enumerate(cases):
        if not isinstance(case, dict):
            raise CheckSetupError("case %d is not an object" % index)
        case_id = case.get("id")
        for field in ("id", "title", "language", "category", "defect_diff", "fix_diff", "fix_summary"):
            if not isinstance(case.get(field), str) or not case.get(field):
                raise CheckSetupError("%s: missing string field %s" % (case_id, field))
        files = case.get("files")
        if not isinstance(files, list) or not files:
            raise CheckSetupError("%s: files must be a non-empty list" % case_id)
        if case.get("negative_expectation") != "no_llm_findings":
            raise CheckSetupError("%s: negative_expectation must be no_llm_findings" % case_id)
        defects = expected_defects(case)
        rules = set()
        seen_anchors: Dict[Tuple[str, int], str] = {}
        for defect in defects:
            if not isinstance(defect, dict):
                raise CheckSetupError("%s: defect entry is not an object" % case_id)
            oracle = defect.get("oracle")
            if not isinstance(oracle, dict) or not isinstance(oracle.get("rule"), str) or not oracle["rule"]:
                raise CheckSetupError("%s: defect missing oracle.rule" % case_id)
            rule = oracle["rule"]
            if rule in rules:
                raise CheckSetupError("%s: duplicate defect rule %s" % (case_id, rule))
            rules.add(rule)
            for field in ("summary", "oracle"):
                if field not in defect:
                    raise CheckSetupError("%s/%s: missing %s" % (case_id, rule, field))
            for field in ("severity", "rule", "message", "suggestion"):
                if not isinstance(oracle.get(field), str) or not oracle[field]:
                    raise CheckSetupError("%s/%s: oracle missing %s" % (case_id, rule, field))
            locations = defect.get("locations")
            if not isinstance(locations, list) or not locations:
                raise CheckSetupError("%s/%s: no acceptable locations" % (case_id, rule))
            own_anchors = set()
            for location in locations:
                if not isinstance(location, dict):
                    raise CheckSetupError("%s/%s: location is not an object" % (case_id, rule))
                path = location.get("path")
                line = location.get("line")
                code = location.get("code")
                if not isinstance(path, str) or not isinstance(line, int) or isinstance(line, bool) or line < 1:
                    raise CheckSetupError("%s/%s: location needs path and positive integer line" % (case_id, rule))
                if not isinstance(code, str) or not code.strip():
                    raise CheckSetupError("%s/%s: location needs non-empty code" % (case_id, rule))
                key = (path, line)
                if key in own_anchors:
                    raise CheckSetupError("%s/%s: duplicate anchor %s:%d" % (case_id, rule, path, line))
                own_anchors.add(key)
                if key in seen_anchors:
                    raise CheckSetupError(
                        "%s: anchor %s:%d is shared by %s and %s"
                        % (case_id, path, line, seen_anchors[key], rule)
                    )
                seen_anchors[key] = rule
    return cases


def run_command(
    command: Sequence[str],
    cwd: Path,
    timeout: float,
    extra_env: Optional[Dict[str, str]] = None,
) -> Tuple[int, str, str]:
    env = os.environ.copy()
    env.pop(RULE_ENV, None)
    if extra_env:
        env.update(extra_env)
    try:
        completed = subprocess.run(
            list(command),
            cwd=str(cwd),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
            env=env,
        )
    except FileNotFoundError as exc:
        raise CheckSetupError("required runtime not found: %s" % exc.filename)
    except subprocess.TimeoutExpired:
        return 124, "", "command timed out after %.0fs: %s" % (timeout, " ".join(command))
    return completed.returncode, completed.stdout, completed.stderr


def find_harness(case_id: str, cases_dir: Path) -> Path:
    directory = cases_dir / case_id
    matches = sorted(directory.glob("check.*")) if directory.is_dir() else []
    if len(matches) != 1:
        raise CheckSetupError(
            "%s: expected exactly one check.* harness in %s" % (case_id, directory)
        )
    return matches[0]


def run_harness(
    case: Dict[str, Any],
    variant: str,
    harness: Path,
    timeout: float,
    rule: Optional[str] = None,
) -> Tuple[int, str, str]:
    hard_dir = Path(case["_manifest_dir"])
    diff_path = hard_dir / case[variant + "_diff"]
    files = parse_new_files(diff_path.read_text(encoding="utf-8"))
    if set(files) != set(case["files"]):
        raise CheckSetupError(
            "%s %s: diff files %s do not match manifest files %s"
            % (case["id"], variant, sorted(files), sorted(case["files"]))
        )
    if variant == "defect":
        for defect in expected_defects(case):
            for location in defect["locations"]:
                if location["path"] not in files:
                    raise CheckSetupError("%s: defect anchor file %s is not in defect.diff" % (case["id"], location["path"]))
                lines = files[location["path"]].splitlines()
                if location["line"] > len(lines):
                    raise CheckSetupError("%s: defect anchor %s:%d is beyond EOF" % (case["id"], location["path"], location["line"]))
                if location["code"] != lines[location["line"] - 1]:
                    raise CheckSetupError(
                        "%s: anchor %s:%d code %r does not equal defect line %r"
                        % (case["id"], location["path"], location["line"], location["code"], lines[location["line"] - 1])
                    )

    extra_env = {RULE_ENV: rule} if rule else None
    with tempfile.TemporaryDirectory(prefix="ordnung-production-check-") as temp:
        root = Path(temp)
        write_tree(root, files)
        suffix = harness.suffix
        if suffix == ".mjs":
            shutil.copyfile(harness, root / "check.mjs")
            return run_command(["node", "check.mjs"], root, timeout, extra_env)
        if suffix == ".php":
            shutil.copyfile(harness, root / "check.php")
            return run_command(["php", "check.php"], root, timeout, extra_env)
        if suffix == ".rs":
            main_path = root / "src" / "main.rs"
            if main_path.exists():
                raise CheckSetupError("%s: harness would overwrite src/main.rs" % case["id"])
            shutil.copyfile(harness, main_path)
            code, out, err = run_command(
                ["rustc", "--edition", "2021", "src/main.rs", "-o", "checker"],
                root,
                timeout,
                extra_env,
            )
            if code != 0:
                return code, out, err
            return run_command([str(root / "checker")], root, timeout, extra_env)
        raise CheckSetupError("unsupported harness type: %s" % harness)


def excerpt(text: str, limit: int = 1400) -> str:
    text = text.strip()
    if len(text) <= limit:
        return text
    return text[:limit] + "\n... (truncated)"


def evaluate_case(case: Dict[str, Any], harness: Path, timeout: float) -> Dict[str, Any]:
    defects = expected_defects(case)
    defect_runs: List[Dict[str, Any]] = []
    for defect in defects:
        rule = defect["oracle"]["rule"]
        code, out, err = run_harness(case, "defect", harness, timeout, rule=rule)
        marker = "%s %s:" % (FAIL_MARKER, rule)
        passed = (
            code == ASSERTION_EXIT_CODE
            and has_nonempty_assertion_failure(out, rule)
            and not has_harness_error(out)
            and not has_no_failure_marker(out)
        )
        defect_runs.append(
            {
                "rule": rule,
                "passed": passed,
                "returncode": code,
                "stdout": out,
                "stderr": err,
                "marker": marker,
            }
        )
    code, out, err = run_harness(case, "fix", harness, timeout, rule=None)
    out_lines = stdout_lines(out)
    fix_ok = (
        code == 0
        and any(line == OK_MARKER for line in out_lines)
        and not has_failure_or_error_line(out)
        and not has_no_failure_marker(out)
    )
    return {
        "defects": defect_runs,
        "fix": {"passed": fix_ok, "returncode": code, "stdout": out, "stderr": err},
        "passed": all(run["passed"] for run in defect_runs) and fix_ok,
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Run independent behavior checks for benchmarks/production.")
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST), help="production suite manifest")
    parser.add_argument("--case", action="append", default=[], metavar="ID", help="run only this case id (repeatable)")
    parser.add_argument("--timeout", type=float, default=90.0, help="timeout per command in seconds")
    parser.add_argument("--verbose", action="store_true", help="show captured output for every run")
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    manifest_path = Path(args.manifest).expanduser().resolve()
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        cases = validate_manifest(manifest)
        if args.case:
            known = {case["id"] for case in cases}
            unknown = [case_id for case_id in args.case if case_id not in known]
            if unknown:
                raise CheckSetupError("unknown case id(s): %s" % ", ".join(unknown))
            wanted = set(args.case)
            cases = [case for case in cases if case["id"] in wanted]
        cases_dir = manifest_path.parent / "checks" / "cases"
    except (OSError, ValueError, CheckSetupError) as exc:
        print("ordnung-production-checks: error: %s" % exc, file=sys.stderr)
        return 2

    failures = 0
    defects_total = 0
    defects_rejected = 0
    try:
        for case in cases:
            case["_manifest_dir"] = str(manifest_path.parent)
            harness = find_harness(case["id"], cases_dir)
            outcome = evaluate_case(case, harness, args.timeout)
            defect_runs = outcome["defects"]
            fix = outcome["fix"]
            rejected = sum(1 for run in defect_runs if run["passed"])
            defects_total += len(defect_runs)
            defects_rejected += rejected
            passed = outcome["passed"]
            status = "PASS" if passed else "FAIL"
            failed_rules = [run["rule"] for run in defect_runs if not run["passed"]]
            print(
                "%s %-42s defects=%d/%d%s fix=%s"
                % (
                    status,
                    case["id"],
                    rejected,
                    len(defect_runs),
                    (" missing=" + ",".join(failed_rules)) if failed_rules else "",
                    "accepted" if fix["passed"] else "unexpected",
                )
            )
            if not passed:
                failures += 1
            if args.verbose or not passed:
                for run in defect_runs:
                    if args.verbose or not run["passed"]:
                        print("  [defect %s] exit=%s" % (run["rule"], run["returncode"]))
                        if run["stdout"].strip():
                            print("    " + excerpt(run["stdout"]).replace("\n", "\n    "))
                        if run["stderr"].strip():
                            print("    " + excerpt(run["stderr"]).replace("\n", "\n    "))
                if args.verbose or not fix["passed"]:
                    print("  [fix] exit=%s" % fix["returncode"])
                    if fix["stdout"].strip():
                        print("    " + excerpt(fix["stdout"]).replace("\n", "\n    "))
                    if fix["stderr"].strip():
                        print("    " + excerpt(fix["stderr"]).replace("\n", "\n    "))
    except CheckSetupError as exc:
        print("ordnung-production-checks: error: %s" % exc, file=sys.stderr)
        return 2

    if failures:
        print("%d case(s) failed independent behavior checks" % failures, file=sys.stderr)
        return 1
    print(
        "%d case(s) passed independent behavior checks (%d/%d defects rejected by targeted probes, %d/%d fixes accepted)"
        % (len(cases), defects_rejected, defects_total, len(cases), len(cases))
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
