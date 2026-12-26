#!/usr/bin/env python3
"""Prove that each defect probe in a multi-defect case isolates its defect.

For every case with additional_defects, this tool builds one temporary tree per
individual defect (the clean fix tree plus that defect's edits only), compiles
or prepares the case harness once, and runs every target probe against it:

* the probe for the applied defect must finish with exit code 1 and its own
  non-empty ``CHECK_FAIL: <rule>: ...`` assertion line, with no CHECK_ERROR;
* every probe for another defect must finish with exit code 0 and its exact
  ``CHECK_NO_FAILURE: <rule>`` line, with no CHECK_FAIL or CHECK_ERROR line.
  A CHECK_ERROR line or exit code 2 is always a harness failure, never a pass.

This is stricter than run_checks.py, which runs targeted probes against the
combined defect tree from defect.diff. It uses the authoring modules under
tools/, not the ordnung binary, a model, or the network.

Usage:
    python3 benchmarks/production/tools/check_isolation.py
"""

from __future__ import annotations

import shutil
import sys
import tempfile
from pathlib import Path
from typing import Callable, List, Tuple

HERE = Path(__file__).resolve().parent
SUITE_ROOT = HERE.parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(SUITE_ROOT / "checks"))

import build_suite as build  # noqa: E402
from run_checks import (  # noqa: E402
    ASSERTION_EXIT_CODE,
    RULE_ENV,
    find_harness,
    has_failure_or_error_line,
    has_harness_error,
    has_no_failure_marker,
    has_nonempty_assertion_failure,
    run_command,
    stdout_lines,
    write_tree,
)


def prepare_runner(harness: Path, root: Path) -> Callable[[str], Tuple[int, str, str]]:
    if harness.suffix == ".mjs":
        shutil.copyfile(harness, root / "check.mjs")
        return lambda rule: run_command(["node", "check.mjs"], root, 90.0, {RULE_ENV: rule})
    if harness.suffix == ".php":
        shutil.copyfile(harness, root / "check.php")
        return lambda rule: run_command(["php", "check.php"], root, 90.0, {RULE_ENV: rule})
    if harness.suffix == ".rs":
        shutil.copyfile(harness, root / "src" / "main.rs")
        code, out, err = run_command(
            ["rustc", "--edition", "2021", "src/main.rs", "-o", "checker"], root, 90.0
        )
        if code != 0:
            raise RuntimeError("rustc failed:\n%s\n%s" % (out, err))
        return lambda rule: run_command([str(root / "checker")], root, 90.0, {RULE_ENV: rule})
    raise RuntimeError("unsupported harness suffix: %s" % harness.suffix)


def main() -> int:
    checked = 0
    problems: List[str] = []
    for case in build.ALL_CASES:
        if len(case["defects"]) < 2:
            continue
        case_id = case["id"]
        rules = [defect["rule"] for defect in case["defects"]]
        harness = find_harness(case_id, SUITE_ROOT / "checks" / "cases")
        fix_files = {path: build.with_newline(content) for path, content in case["files"].items()}
        for defect_index, defect in enumerate(case["defects"]):
            isolated_files = build.apply_edits(fix_files, defect)
            with tempfile.TemporaryDirectory(prefix="ordnung-production-isolation-") as temp:
                root = Path(temp)
                write_tree(root, isolated_files)
                run_probe = prepare_runner(harness, root)
                for probe_index, rule in enumerate(rules):
                    code, out, err = run_probe(rule)
                    expected_failure = probe_index == defect_index
                    if expected_failure:
                        ok = (
                            code == ASSERTION_EXIT_CODE
                            and has_nonempty_assertion_failure(out, rule)
                            and not has_harness_error(out)
                            and not has_no_failure_marker(out)
                        )
                    else:
                        expected_line = "CHECK_NO_FAILURE: %s" % rule
                        ok = (
                            code == 0
                            and expected_line in stdout_lines(out)
                            and not has_failure_or_error_line(out)
                        )
                    state = "OK" if ok else "BAD"
                    print(
                        "%s %-40s apply=%-40s probe=%-40s exit=%s"
                        % (state, case_id, defect["rule"], rule, code)
                    )
                    if not ok:
                        problems.append(
                            "%s: apply %s, probe %s failed isolation checks\nstdout: %s\nstderr: %s"
                            % (case_id, defect["rule"], rule, out.strip()[-500:], err.strip()[-500:])
                        )
                    checked += 1
    if problems:
        for problem in problems:
            print(problem, file=sys.stderr)
        print("%d isolation check(s) failed" % len(problems), file=sys.stderr)
        return 1
    print("%d isolation checks passed across multi-defect cases" % checked)
    return 0


if __name__ == "__main__":
    sys.exit(main())
