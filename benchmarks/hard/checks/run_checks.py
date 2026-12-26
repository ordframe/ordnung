#!/usr/bin/env python3
"""Independent behavior checks for the hard benchmark suite.

For every case this script extracts the new files from ``defect.diff`` and
``fix.diff`` into separate temporary directories, runs the same standalone
check harness against both trees, and requires:

* the defect tree to fail with a ``CHECK_FAIL:`` assertion, and
* the fix tree to finish with ``CHECK_OK``.

The checks use only the Python standard library plus the local language
runtimes (``node``, ``php``, ``rustc``). They do not contact the network and
do not need the ``ordnung`` binary.
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path, PurePosixPath
from typing import Any, Dict, List, Optional, Sequence, Tuple


DEFAULT_MANIFEST = Path(__file__).resolve().parent.parent / "cases.json"
FAIL_MARKER = "CHECK_FAIL:"
OK_MARKER = "CHECK_OK"


class CheckSetupError(Exception):
    pass


def parse_new_files(diff_text: str) -> Dict[str, str]:
    """Rebuild new-file contents from a unified Git diff."""
    files: Dict[str, List[str]] = {}
    current: Optional[str] = None
    in_hunk = False
    for raw in diff_text.splitlines():
        if raw.startswith("diff --git "):
            current = None
            in_hunk = False
        elif raw.startswith("+++ b/"):
            current = raw[6:]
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
    return {path: "\n".join(lines) + "\n" for path, lines in files.items()}


def _safe_destination(root: Path, relative: str) -> Path:
    posix = PurePosixPath(relative)
    if posix.is_absolute() or ".." in posix.parts or not posix.parts:
        raise CheckSetupError("unsafe fixture path %r" % relative)
    return root.joinpath(*posix.parts)


def write_tree(root: Path, files: Dict[str, str]) -> None:
    for relative, content in files.items():
        destination = _safe_destination(root, relative)
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(content, encoding="utf-8")


def run_command(command: Sequence[str], cwd: Path, timeout: float) -> Tuple[int, str, str]:
    try:
        completed = subprocess.run(
            list(command),
            cwd=str(cwd),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
    except FileNotFoundError as exc:
        raise CheckSetupError("required runtime not found: %s" % exc.filename)
    except subprocess.TimeoutExpired:
        return 124, "", "command timed out after %.0fs: %s" % (timeout, " ".join(command))
    return completed.returncode, completed.stdout, completed.stderr


def run_variant(
    case: Dict[str, Any],
    variant: str,
    harness: Path,
    timeout: float,
) -> Tuple[int, str, str]:
    hard_dir = Path(case["_manifest_dir"])
    diff_path = hard_dir / case[variant + "_diff"]
    files = parse_new_files(diff_path.read_text(encoding="utf-8"))
    expected_files = set(case["files"])
    if set(files) != expected_files:
        raise CheckSetupError(
            "%s %s: diff files %s do not match manifest files %s"
            % (case["id"], variant, sorted(files), sorted(expected_files))
        )

    with tempfile.TemporaryDirectory(prefix="ordnung-hard-check-") as temp:
        root = Path(temp)
        write_tree(root, files)
        suffix = harness.suffix
        if suffix == ".mjs":
            shutil.copyfile(harness, root / "check.mjs")
            return run_command(["node", "check.mjs"], root, timeout)
        if suffix == ".php":
            shutil.copyfile(harness, root / "check.php")
            return run_command(["php", "check.php"], root, timeout)
        if suffix == ".rs":
            main_path = root / "src" / "main.rs"
            if main_path.exists():
                raise CheckSetupError("%s: harness would overwrite src/main.rs" % case["id"])
            shutil.copyfile(harness, main_path)
            code, out, err = run_command(
                ["rustc", "--edition", "2021", "src/main.rs", "-o", "checker"],
                root,
                timeout,
            )
            if code != 0:
                return code, out, err
            return run_command([str(root / "checker")], root, timeout)
        raise CheckSetupError("unsupported harness type: %s" % harness)


def find_harness(case_id: str, cases_dir: Path) -> Path:
    directory = cases_dir / case_id
    matches = sorted(directory.glob("check.*"))
    if len(matches) != 1:
        raise CheckSetupError(
            "%s: expected exactly one check.* harness in %s" % (case_id, directory)
        )
    return matches[0]


def evaluate(case: Dict[str, Any], harness: Path, timeout: float) -> Dict[str, Any]:
    outcomes: Dict[str, Dict[str, Any]] = {}
    for variant in ("defect", "fix"):
        returncode, stdout, stderr = run_variant(case, variant, harness, timeout)
        if variant == "defect":
            passed = returncode != 0 and FAIL_MARKER in stdout
        else:
            passed = (
                returncode == 0
                and OK_MARKER in stdout
                and FAIL_MARKER not in stdout
            )
        outcomes[variant] = {
            "passed": passed,
            "returncode": returncode,
            "stdout": stdout,
            "stderr": stderr,
        }
    return outcomes


def excerpt(text: str, limit: int = 1200) -> str:
    text = text.strip()
    if len(text) <= limit:
        return text
    return text[:limit] + "\n... (truncated)"


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Run independent defect/fix behavior checks for benchmarks/hard."
    )
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST), help="hard suite manifest")
    parser.add_argument("--case", action="append", default=[], metavar="ID", help="run only this case id (repeatable)")
    parser.add_argument("--timeout", type=float, default=60.0, help="timeout per command in seconds")
    parser.add_argument("--verbose", action="store_true", help="show captured output for every run")
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    manifest_path = Path(args.manifest).expanduser().resolve()
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        cases = list(manifest.get("cases") or [])
        if not cases:
            raise CheckSetupError("manifest has no cases")
        if args.case:
            known = {case["id"] for case in cases}
            unknown = [case_id for case_id in args.case if case_id not in known]
            if unknown:
                raise CheckSetupError("unknown case id(s): %s" % ", ".join(unknown))
            wanted = set(args.case)
            cases = [case for case in cases if case["id"] in wanted]
        cases_dir = manifest_path.parent / "checks" / "cases"
    except (OSError, ValueError, CheckSetupError) as exc:
        print("ordnung-hard-checks: error: %s" % exc, file=sys.stderr)
        return 2

    failures = 0
    try:
        for case in cases:
            case["_manifest_dir"] = str(manifest_path.parent)
            harness = find_harness(case["id"], cases_dir)
            outcomes = evaluate(case, harness, args.timeout)
            passed = all(outcome["passed"] for outcome in outcomes.values())
            defect = outcomes["defect"]
            fix = outcomes["fix"]
            status = "PASS" if passed else "FAIL"
            print(
                "%s %-38s defect=%s fix=%s"
                % (
                    status,
                    case["id"],
                    "rejected" if defect["passed"] else "unexpected",
                    "accepted" if fix["passed"] else "unexpected",
                )
            )
            if not passed:
                failures += 1
            if args.verbose or not passed or defect["returncode"] == 0:
                for variant in ("defect", "fix"):
                    outcome = outcomes[variant]
                    print(
                        "  [%s] exit=%s" % (variant, outcome["returncode"])
                    )
                    if outcome["stdout"].strip():
                        print("    " + excerpt(outcome["stdout"]).replace("\n", "\n    "))
                    if outcome["stderr"].strip():
                        print("    " + excerpt(outcome["stderr"]).replace("\n", "\n    "))
    except CheckSetupError as exc:
        print("ordnung-hard-checks: error: %s" % exc, file=sys.stderr)
        return 2

    if failures:
        print("%d check(s) failed" % failures, file=sys.stderr)
        return 1
    print("%d case(s) passed independent behavior checks" % len(cases))
    return 0


if __name__ == "__main__":
    sys.exit(main())
