#!/usr/bin/env python3
"""Build fixtures, generated source trees and cases.json for the production suite.

Authoring source lives in tools/suite_*.py. Each case describes one clean fix
tree and one or more named defects. A defect is a list of exact, single
occurrence edits applied to the fix tree. The defect tree is never hand-edited;
it is derived here so defect.diff and fix.diff stay minimal and reproducible.

Usage:
    python3 benchmarks/production/tools/build_suite.py
    python3 benchmarks/production/tools/build_suite.py --check
"""

from __future__ import annotations

import argparse
import json
import shutil
import sys
from pathlib import Path
from typing import Any, Dict, List, Sequence, Tuple

HERE = Path(__file__).resolve().parent
SUITE_ROOT = HERE.parent
sys.path.insert(0, str(HERE))

from suite_js import CASES as JS_CASES  # noqa: E402
from suite_php import CASES as PHP_CASES  # noqa: E402
from suite_rs import CASES as RS_CASES  # noqa: E402
from suite_ts import CASES as TS_CASES  # noqa: E402

ALL_CASES: List[Dict[str, Any]] = JS_CASES + TS_CASES + PHP_CASES + RS_CASES
FIXTURES_DIR = SUITE_ROOT / "fixtures"
SOURCES_DIR = SUITE_ROOT / "sources"
MANIFEST_PATH = SUITE_ROOT / "cases.json"


class BuildError(Exception):
    pass


def with_newline(text: str) -> str:
    return text if text.endswith("\n") else text + "\n"


def apply_edits(fix_files: Dict[str, str], defect: Dict[str, Any]) -> Dict[str, str]:
    files = dict(fix_files)
    if not defect["edits"]:
        raise BuildError("%s: defect has no edits" % defect["rule"])
    for path, old, new in defect["edits"]:
        if path not in files:
            raise BuildError("%s: edit targets unknown file %s" % (defect["rule"], path))
        count = files[path].count(old)
        if count != 1:
            raise BuildError(
                "%s: edit in %s matched %d times, expected once: %r"
                % (defect["rule"], path, count, old)
            )
        files[path] = files[path].replace(old, new, 1)
    return files


def resolve_anchor(files: Dict[str, str], rule: str, path: str, needle: str) -> Dict[str, Any]:
    if path not in files:
        raise BuildError("%s: anchor file %s is not in the diff" % (rule, path))
    hits: List[Tuple[int, str]] = []
    for number, line in enumerate(files[path].splitlines(), start=1):
        if needle in line:
            hits.append((number, line))
    if len(hits) != 1:
        raise BuildError(
            "%s: anchor %r in %s matched %d lines, expected exactly one"
            % (rule, needle, path, len(hits))
        )
    line_number, line = hits[0]
    if not line.strip():
        raise BuildError("%s: anchor %s:%d is blank" % (rule, path, line_number))
    return {"path": path, "line": line_number, "code": line}


def build_defect(
    case_id: str,
    defect: Dict[str, Any],
    defect_files: Dict[str, str],
) -> Dict[str, Any]:
    rule = defect["rule"]
    locations = [
        resolve_anchor(defect_files, rule, path, needle)
        for path, needle in defect["anchors"]
    ]
    if not locations:
        raise BuildError("%s/%s: no anchors" % (case_id, rule))
    seen = set()
    for location in locations:
        key = (location["path"], location["line"])
        if key in seen:
            raise BuildError("%s/%s: duplicate anchor %s:%d" % (case_id, rule, *key))
        seen.add(key)
    return {
        "summary": defect["summary"],
        "locations": locations,
        "oracle": defect["oracle"],
    }


def new_file_diff(path: str, content: str) -> str:
    lines = content.splitlines()
    header = [
        "diff --git a/%s b/%s" % (path, path),
        "new file mode 100644",
        "--- /dev/null",
        "+++ b/%s" % path,
        "@@ -0,0 +1,%d @@" % len(lines),
    ]
    return "\n".join(header + ["+" + line for line in lines]) + "\n"


def write_tree(root: Path, files: Dict[str, str]) -> None:
    for relative, content in files.items():
        destination = root / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(content, encoding="utf-8")


def render_case(case: Dict[str, Any]) -> Tuple[Dict[str, Any], Dict[str, str], Dict[str, str], str, str]:
    """Validate one authoring case and render its manifest entry and diffs."""
    case_id = case["id"]
    fix_files = {path: with_newline(content) for path, content in case["files"].items()}
    if len(fix_files) != len(case["files"]):
        raise BuildError("%s: duplicate file path" % case_id)

    defect_files = dict(fix_files)
    for defect in case["defects"]:
        defect_files = apply_edits(defect_files, defect)
    if defect_files == fix_files:
        raise BuildError("%s: defect tree is identical to fix tree" % case_id)

    entries = [build_defect(case_id, defect, defect_files) for defect in case["defects"]]
    used_anchors: Dict[Tuple[str, int], str] = {}
    for defect in case["defects"]:
        for location in build_defect(case_id, defect, defect_files)["locations"]:
            key = (location["path"], location["line"])
            if key in used_anchors:
                raise BuildError(
                    "%s/%s: anchor %s:%d is shared with defect %s"
                    % (case_id, defect["rule"], key[0], key[1], used_anchors[key])
                )
            used_anchors[key] = defect["rule"]

    if not case.get("fix_summary"):
        raise BuildError("%s: missing fix_summary" % case_id)

    defect_diff = "".join(new_file_diff(path, defect_files[path]) for path in fix_files)
    fix_diff = "".join(new_file_diff(path, fix_files[path]) for path in fix_files)
    if defect_diff == fix_diff:
        raise BuildError("%s: generated diffs are identical" % case_id)

    first, *additional = entries
    entry = {
        "id": case_id,
        "title": case["title"],
        "language": case["language"],
        "category": case["category"],
        "tags": list(case["tags"]),
        "multi_file": len(fix_files) > 1,
        "files": list(fix_files),
        "defect_diff": "fixtures/%s/defect.diff" % case_id,
        "fix_diff": "fixtures/%s/fix.diff" % case_id,
        "defect": first,
        "additional_defects": additional,
        "fix_summary": case["fix_summary"],
        "negative_expectation": "no_llm_findings",
    }
    return entry, fix_files, defect_files, defect_diff, fix_diff


def build_case(case: Dict[str, Any]) -> Dict[str, Any]:
    entry, fix_files, defect_files, defect_diff, fix_diff = render_case(case)
    case_dir = FIXTURES_DIR / case["id"]
    case_dir.mkdir(parents=True, exist_ok=True)
    (case_dir / "defect.diff").write_text(defect_diff, encoding="utf-8")
    (case_dir / "fix.diff").write_text(fix_diff, encoding="utf-8")
    write_tree(SOURCES_DIR / case["id"] / "defect", defect_files)
    write_tree(SOURCES_DIR / case["id"] / "fix", fix_files)
    return entry


def build_manifest(cases: Sequence[Dict[str, Any]]) -> Dict[str, Any]:
    return {
        "schema_version": 1,
        "name": "ordnung-ai-review-production-benchmark",
        "description": (
            "Separate production-style benchmark suite of 16 synthetic PR pairs "
            "(16 defect reviews and 16 tricky-but-correct control reviews) for "
            "ordnung check --llm. Each case is cross-file, and eight cases carry "
            "two independent defects: the primary in case.defect and the second "
            "in case.additional_defects (a list of objects with the same shape). "
            "Locations are alternative anchors for one defect; anchor sets of "
            "different defects within a case are disjoint. All fixtures are new "
            "files, so every defect follows from added lines alone. Independent "
            "of benchmarks/cases.json and benchmarks/hard/cases.json."
        ),
        "scoring_unit": "case_defect_anchor",
        "match_policy": (
            "Every defect (case.defect and each entry of case.additional_defects) "
            "is a separate expected finding with its own acceptable (path, line) "
            "anchors. A finding matches a defect only when source == \"llm\" and "
            "its (path, line) equals one of that defect's anchors. At most one "
            "finding can match a given defect: the first finding at any of its "
            "anchors. Every other LLM finding counts as a false positive, "
            "including extra findings at another anchor of an already matched "
            "defect or an anchor of a different defect. Matching is "
            "path/line-only; semantic agreement is not checked."
        ),
        "negative_policy": (
            "Every fix diff is a clean negative case: any LLM finding on a fix "
            "run is a false alarm and prevents the case from counting as resolved."
        ),
        "cases": list(cases),
    }


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="compare fixtures, generated sources and cases.json with the authoring modules without writing",
    )
    args = parser.parse_args(argv)
    try:
        ids = [case["id"] for case in ALL_CASES]
        if len(ids) != len(set(ids)):
            raise BuildError("duplicate case id in authoring modules")
        rendered = [(case, *render_case(case)) for case in ALL_CASES]
        manifest = build_manifest([item[1] for item in rendered])
        manifest_text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
        if args.check:
            problems: List[str] = []
            if not MANIFEST_PATH.is_file() or MANIFEST_PATH.read_text(encoding="utf-8") != manifest_text:
                problems.append("cases.json differs from authoring modules")
            for case, entry, fix_files, defect_files, defect_diff, fix_diff in rendered:
                expected_files = {
                    FIXTURES_DIR / case["id"] / "defect.diff": defect_diff,
                    FIXTURES_DIR / case["id"] / "fix.diff": fix_diff,
                }
                for path, content in fix_files.items():
                    expected_files[SOURCES_DIR / case["id"] / "fix" / path] = content
                for path, content in defect_files.items():
                    expected_files[SOURCES_DIR / case["id"] / "defect" / path] = content
                for path, content in expected_files.items():
                    if not path.is_file() or path.read_text(encoding="utf-8") != content:
                        problems.append("out of date: %s" % path.relative_to(SUITE_ROOT))
            if problems:
                for problem in problems:
                    print(problem, file=sys.stderr)
                return 1
            print(
                "suite is up to date: %d cases, %d defects, %d diffs"
                % (len(rendered), sum(len(case["defects"]) for case, *_ in rendered), 2 * len(rendered))
            )
            return 0
        if FIXTURES_DIR.exists():
            shutil.rmtree(FIXTURES_DIR)
        if SOURCES_DIR.exists():
            shutil.rmtree(SOURCES_DIR)
        FIXTURES_DIR.mkdir(parents=True, exist_ok=True)
        for case in ALL_CASES:
            build_case(case)
        MANIFEST_PATH.write_text(manifest_text, encoding="utf-8")
        print(
            "built %d cases, %d defects"
            % (len(manifest["cases"]), sum(1 + len(c["additional_defects"]) for c in manifest["cases"]))
        )
        return 0
    except (BuildError, OSError, ValueError, KeyError) as exc:
        print("build_suite: error: %s" % exc, file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
