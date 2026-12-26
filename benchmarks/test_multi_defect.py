"""Offline tests for multi-defect cases (case.additional_defects).

Run from the repository root:

    python3 -m unittest benchmarks.test_multi_defect

No external network access is used. CLI tests run only when a real ordnung
binary is available and use the loopback-only scripted mock server.
"""

from __future__ import annotations

import contextlib
import copy
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

BENCH_DIR = Path(__file__).resolve().parent
if str(BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(BENCH_DIR))

import benchmark  # noqa: E402
import scoring  # noqa: E402


def _finding(
    path: str, line: int, rule: str = "ai.rule", source: str = "llm"
) -> Dict[str, Any]:
    return {
        "path": path,
        "line": line,
        "severity": "error",
        "rule": rule,
        "message": "Observed message.",
        "suggestion": None,
        "source": source,
    }


def _defect(
    summary: str, locations: List[Tuple[str, int, str]], rule: str
) -> Dict[str, Any]:
    return {
        "summary": summary,
        "locations": [
            {"path": path, "line": line, "code": code}
            for path, line, code in locations
        ],
        "oracle": {
            "severity": "error",
            "rule": rule,
            "message": summary + " oracle message.",
            "suggestion": "Fix it.",
        },
    }


def _two_defect_case() -> Dict[str, Any]:
    return {
        "id": "synthetic-two-defects",
        "title": "Two independent defects",
        "language": "typescript",
        "category": "async",
        "defect": _defect(
            "Primary defect summary.",
            [("src/a.ts", 3, "alpha();"), ("src/a.ts", 4, "beta();")],
            "oracle.primary",
        ),
        "additional_defects": [
            _defect(
                "Second defect summary.",
                [("src/b.ts", 7, "gamma();")],
                "oracle.second",
            )
        ],
    }


def _run_record(
    case_id: str, variant: str, findings: Optional[List[Dict[str, Any]]] = None
) -> Dict[str, Any]:
    return {
        "case_id": case_id,
        "variant": variant,
        "valid": True,
        "error_kind": None,
        "findings": findings or [],
        "runtime_ms": 10.0,
    }


def _metrics(case: Dict[str, Any], outcome: Dict[str, Any]) -> Dict[str, Any]:
    report_case = {
        "id": case["id"],
        "language": case["language"],
        "category": case["category"],
        "outcome": outcome,
    }
    runs = [
        _run_record(case["id"], "defect", outcome["matched_findings"]),
        _run_record(case["id"], "fix", outcome["fix_llm_findings"]),
    ]
    return scoring.aggregate_metrics([report_case], runs)


def build_multi_manifest(directory: Path) -> Tuple[Dict[str, Any], Path]:
    """Create a schema-v1 manifest with one multi-defect case and 9 single cases.

    The multi-defect case concatenates two existing defect/fix fixtures with
    different file paths, so both defects have independent added lines and the
    fix remains a clean control. All fixture paths are absolute inside the
    temporary manifest.
    """
    manifest = json.loads(benchmark.DEFAULT_MANIFEST.read_text(encoding="utf-8"))
    cases = copy.deepcopy(manifest["cases"])
    for case in cases:
        case["defect_diff"] = str(BENCH_DIR / case["defect_diff"])
        case["fix_diff"] = str(BENCH_DIR / case["fix_diff"])
    first = cases[0]
    donor = next(case for case in cases if case["id"] == "js-free-shipping-boundary")
    donor_paths = {loc["path"] for loc in donor["defect"]["locations"]}
    primary_paths = {loc["path"] for loc in first["defect"]["locations"]}
    if donor_paths & primary_paths:
        raise AssertionError("test fixtures must touch disjoint files")
    defect_text = (
        Path(first["defect_diff"]).read_text(encoding="utf-8")
        + Path(donor["defect_diff"]).read_text(encoding="utf-8")
    )
    fix_text = (
        Path(first["fix_diff"]).read_text(encoding="utf-8")
        + Path(donor["fix_diff"]).read_text(encoding="utf-8")
    )
    defect_file = directory / "multi-defect.diff"
    fix_file = directory / "multi-fix.diff"
    defect_file.write_text(defect_text, encoding="utf-8")
    fix_file.write_text(fix_text, encoding="utf-8")
    first["defect_diff"] = str(defect_file)
    first["fix_diff"] = str(fix_file)
    first["additional_defects"] = [copy.deepcopy(donor["defect"])]
    manifest["cases"] = cases
    path = directory / "cases.json"
    path.write_text(json.dumps(manifest), encoding="utf-8")
    return manifest, path


class MultiDefectScoringTests(unittest.TestCase):
    def test_all_defects_found_with_distinct_findings_is_exact_pair(self) -> None:
        case = _two_defect_case()
        findings = [
            _finding("src/a.ts", 4, "ai.alt"),  # alternative anchor of defect 0
            _finding("src/b.ts", 7, "ai.second"),
        ]
        outcome = scoring.score_case(case, findings, [])
        self.assertEqual(outcome["expected_defects"], 2)
        self.assertEqual(outcome["matched_count"], 2)
        self.assertEqual(outcome["missed_count"], 0)
        self.assertEqual(outcome["missed_defects"], [])
        self.assertEqual(outcome["missed_defect_details"], [])
        self.assertEqual(outcome["spurious_llm_count"], 0)
        self.assertTrue(outcome["defect_caught"])
        self.assertTrue(outcome["fix_clean"])
        self.assertTrue(outcome["resolved"])
        self.assertEqual(outcome["matched_defect_indices"], [0, 1])
        self.assertEqual(outcome["matched_anchors"][0]["anchor_kind"], "alternative")
        self.assertEqual(outcome["matched_anchors"][0]["defect_index"], 0)
        self.assertEqual(outcome["matched_anchors"][1]["anchor_kind"], "primary")
        self.assertEqual(outcome["matched_anchors"][1]["defect_index"], 1)
        self.assertEqual(
            [detail["defect_index"] for detail in outcome["matched_details"]],
            [0, 1],
        )
        self.assertEqual(
            [detail["expected_summary"] for detail in outcome["matched_details"]],
            ["Primary defect summary.", "Second defect summary."],
        )
        self.assertEqual(
            outcome["matched_details"][1]["expected_oracle_rule"], "oracle.second"
        )
        self.assertTrue(
            all(detail["matched"] for detail in outcome["defects"])
        )
        metrics = _metrics(case, outcome)
        self.assertEqual(metrics["expected_defects"], 2)
        self.assertEqual(metrics["true_positives"], 2)
        self.assertEqual(metrics["false_negatives"], 0)
        self.assertEqual(metrics["false_positives_total"], 0)
        self.assertEqual(metrics["resolved_cases"], 1)
        self.assertEqual(metrics["exact_pairs"], 1)
        self.assertEqual(metrics["recall"], 1.0)
        self.assertEqual(metrics["precision"], 1.0)

    def test_missed_defect_prevents_caught_resolved_and_exact_pair(self) -> None:
        case = _two_defect_case()
        findings = [_finding("src/a.ts", 3, "ai.primary")]
        outcome = scoring.score_case(case, findings, [])
        self.assertEqual(outcome["expected_defects"], 2)
        self.assertEqual(outcome["matched_count"], 1)
        self.assertEqual(outcome["missed_count"], 1)
        self.assertEqual(outcome["matched_defect_indices"], [0])
        self.assertEqual(outcome["missed_defect_indices"], [1])
        self.assertFalse(outcome["defect_caught"])
        self.assertTrue(outcome["fix_clean"])
        self.assertFalse(outcome["resolved"])
        self.assertEqual(len(outcome["missed_defects"]), 1)
        missed = outcome["missed_defects"][0]
        self.assertEqual(missed["index"], 1)
        self.assertEqual(missed["summary"], "Second defect summary.")
        self.assertEqual(missed["locations"], [{"path": "src/b.ts", "line": 7}])
        self.assertEqual(missed["oracle"]["rule"], "oracle.second")
        self.assertEqual(len(outcome["missed_defect_details"]), 1)
        detail = outcome["missed_defect_details"][0]
        self.assertEqual(detail["type"], "missed_defect_localization")
        self.assertEqual(detail["defect_index"], 1)
        self.assertFalse(detail["semantic_agreement_checked"])
        self.assertEqual(detail["expected_summary"], "Second defect summary.")
        self.assertEqual(detail["expected_oracle_rule"], "oracle.second")
        self.assertEqual(
            detail["expected_anchors"], [{"path": "src/b.ts", "line": 7}]
        )
        metrics = _metrics(case, outcome)
        self.assertEqual(metrics["expected_defects"], 2)
        self.assertEqual(metrics["true_positives"], 1)
        self.assertEqual(metrics["false_negatives"], 1)
        self.assertEqual(metrics["defect_cases_caught"], 0)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["exact_pairs"], 0)
        self.assertEqual(metrics["precision"], 1.0)
        self.assertEqual(metrics["recall"], 0.5)

    def test_extra_finding_on_one_defect_does_not_block_other_defects(self) -> None:
        case = _two_defect_case()
        findings = [
            _finding("src/a.ts", 3, "ai.primary"),
            _finding("src/a.ts", 4, "ai.duplicate-anchor"),
            _finding("src/b.ts", 7, "ai.second"),
        ]
        outcome = scoring.score_case(case, findings, [])
        self.assertEqual(outcome["expected_defects"], 2)
        self.assertEqual(outcome["matched_count"], 2)
        self.assertEqual(outcome["matched_defect_indices"], [0, 1])
        self.assertTrue(outcome["defect_caught"])
        self.assertTrue(outcome["resolved"])
        self.assertEqual(outcome["spurious_llm_count"], 1)
        extra = outcome["spurious_llm_details"][0]
        self.assertEqual(extra["reason"], "extra_finding_for_already_matched_defect")
        self.assertTrue(extra["at_acceptable_anchor"])
        self.assertEqual(extra["defect_index"], 0)
        self.assertFalse(extra["semantic_agreement_checked"])
        metrics = _metrics(case, outcome)
        self.assertEqual(metrics["true_positives"], 2)
        self.assertEqual(metrics["false_negatives"], 0)
        self.assertEqual(metrics["spurious_llm_findings_on_defects"], 1)
        self.assertEqual(metrics["resolved_cases"], 1)
        self.assertEqual(metrics["exact_pairs"], 0)

    def test_duplicate_and_unknown_findings_are_spurious(self) -> None:
        case = _two_defect_case()
        findings = [
            _finding("src/a.ts", 3, "ai.primary"),
            _finding("src/a.ts", 3, "ai.duplicate"),
            _finding("src/b.ts", 7, "ai.second"),
            _finding("src/a.ts", 99, "ai.noise"),
        ]
        outcome = scoring.score_case(case, findings, [])
        self.assertEqual(outcome["matched_count"], 2)
        self.assertEqual(outcome["spurious_llm_count"], 2)
        reasons = [item["reason"] for item in outcome["spurious_llm_details"]]
        self.assertEqual(
            reasons,
            [
                "extra_finding_for_already_matched_defect",
                "position_not_an_expected_anchor",
            ],
        )
        self.assertEqual(outcome["spurious_llm_details"][0]["defect_index"], 0)
        self.assertIsNone(outcome["spurious_llm_details"][1]["defect_index"])
        self.assertFalse(outcome["spurious_llm_details"][1]["at_acceptable_anchor"])

    def test_one_finding_matches_at_most_one_defect(self) -> None:
        # Hand-built overlap bypasses manifest validation: the first defect owns
        # the shared anchor and the single finding must not become two hits.
        case = _two_defect_case()
        case["additional_defects"][0]["locations"].append(
            {"path": "src/a.ts", "line": 3, "code": "alpha();"}
        )
        outcome = scoring.score_case(case, [_finding("src/a.ts", 3)], [])
        self.assertEqual(outcome["matched_count"], 1)
        self.assertEqual(outcome["matched_defect_indices"], [0])
        self.assertEqual(outcome["missed_defect_indices"], [1])
        self.assertFalse(outcome["defect_caught"])
        self.assertEqual(outcome["spurious_llm_count"], 0)

    def test_invalid_defect_run_misses_all_defects(self) -> None:
        case = _two_defect_case()
        findings = [_finding("src/a.ts", 3), _finding("src/b.ts", 7)]
        outcome = scoring.score_case(
            case, findings, [], defect_run_valid=False
        )
        self.assertEqual(outcome["expected_defects"], 2)
        self.assertEqual(outcome["matched_count"], 0)
        self.assertEqual(outcome["missed_count"], 2)
        self.assertEqual(outcome["missed_defect_indices"], [0, 1])
        self.assertEqual(len(outcome["missed_defects"]), 2)
        self.assertEqual(outcome["matched_details"], [])
        self.assertEqual(outcome["missed_defect_details"], [])
        self.assertFalse(outcome["defect_caught"])
        self.assertFalse(outcome["resolved"])
        metrics = _metrics(case, outcome)
        self.assertEqual(metrics["false_negatives"], 2)
        self.assertEqual(metrics["exact_pairs"], 0)

    def test_fix_false_alarm_prevents_exact_pair(self) -> None:
        case = _two_defect_case()
        findings = [_finding("src/a.ts", 3), _finding("src/b.ts", 7)]
        fix_alarm = _finding("src/b.ts", 7, "ai.fix-alarm")
        outcome = scoring.score_case(case, findings, [fix_alarm])
        self.assertEqual(outcome["matched_count"], 2)
        self.assertTrue(outcome["defect_caught"])
        self.assertFalse(outcome["fix_clean"])
        self.assertFalse(outcome["resolved"])
        self.assertEqual(outcome["false_alarms"], 1)
        metrics = _metrics(case, outcome)
        self.assertEqual(metrics["exact_pairs"], 0)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["false_alarms_on_fixes"], 1)

    def test_static_finding_at_defect_anchor_is_not_matched(self) -> None:
        case = _two_defect_case()
        static = _finding("src/b.ts", 7, "static.rule", source="static")
        outcome = scoring.score_case(
            case, [_finding("src/a.ts", 3), static], []
        )
        self.assertEqual(outcome["matched_count"], 1)
        self.assertEqual(outcome["missed_defect_indices"], [1])
        self.assertEqual(len(outcome["defect_non_llm_findings"]), 1)
        self.assertFalse(outcome["defect_caught"])

    def test_single_defect_case_without_additional_defects_is_unchanged(self) -> None:
        case = _two_defect_case()
        del case["additional_defects"]
        self.assertEqual(len(scoring.case_defects(case)), 1)
        self.assertEqual(
            scoring.acceptable_locations(case),
            [("src/a.ts", 3), ("src/a.ts", 4)],
        )
        outcome = scoring.score_case(case, [_finding("src/a.ts", 3)], [])
        self.assertEqual(outcome["expected_defects"], 1)
        self.assertEqual(outcome["matched_count"], 1)
        self.assertTrue(outcome["defect_caught"])
        self.assertTrue(outcome["resolved"])
        self.assertEqual(outcome["missed_defects"], [])


class MultiDefectManifestTests(unittest.TestCase):
    def setUp(self) -> None:
        self._temp = tempfile.TemporaryDirectory()
        self.dir = Path(self._temp.name)
        self.manifest, self.path = build_multi_manifest(self.dir)
        self.manifest_path = self.path

    def tearDown(self) -> None:
        self._temp.cleanup()

    def _load_manifest(self, manifest_copy: Dict[str, Any]) -> Dict[str, Any]:
        self.path.write_text(json.dumps(manifest_copy), encoding="utf-8")
        return benchmark.load_manifest(self.path)

    def test_valid_multi_defect_manifest_loads_and_exposes_all_defects(self) -> None:
        manifest = benchmark.load_manifest(self.manifest_path)
        case = manifest["cases"][0]
        self.assertEqual(len(case["additional_defects"]), 1)
        self.assertEqual(len(scoring.case_defects(case)), 2)
        self.assertEqual(len(benchmark.oracle_findings(case)), 2)
        second = benchmark.oracle_finding(case, 1)
        self.assertEqual(
            (second["path"], second["line"]),
            (
                case["additional_defects"][0]["locations"][0]["path"],
                case["additional_defects"][0]["locations"][0]["line"],
            ),
        )
        anchors = set(scoring.all_acceptable_locations(case))
        self.assertIn((second["path"], second["line"]), anchors)
        self.assertEqual(
            benchmark.oracle_finding(case)["rule"], case["defect"]["oracle"]["rule"]
        )

    def test_manifest_rejects_invalid_additional_defects(self) -> None:
        donor_location = self.manifest["cases"][0]["defect"]["locations"][0]
        mutations: List[Tuple[str, Any]] = [
            ("not-a-list", {"summary": "x"}),
            ("null-entry", [None]),
            ("empty-additional-list-entry", [{}]),
        ]
        base = copy.deepcopy(self.manifest)
        base_additional = base["cases"][0]["additional_defects"][0]

        def mutated(change: Any) -> Dict[str, Any]:
            manifest = copy.deepcopy(self.manifest)
            additional = copy.deepcopy(base_additional)
            change(additional)
            manifest["cases"][0]["additional_defects"] = [additional]
            return manifest

        cases: List[Tuple[str, Dict[str, Any]]] = []
        for name, value in mutations:
            manifest = copy.deepcopy(self.manifest)
            manifest["cases"][0]["additional_defects"] = value
            cases.append((name, manifest))
        cases.extend(
            [
                (
                    "empty-summary",
                    mutated(lambda d: d.update({"summary": ""})),
                ),
                (
                    "missing-locations",
                    mutated(lambda d: d.update({"locations": []})),
                ),
                (
                    "line-not-added",
                    mutated(
                        lambda d: d["locations"][0].update({"line": 999})
                    ),
                ),
                (
                    "wrong-code",
                    mutated(
                        lambda d: d["locations"][0].update({"code": "not there"})
                    ),
                ),
                (
                    "bool-line",
                    mutated(
                        lambda d: d["locations"][0].update({"line": True})
                    ),
                ),
                (
                    "missing-oracle-rule",
                    mutated(lambda d: d["oracle"].update({"rule": ""})),
                ),
                (
                    "bad-severity",
                    mutated(lambda d: d["oracle"].update({"severity": "fatal"})),
                ),
                (
                    "missing-oracle",
                    mutated(lambda d: d.pop("oracle")),
                ),
                (
                    "overlapping-anchor",
                    mutated(
                        lambda d: d["locations"].append(dict(donor_location))
                    ),
                ),
            ]
        )
        for name, manifest in cases:
            with self.subTest(mutation=name):
                with self.assertRaises(benchmark.BenchmarkSetupError):
                    self._load_manifest(manifest)


class MultiDefectScenarioTests(unittest.TestCase):
    def setUp(self) -> None:
        self._temp = tempfile.TemporaryDirectory()
        self.dir = Path(self._temp.name)
        self.manifest, self.path = build_multi_manifest(self.dir)
        self.case = self.manifest["cases"][0]
        self.anchors = set(scoring.all_acceptable_locations(self.case))

    def tearDown(self) -> None:
        self._temp.cleanup()

    def test_oracle_scenario_reports_all_defects_and_confirms_all_anchors(self) -> None:
        scenario = benchmark.build_scripted_scenario(
            self.case, "defect", "oracle", BENCH_DIR
        )
        findings = scenario["review_findings"]
        self.assertEqual(len(findings), 2)
        defect_findings = [
            (finding["path"], finding["line"]) for finding in findings
        ]
        self.assertEqual(
            defect_findings,
            [
                (
                    defect["locations"][0]["path"],
                    defect["locations"][0]["line"],
                )
                for defect in scoring.case_defects(self.case)
            ],
        )
        confirmed = {(path, line) for path, line in scenario["confirm_locations"]}
        self.assertEqual(confirmed, self.anchors)

    def test_noisy_scenario_avoids_all_defect_anchors_and_verifies_all(self) -> None:
        defect_scenario = benchmark.build_scripted_scenario(
            self.case, "defect", "noisy", BENCH_DIR
        )
        defect_findings = defect_scenario["review_findings"]
        self.assertEqual(len(defect_findings), 3)
        noise = defect_findings[-1]
        self.assertNotIn((noise["path"], noise["line"]), self.anchors)
        self.assertEqual(
            {(path, line) for path, line in defect_scenario["confirm_locations"]},
            self.anchors,
        )
        fix_scenario = benchmark.build_scripted_scenario(
            self.case, "fix", "noisy", BENCH_DIR
        )
        self.assertEqual(len(fix_scenario["review_findings"]), 1)
        self.assertEqual(fix_scenario["confirm_locations"], [])

    def test_oracle_does_not_require_unrelated_added_line_for_noise(self) -> None:
        diff_path = self.dir / "all-anchors.diff"
        diff_path.write_text(
            "diff --git a/src/only.js b/src/only.js\n"
            "new file mode 100644\n"
            "--- /dev/null\n"
            "+++ b/src/only.js\n"
            "@@ -0,0 +1,2 @@\n"
            "+const a = 1;\n"
            "+const b = 2;\n",
            encoding="utf-8",
        )
        case = {
            "id": "all-lines-are-anchors",
            "defect_diff": str(diff_path),
            "fix_diff": str(diff_path),
            "defect": _defect(
                "First covered line.", [("src/only.js", 1, "const a = 1;")], "oracle.one"
            ),
            "additional_defects": [
                _defect(
                    "Second covered line.",
                    [("src/only.js", 2, "const b = 2;")],
                    "oracle.two",
                )
            ],
        }
        scenario = benchmark.build_scripted_scenario(
            case, "defect", "oracle", self.dir
        )
        self.assertEqual(
            [(item["path"], item["line"]) for item in scenario["review_findings"]],
            [("src/only.js", 1), ("src/only.js", 2)],
        )
        self.assertEqual(
            {(path, line) for path, line in scenario["confirm_locations"]},
            {("src/only.js", 1), ("src/only.js", 2)},
        )
        # The noisy script still requires a free added line for its noise finding.
        with self.assertRaises(benchmark.BenchmarkSetupError):
            benchmark.build_scripted_scenario(case, "defect", "noisy", self.dir)

    def test_empty_http_error_and_malformed_scenarios_with_multiple_defects(self) -> None:
        empty = benchmark.build_scripted_scenario(
            self.case, "defect", "empty", BENCH_DIR
        )
        self.assertEqual(empty["review_findings"], [])
        self.assertEqual(empty["confirm_locations"], [])
        http = benchmark.build_scripted_scenario(
            self.case, "defect", "http-error", BENCH_DIR
        )
        self.assertEqual(http["http_status"], 503)
        malformed = benchmark.build_scripted_scenario(
            self.case, "defect", "malformed", BENCH_DIR
        )
        self.assertEqual(malformed["malformed_stage"], "review")
        self.assertEqual(len(malformed["review_findings"]), 2)


try:
    BINARY: Optional[Path] = benchmark.resolve_binary(None)
except benchmark.BenchmarkSetupError:
    BINARY = None
HAS_BINARY = BINARY is not None


@unittest.skipUnless(HAS_BINARY, "ordnung binary not built; build it or set ORDNUNG_BIN")
class MultiDefectCliIntegrationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        assert BINARY is not None
        cls._tmp = tempfile.TemporaryDirectory(prefix="ordnung-multi-defect-tests-")
        cls.tmp_path = Path(cls._tmp.name)
        cls.manifest, cls.manifest_path = build_multi_manifest(cls.tmp_path)
        cls.multi_case = cls.manifest["cases"][0]
        cls.base_text = benchmark.DEFAULT_CONFIG.read_text(encoding="utf-8")
        cls.rules = benchmark.inspect_binary(BINARY)["rules"]
        cls.verify_supported, _ = benchmark.probe_verify_support(
            BINARY,
            cls.base_text,
            cls.rules,
            benchmark.DEFAULT_GUIDE,
            "off",
        )

    @classmethod
    def tearDownClass(cls) -> None:
        cls._tmp.cleanup()

    def run_cli(self, name: str, extra: List[str]) -> Any:
        assert BINARY is not None
        report_path = self.tmp_path / (name + ".json")
        args = [
            "--ordnung",
            str(BINARY),
            "--manifest",
            str(self.manifest_path),
            "--report",
            str(report_path),
        ] + extra
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = benchmark.main(args)
        report = None
        if report_path.is_file():
            report = json.loads(report_path.read_text(encoding="utf-8"))
        return code, report, stdout.getvalue(), stderr.getvalue()

    def test_oracle_offline_reports_expected_and_matched_defects_for_all_cases(self) -> None:
        code, report, _stdout, stderr = self.run_cli("oracle", ["--script", "oracle"])
        self.assertEqual(code, 0, stderr)
        self.assertEqual(report["status"], "complete")
        cases = len(self.manifest["cases"])
        expected_defects = cases + 1  # one case has an additional defect
        metrics = report["metrics"]
        self.assertEqual(metrics["cases_total"], cases)
        self.assertEqual(metrics["runs_attempted"], cases * 2)
        self.assertEqual(metrics["expected_defects"], expected_defects)
        self.assertEqual(metrics["true_positives"], expected_defects)
        self.assertEqual(metrics["false_negatives"], 0)
        self.assertEqual(metrics["false_positives_total"], 0)
        self.assertEqual(metrics["spurious_llm_findings_on_defects"], 0)
        self.assertEqual(metrics["false_alarms_on_fixes"], 0)
        self.assertEqual(metrics["resolved_cases"], cases)
        self.assertEqual(metrics["exact_pairs"], cases)
        self.assertEqual(metrics["recall"], 1.0)
        self.assertEqual(metrics["precision"], 1.0)
        self.assertEqual(report["scoring"]["one_match_per_defect"], True)
        self.assertEqual(report["scoring"]["one_defect_per_finding"], True)

        multi_report = report["cases"][0]
        self.assertTrue(multi_report["multi_defect"])
        self.assertEqual(multi_report["defect_count"], 2)
        self.assertEqual(len(multi_report["defects"]), 2)
        self.assertEqual(
            multi_report["defects"][1]["summary"],
            self.multi_case["additional_defects"][0]["summary"],
        )
        self.assertEqual(
            multi_report["defects"][1]["oracle"]["rule"],
            self.multi_case["additional_defects"][0]["oracle"]["rule"],
        )
        outcome = multi_report["outcome"]
        self.assertEqual(outcome["expected_defects"], 2)
        self.assertEqual(outcome["matched_count"], 2)
        self.assertEqual(outcome["missed_count"], 0)
        self.assertEqual(outcome["missed_defects"], [])
        self.assertEqual(outcome["matched_defect_indices"], [0, 1])
        self.assertEqual(len(outcome["matched_findings"]), 2)
        self.assertEqual(len(outcome["matched_details"]), 2)
        self.assertTrue(all(item["matched"] for item in outcome["defects"]))
        self.assertTrue(
            all(entry["semantic_agreement_checked"] is False for entry in multi_report["manual_review"])
        )
        matched_types = [
            entry["type"]
            for entry in multi_report["manual_review"]
            if entry["type"] == "matched_defect_localization"
        ]
        self.assertEqual(len(matched_types), 2)

        single_report = report["cases"][1]
        self.assertFalse(single_report["multi_defect"])
        self.assertEqual(single_report["defect_count"], 1)
        self.assertEqual(single_report["outcome"]["expected_defects"], 1)
        self.assertEqual(single_report["outcome"]["matched_count"], 1)

    def test_empty_model_reports_each_missed_defect_separately(self) -> None:
        case_id = self.multi_case["id"]
        code, report, _stdout, stderr = self.run_cli(
            "empty-multi", ["--script", "empty", "--case", case_id]
        )
        self.assertEqual(code, 0, stderr)
        self.assertEqual(report["status"], "complete")
        metrics = report["metrics"]
        self.assertEqual(metrics["cases_total"], 1)
        self.assertEqual(metrics["expected_defects"], 2)
        self.assertEqual(metrics["true_positives"], 0)
        self.assertEqual(metrics["false_negatives"], 2)
        self.assertEqual(metrics["recall"], 0.0)
        self.assertIsNone(metrics["precision"])
        self.assertIsNone(metrics["f1"])
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["exact_pairs"], 0)
        self.assertEqual(metrics["defect_cases_caught"], 0)

        case_report = report["cases"][0]
        outcome = case_report["outcome"]
        self.assertEqual(outcome["expected_defects"], 2)
        self.assertEqual(outcome["matched_count"], 0)
        self.assertEqual(outcome["missed_count"], 2)
        self.assertEqual(outcome["missed_defect_indices"], [0, 1])
        self.assertEqual(len(outcome["missed_defects"]), 2)
        self.assertEqual(
            [item["summary"] for item in outcome["missed_defects"]],
            [
                self.multi_case["defect"]["summary"],
                self.multi_case["additional_defects"][0]["summary"],
            ],
        )
        self.assertEqual(
            [item["index"] for item in outcome["missed_defects"]], [0, 1]
        )
        missed_details = outcome["missed_defect_details"]
        self.assertEqual(len(missed_details), 2)
        self.assertTrue(
            all(
                entry["type"] == "missed_defect_localization"
                and entry["semantic_agreement_checked"] is False
                for entry in missed_details
            )
        )
        self.assertEqual(
            [entry["defect_index"] for entry in missed_details], [0, 1]
        )
        self.assertTrue(
            all(
                entry["type"] == "missed_defect_localization"
                for entry in case_report["manual_review"]
            )
        )
        self.assertEqual(
            report["scoring"]["manual_review_entries_by_type"],
            {"missed_defect_localization": 2},
        )

    def test_noisy_multi_defect_without_verify_exposes_extra_and_false_alarm(self) -> None:
        if not self.verify_supported:
            self.skipTest("installed ordnung does not support [llm] verify=false")
        case_id = self.multi_case["id"]
        code, report, _stdout, stderr = self.run_cli(
            "noisy-multi-off",
            ["--script", "noisy", "--verify", "off", "--case", case_id],
        )
        self.assertEqual(code, 0, stderr)
        metrics = report["metrics"]
        self.assertEqual(metrics["expected_defects"], 2)
        self.assertEqual(metrics["true_positives"], 2)
        self.assertEqual(metrics["false_negatives"], 0)
        self.assertEqual(metrics["spurious_llm_findings_on_defects"], 1)
        self.assertEqual(metrics["false_alarms_on_fixes"], 1)
        self.assertEqual(metrics["false_positives_total"], 2)
        self.assertEqual(metrics["precision"], 0.5)
        self.assertEqual(metrics["recall"], 1.0)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["exact_pairs"], 0)
        outcome = report["cases"][0]["outcome"]
        self.assertTrue(outcome["defect_caught"])
        self.assertTrue(outcome["resolved"] is False)
        self.assertEqual(outcome["spurious_llm_count"], 1)

    def test_noisy_multi_defect_with_verify_confirms_every_defect_and_drops_noise(self) -> None:
        if not self.verify_supported:
            self.skipTest("installed ordnung does not support [llm] verify setting")
        case_id = self.multi_case["id"]
        code, report, _stdout, stderr = self.run_cli(
            "noisy-multi-on",
            ["--script", "noisy", "--verify", "on", "--case", case_id],
        )
        self.assertEqual(code, 0, stderr)
        metrics = report["metrics"]
        self.assertEqual(metrics["expected_defects"], 2)
        self.assertEqual(metrics["true_positives"], 2)
        self.assertEqual(metrics["false_negatives"], 0)
        self.assertEqual(metrics["spurious_llm_findings_on_defects"], 0)
        self.assertEqual(metrics["false_alarms_on_fixes"], 0)
        self.assertEqual(metrics["false_positives_total"], 0)
        self.assertEqual(metrics["resolved_cases"], 1)
        self.assertEqual(metrics["exact_pairs"], 1)
        self.assertEqual(metrics["precision"], 1.0)
        self.assertEqual(metrics["recall"], 1.0)
        defect_run = report["cases"][0]["runs"]["defect"]
        self.assertEqual(defect_run["stage_sequence"], ["review", "verify"])
        verify_record = defect_run["http_requests"][-1]
        self.assertEqual(verify_record["candidate_count"], 3)
        self.assertEqual(len(verify_record["confirmed_ids"]), 2)
        self.assertEqual(len(verify_record["refuted_ids"]), 1)
        fix_run = report["cases"][0]["runs"]["fix"]
        self.assertEqual(fix_run["stage_sequence"], ["review", "verify"])
        self.assertEqual(fix_run["http_requests"][-1]["candidate_count"], 1)


if __name__ == "__main__":
    unittest.main()
