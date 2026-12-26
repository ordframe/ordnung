"""Offline unit and CLI integration tests for the ordnung AI-review benchmark.

Run from the repository root:

    python3 -m unittest discover -s benchmarks -p 'test_*.py'

No external network access is used. CLI tests use the real ordnung binary if
one is available (ORDNUNG_BIN, PATH, target/release, target/debug) and the
loopback-only scripted mock server; otherwise they are skipped with a reason.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Dict, List, Optional
from unittest import mock

BENCH_DIR = Path(__file__).resolve().parent
if str(BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(BENCH_DIR))

import benchmark  # noqa: E402
import mock_api  # noqa: E402
import scoring  # noqa: E402


MANIFEST = benchmark.load_manifest(benchmark.DEFAULT_MANIFEST)
CASES = {case["id"]: case for case in MANIFEST["cases"]}

try:
    BINARY: Optional[Path] = benchmark.resolve_binary(None)
except benchmark.BenchmarkSetupError:
    BINARY = None
HAS_BINARY = BINARY is not None


def _llm_finding(
    case: Dict[str, Any],
    location_index: int = 0,
    *,
    source: str = "llm",
    rule: str = "ai.scripted-rule",
    message: str = "Observed scripted message.",
) -> Dict[str, Any]:
    location = case["defect"]["locations"][location_index]
    return {
        "path": location["path"],
        "line": int(location["line"]),
        "severity": "error",
        "rule": rule,
        "message": message,
        "suggestion": None,
        "source": source,
    }


def _run_record(
    case_id: str,
    variant: str,
    *,
    valid: bool = True,
    error_kind: Optional[str] = None,
    findings: Optional[List[Dict[str, Any]]] = None,
    runtime_ms: float = 10.0,
) -> Dict[str, Any]:
    return {
        "case_id": case_id,
        "variant": variant,
        "valid": valid,
        "error_kind": error_kind,
        "findings": findings or [],
        "runtime_ms": runtime_ms,
    }


def _case_report(case: Dict[str, Any], outcome: Dict[str, Any]) -> Dict[str, Any]:
    return {
        "id": case["id"],
        "language": case["language"],
        "category": case["category"],
        "outcome": outcome,
    }


class ManifestTests(unittest.TestCase):
    def test_at_least_ten_pairs_cover_languages_categories_and_multi_file(self) -> None:
        cases = MANIFEST["cases"]
        self.assertGreaterEqual(len(cases), 10)
        self.assertEqual(len({case["id"] for case in cases}), len(cases))
        self.assertEqual(
            {case["language"] for case in cases},
            {"typescript", "javascript", "php", "rust"},
        )
        self.assertTrue(
            {"async", "callers", "state", "boundary"}.issubset(
                {case["category"] for case in cases}
            )
        )
        for language in ("typescript", "javascript", "php", "rust"):
            self.assertGreaterEqual(
                sum(1 for case in cases if case["language"] == language), 2
            )
        self.assertGreaterEqual(sum(1 for case in cases if case["multi_file"]), 2)
        self.assertIn("At most one LLM finding", MANIFEST["match_policy"])
        self.assertIn("localization only", MANIFEST["match_policy"])
        self.assertIn("semantic agreement is not checked", MANIFEST["match_policy"])
        self.assertTrue(
            any(len(case["defect"]["locations"]) > 1 for case in cases),
            "at least one case should document alternative acceptable anchors",
        )

    def test_every_pair_has_distinct_defect_fix_diffs_and_valid_anchors(self) -> None:
        for case in MANIFEST["cases"]:
            with self.subTest(case=case["id"]):
                defect_text = (BENCH_DIR / case["defect_diff"]).read_text(encoding="utf-8")
                fix_text = (BENCH_DIR / case["fix_diff"]).read_text(encoding="utf-8")
                self.assertNotEqual(defect_text, fix_text)
                defect_added = benchmark.parse_added_lines(defect_text)
                fix_added = benchmark.parse_added_lines(fix_text)
                self.assertTrue(any(defect_added.values()))
                self.assertTrue(any(fix_added.values()))
                self.assertEqual(case["negative_expectation"], "no_llm_findings")
                anchors = [
                    (loc["path"], int(loc["line"]))
                    for loc in case["defect"]["locations"]
                ]
                self.assertEqual(len(anchors), len(set(anchors)))
                for path, line in anchors:
                    self.assertIn(path, defect_added)
                    self.assertIn(line, defect_added[path])
                # Every acceptable anchor must point at added text in the defect diff,
                # and the oracle must use the documented primary anchor.
                oracle = benchmark.oracle_finding(case)
                self.assertEqual(
                    (oracle["path"], oracle["line"]), anchors[0]
                )
                self.assertIn(oracle["severity"], scoring.SEVERITIES)
                self.assertTrue(oracle["rule"])
                self.assertTrue(oracle["message"])

    def test_manifest_rejects_fewer_than_ten_cases(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            manifest = json.loads(
                benchmark.DEFAULT_MANIFEST.read_text(encoding="utf-8")
            )
            manifest["cases"] = manifest["cases"][:9]
            path = Path(temp) / "cases.json"
            path.write_text(json.dumps(manifest), encoding="utf-8")
            with self.assertRaises(benchmark.BenchmarkSetupError):
                benchmark.load_manifest(path)

    def test_checked_in_config_disables_all_known_rules_without_context_bytes(self) -> None:
        text = benchmark.DEFAULT_CONFIG.read_text(encoding="utf-8")
        self.assertNotRegex(text, r"(?m)^\s*context_bytes\s*=")
        for rule in binary_static_rules_if_available():
            self.assertIn('"%s" = "off"' % rule, text)
        self.assertIn('standards_file = "ORDNUNG.md"', text)
        self.assertNotRegex(text, r"(?m)^\s*verify\s*=")


def binary_static_rules_if_available() -> List[str]:
    if not HAS_BINARY or BINARY is None:
        text = benchmark.DEFAULT_CONFIG.read_text(encoding="utf-8")
        return re.findall(r'(?m)^"([^"]+)"\s*=\s*"off"', text)
    return benchmark.inspect_binary(BINARY)["rules"]


class ConfigCompositionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.base = benchmark.DEFAULT_CONFIG.read_text(encoding="utf-8")
        self.rules = binary_static_rules_if_available()

    def test_default_verify_is_omitted_and_overrides_are_applied(self) -> None:
        rendered = benchmark.compose_runtime_config(
            self.base,
            self.rules,
            {
                "base_url": "http://127.0.0.1:12345/v1",
                "model": "scripted-offline-oracle",
                "api_key_env": "",
            },
            "default",
        )
        self.assertNotRegex(rendered, r"(?m)^\s*verify\s*=")
        self.assertIn('base_url = "http://127.0.0.1:12345/v1"', rendered)
        self.assertIn('model = "scripted-offline-oracle"', rendered)
        self.assertNotIn("http://127.0.0.1:9/v1", rendered)
        self.assertNotRegex(rendered, r"(?m)^\s*context_bytes\s*=")
        for rule in self.rules:
            self.assertIn('"%s" = "off"' % rule, rendered)

    def test_verify_on_and_off_emit_exactly_one_setting(self) -> None:
        overrides = {
            "base_url": "http://127.0.0.1:12345/v1",
            "model": "m",
            "api_key_env": "",
        }
        for mode, literal in (("on", "true"), ("off", "false")):
            with self.subTest(mode=mode):
                rendered = benchmark.compose_runtime_config(
                    self.base, self.rules, overrides, mode
                )
                matches = re.findall(r"(?m)^\s*verify\s*=\s*(\w+)\s*$", rendered)
                self.assertEqual(matches, [literal])
                self.assertEqual(len(re.findall(r"(?m)^\[llm\]$", rendered)), 1)

    def test_unknown_future_rules_are_inserted_as_off_before_llm(self) -> None:
        rendered = benchmark.compose_runtime_config(
            self.base,
            self.rules + ["future.no-new-rule"],
            {
                "base_url": "http://127.0.0.1:12345/v1",
                "model": "m",
                "api_key_env": "",
            },
            "default",
        )
        inserted = rendered.index('"future.no-new-rule" = "off"')
        self.assertLess(inserted, re.search(r"(?m)^\[llm\]$", rendered).start())
        self.assertGreater(inserted, re.search(r"(?m)^\[rules\]$", rendered).start())

    def test_context_bytes_is_rejected_in_template_and_rendering(self) -> None:
        with self.assertRaises(benchmark.BenchmarkSetupError):
            benchmark.compose_runtime_config(
                self.base + "context_bytes = 512\n",
                self.rules,
                {},
                "default",
            )
        with self.assertRaises(benchmark.BenchmarkSetupError):
            benchmark.compose_runtime_config(
                self.base,
                self.rules,
                {"context_bytes": 512},
                "default",
            )

    def test_verify_key_in_template_is_removed_for_default(self) -> None:
        with_verify = self.base + "verify = false\n"
        rendered = benchmark.compose_runtime_config(
            with_verify,
            self.rules,
            {"base_url": "http://127.0.0.1:9/v1"},
            "default",
        )
        self.assertNotRegex(rendered, r"(?m)^\s*verify\s*=")
        rendered_off = benchmark.compose_runtime_config(
            with_verify,
            self.rules,
            {"base_url": "http://127.0.0.1:9/v1"},
            "off",
        )
        self.assertEqual(
            re.findall(r"(?m)^\s*verify\s*=\s*(\w+)\s*$", rendered_off),
            ["false"],
        )


class LiveApprovalTests(unittest.TestCase):
    def parse(self, argv: List[str]) -> Any:
        return benchmark.build_parser().parse_args(argv)

    def test_live_requires_explicit_approval_and_validates_before_any_call(self) -> None:
        args = self.parse(
            [
                "--live",
                "--base-url",
                "https://model.example.invalid/v1",
                "--model",
                "demo-model",
                "--api-key-env",
                "ORDNUNG_BENCH_TEST_UNSET",
            ]
        )
        with self.assertRaises(benchmark.BenchmarkSetupError) as ctx:
            benchmark.validate_live_options(args)
        self.assertIn("approve-external-api", str(ctx.exception))

    def test_approval_flag_is_not_valid_in_offline_mode(self) -> None:
        with self.assertRaises(benchmark.BenchmarkSetupError):
            benchmark.validate_live_options(self.parse(["--approve-external-api"]))

    def test_live_requires_https_except_loopback(self) -> None:
        with mock.patch.dict(os.environ, {"ORDNUNG_BENCH_TEST_KEY": "dummy"}, clear=False):
            args = self.parse(
                [
                    "--live",
                    "--approve-external-api",
                    "--base-url",
                    "http://model.example.invalid/v1",
                    "--model",
                    "demo-model",
                    "--api-key-env",
                    "ORDNUNG_BENCH_TEST_KEY",
                ]
            )
            with self.assertRaises(benchmark.BenchmarkSetupError) as ctx:
                benchmark.validate_live_options(args)
            self.assertIn("https", str(ctx.exception))
            args = self.parse(
                [
                    "--live",
                    "--approve-external-api",
                    "--base-url",
                    "http://127.0.0.1:11434/v1",
                    "--model",
                    "local-model",
                    "--api-key-env",
                    "",
                ]
            )
            live = benchmark.validate_live_options(args)
            self.assertTrue(live["loopback"])
            self.assertEqual(live["api_key_env"], "")

    def test_missing_api_key_environment_variable_is_a_setup_error_without_secret(self) -> None:
        env_name = "ORDNUNG_BENCH_TEST_DEFINITELY_UNSET"
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop(env_name, None)
            args = self.parse(
                [
                    "--live",
                    "--approve-external-api",
                    "--base-url",
                    "https://model.example.invalid/v1",
                    "--model",
                    "demo-model",
                    "--api-key-env",
                    env_name,
                ]
            )
            with self.assertRaises(benchmark.BenchmarkSetupError) as ctx:
                benchmark.validate_live_options(args)
            self.assertIn(env_name, str(ctx.exception))
        with mock.patch.dict(os.environ, {env_name: "super-secret-test-value"}, clear=False):
            live = benchmark.validate_live_options(args)
            self.assertNotIn("super-secret-test-value", json.dumps(live))
            self.assertNotIn("super-secret-test-value", repr(live))


class ScoringTests(unittest.TestCase):
    def test_alternative_anchors_cannot_create_multiple_true_positives(self) -> None:
        case = CASES["ts-unit-contract-caller"]
        self.assertGreaterEqual(len(case["defect"]["locations"]), 2)
        findings = [
            _llm_finding(case, 0, message="First claim at primary anchor."),
            _llm_finding(case, 1, message="Extra claim at alternative anchor."),
        ]
        outcome = scoring.score_case(case, findings, [])
        self.assertEqual(outcome["matched_count"], 1)
        self.assertEqual(outcome["spurious_llm_count"], 1)
        self.assertEqual(outcome["matched_anchor"]["anchor_kind"], "primary")
        self.assertEqual(len(outcome["matched_details"]), 1)
        self.assertEqual(outcome["spurious_llm_details"][0]["reason"], "extra_finding_for_already_matched_defect")
        self.assertTrue(outcome["spurious_llm_details"][0]["at_acceptable_anchor"])
        self.assertTrue(outcome["defect_caught"])
        self.assertTrue(outcome["fix_clean"])
        self.assertTrue(outcome["resolved"])

        report_case = _case_report(case, outcome)
        run_reports = [
            _run_record(case["id"], "defect", findings=findings),
            _run_record(case["id"], "fix", findings=[]),
        ]
        metrics = scoring.aggregate_metrics([report_case], run_reports)
        self.assertEqual(metrics["true_positives"], 1)
        self.assertEqual(metrics["false_negatives"], 0)
        self.assertEqual(metrics["false_positives_total"], 1)
        self.assertEqual(metrics["spurious_llm_findings_on_defects"], 1)
        self.assertEqual(metrics["precision"], 0.5)
        self.assertEqual(metrics["recall"], 1.0)

    def test_alternative_anchor_can_match_first_but_primary_is_then_extra(self) -> None:
        case = CASES["ts-unit-contract-caller"]
        findings = [_llm_finding(case, 1), _llm_finding(case, 0)]
        outcome = scoring.score_case(case, findings, [])
        self.assertEqual(outcome["matched_count"], 1)
        self.assertEqual(outcome["matched_anchor"]["anchor_kind"], "alternative")
        self.assertEqual(outcome["spurious_llm_count"], 1)
        self.assertEqual(
            outcome["spurious_llm_details"][0]["reason"],
            "extra_finding_for_already_matched_defect",
        )

    def test_duplicate_finding_at_same_anchor_is_spurious(self) -> None:
        case = CASES["ts-refund-missing-await"]
        findings = [
            _llm_finding(case, 0, rule="ai.first", message="First."),
            _llm_finding(case, 0, rule="ai.second", message="Second at same line."),
        ]
        outcome = scoring.score_case(case, findings, [])
        self.assertEqual(outcome["matched_count"], 1)
        self.assertEqual(outcome["spurious_llm_count"], 1)
        self.assertEqual(outcome["matched_anchor"]["anchor_kind"], "primary")

    def test_matching_is_localization_only_and_keeps_manual_review_reasons(self) -> None:
        case = CASES["ts-refund-missing-await"]
        # Completely unrelated text at the right location still matches: this
        # is why the report labels matching as localization-only and preserves
        # expected/observed text for manual review.
        unrelated = _llm_finding(
            case,
            0,
            rule="ai.totally-different-claim",
            message="Unrelated claim about variable naming.",
        )
        outcome = scoring.score_case(case, [unrelated], [])
        self.assertEqual(outcome["matched_count"], 1)
        self.assertFalse(outcome["semantic_agreement_checked"])
        self.assertEqual(outcome["match_basis"], "path_line_localization_only")
        detail = outcome["matched_details"][0]
        self.assertEqual(detail["type"], "matched_defect_localization")
        self.assertFalse(detail["semantic_agreement_checked"])
        self.assertEqual(detail["observed_rule"], "ai.totally-different-claim")
        self.assertIn("does not verify", detail["manual_review_note"])
        self.assertEqual(detail["expected_oracle_rule"], case["defect"]["oracle"]["rule"])
        self.assertEqual(detail["observed_message"], "Unrelated claim about variable naming.")
        self.assertTrue(detail["expected_summary"])

    def test_static_finding_at_expected_location_is_not_a_true_positive(self) -> None:
        case = CASES["ts-shared-empty-cart"]
        static_at_anchor = _llm_finding(case, 0, source="static", rule="js.no-debugger")
        llm_elsewhere = _llm_finding(case, 0, rule="ai.noise")
        llm_elsewhere["line"] = 1
        outcome = scoring.score_case(case, [static_at_anchor, llm_elsewhere], [])
        self.assertEqual(outcome["matched_count"], 0)
        self.assertFalse(outcome["defect_caught"])
        self.assertEqual(outcome["spurious_llm_count"], 1)
        self.assertEqual(len(outcome["defect_non_llm_findings"]), 1)
        self.assertFalse(outcome["resolved"])
        run_reports = [
            _run_record(case["id"], "defect", findings=[static_at_anchor, llm_elsewhere]),
            _run_record(case["id"], "fix", findings=[]),
        ]
        metrics = scoring.aggregate_metrics([_case_report(case, outcome)], run_reports)
        self.assertEqual(metrics["static_findings_seen"], 1)
        self.assertEqual(metrics["llm_findings_scored"], 1)
        self.assertEqual(metrics["true_positives"], 0)
        self.assertEqual(metrics["false_negatives"], 1)
        self.assertEqual(metrics["recall"], 0.0)
        self.assertEqual(metrics["precision"], 0.0)

    def test_exact_pair_requires_one_match_and_no_extra_output(self) -> None:
        case = CASES["php-negative-refund"]
        hit = _llm_finding(case, 0)
        for defect, fix, valid, expected in (
            ([hit], [], True, 1),
            ([hit, hit], [], True, 0),
            ([hit], [hit], True, 0),
            ([], [], True, 0),
            ([hit], [], False, 0),
        ):
            with self.subTest(defect=defect, fix=fix, valid=valid):
                result = scoring.score_case(case, defect, fix, fix_run_valid=valid)
                metrics = scoring.aggregate_metrics([_case_report(case, result)], [])
                self.assertEqual(metrics["exact_pairs"], expected)

    def test_false_alarm_on_clean_fix_prevents_resolved_case(self) -> None:
        case = CASES["php-negative-refund"]
        defect_finding = _llm_finding(case, 0)
        fix = case["fix_diff"]
        fix_added = benchmark.parse_added_lines((BENCH_DIR / fix).read_text(encoding="utf-8"))
        fix_path = next(iter(fix_added))
        fix_line = sorted(fix_added[fix_path])[0]
        false_alarm = {
            "path": fix_path,
            "line": fix_line,
            "severity": "info",
            "rule": "ai.false-alarm",
            "message": "Unrelated style complaint on the fixed code.",
            "suggestion": None,
            "source": "llm",
        }
        outcome = scoring.score_case(case, [defect_finding], [false_alarm])
        self.assertEqual(outcome["matched_count"], 1)
        self.assertEqual(outcome["false_alarms"], 1)
        self.assertFalse(outcome["fix_clean"])
        self.assertFalse(outcome["resolved"])
        detail = outcome["fix_false_alarm_details"][0]
        self.assertEqual(detail["type"], "false_alarm_on_clean_fix")
        self.assertEqual(detail["observed_rule"], "ai.false-alarm")
        self.assertIn("counts as a false alarm", detail["manual_review_note"])
        metrics = scoring.aggregate_metrics(
            [_case_report(case, outcome)],
            [
                _run_record(case["id"], "defect", findings=[defect_finding]),
                _run_record(case["id"], "fix", findings=[false_alarm]),
            ],
        )
        self.assertEqual(metrics["true_positives"], 1)
        self.assertEqual(metrics["false_alarms_on_fixes"], 1)
        self.assertEqual(metrics["cases_with_false_alarms"], 1)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["precision"], 0.5)
        self.assertEqual(metrics["recall"], 1.0)

    def test_empty_predictions_have_undefined_precision_not_perfect_precision(self) -> None:
        case = CASES["js-free-shipping-boundary"]
        outcome = scoring.score_case(case, [], [])
        self.assertEqual(outcome["matched_count"], 0)
        self.assertFalse(outcome["defect_caught"])
        self.assertTrue(outcome["fix_clean"])
        self.assertFalse(outcome["resolved"])
        metrics = scoring.aggregate_metrics(
            [_case_report(case, outcome)],
            [_run_record(case["id"], "defect"), _run_record(case["id"], "fix")],
        )
        self.assertEqual(metrics["expected_defects"], 1)
        self.assertEqual(metrics["true_positives"], 0)
        self.assertEqual(metrics["false_negatives"], 1)
        self.assertIsNone(metrics["precision"])
        self.assertEqual(metrics["recall"], 0.0)
        self.assertIsNone(metrics["f1"])
        self.assertEqual(metrics["resolved_cases"], 0)

    def test_invalid_runs_cannot_count_as_caught_or_clean(self) -> None:
        case = CASES["rs-ignored-ledger-result"]
        outcome = scoring.score_case(
            case, [], [], defect_run_valid=False, fix_run_valid=False
        )
        self.assertEqual(outcome["matched_count"], 0)
        self.assertFalse(outcome["defect_caught"])
        self.assertFalse(outcome["fix_clean"])
        self.assertFalse(outcome["resolved"])
        outcome_with_finding = scoring.score_case(
            case,
            [_llm_finding(case, 0)],
            [],
            defect_run_valid=False,
            fix_run_valid=False,
        )
        self.assertEqual(outcome_with_finding["matched_count"], 0)
        self.assertFalse(outcome_with_finding["defect_caught"])
        runs = [
            _run_record(
                case["id"],
                "defect",
                valid=False,
                error_kind="operational_error",
                findings=[],
            ),
            _run_record(
                case["id"],
                "fix",
                valid=False,
                error_kind="operational_error",
                findings=[],
            ),
        ]
        metrics = scoring.aggregate_metrics([_case_report(case, outcome)], runs)
        self.assertEqual(metrics["operational_errors"], 2)
        self.assertEqual(metrics["runs_valid"], 0)
        self.assertEqual(metrics["fix_cases_clean"], 0)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["recall"], 0.0)
        self.assertIsNone(metrics["precision"])

    def test_breakdown_and_runtime_summary(self) -> None:
        case = CASES["js-expire-holds-splice"]
        outcome = scoring.score_case(case, [_llm_finding(case, 0)], [])
        report_case = _case_report(case, outcome)
        by_language = scoring.breakdown_by([report_case], "language")
        self.assertEqual(by_language["javascript"]["true_positives"], 1)
        self.assertEqual(by_language["javascript"]["precision"], 1.0)
        by_category = scoring.breakdown_by([report_case], "category")
        self.assertEqual(by_category["state"]["resolved_cases"], 1)
        runs = [
            _run_record("a", "defect", runtime_ms=10.0),
            _run_record("a", "fix", runtime_ms=30.0),
            _run_record("b", "defect", runtime_ms=20.0),
            _run_record("b", "fix", runtime_ms=40.0),
        ]
        runtime = scoring.summarize_runtime(runs)
        self.assertAlmostEqual(runtime["ordnung_process_seconds_total"], 0.1)
        self.assertAlmostEqual(runtime["ordnung_process_ms_median"], 25.0)
        self.assertAlmostEqual(runtime["ordnung_process_ms_p95"], 40.0)
        self.assertEqual(runtime["timed_runs"], 4)

    def test_validate_findings_is_strict(self) -> None:
        good = {
            "path": "a.ts",
            "line": 1,
            "severity": "warning",
            "rule": "ai.x",
            "message": "m",
            "suggestion": None,
            "source": "llm",
        }
        self.assertEqual(len(scoring.validate_findings([good])), 1)
        for mutation in (
            {"line": True},
            {"line": -1},
            {"severity": "fatal"},
            {"source": "model"},
            {"message": ""},
            {"suggestion": 3},
        ):
            broken = dict(good)
            broken.update(mutation)
            with self.subTest(mutation=mutation):
                with self.assertRaises(ValueError):
                    scoring.validate_findings([broken])
        with self.assertRaises(ValueError):
            scoring.validate_findings({"findings": []})


class MockServerTests(unittest.TestCase):
    @staticmethod
    def _post(url: str, payload: Dict[str, Any]) -> Any:
        data = json.dumps(payload).encode("utf-8")
        request = urllib.request.Request(
            url,
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        # Never use a system proxy for loopback mock traffic in tests.
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(request, timeout=5) as response:
                return response.status, json.loads(response.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            return exc.code, json.loads(exc.read().decode("utf-8"))

    @staticmethod
    def _review_request() -> Dict[str, Any]:
        user = json.dumps({"files": [{"path": "src/a.ts", "added_lines": [{"line": 1, "text": "x"}]}]})
        return {
            "model": "m",
            "messages": [
                {"role": "system", "content": "Du bist ein strenger Code-Reviewer."},
                {"role": "user", "content": user},
            ],
        }

    @staticmethod
    def _verify_request(candidates: List[Dict[str, Any]]) -> Dict[str, Any]:
        user = json.dumps({"files": [], "candidates": candidates})
        return {
            "model": "m",
            "messages": [
                {"role": "system", "content": "Du bist ein unabhängiger, kritischer Gegenprüfer."},
                {"role": "user", "content": user},
            ],
        }

    def test_review_and_verify_stages_are_classified_and_answered(self) -> None:
        with mock_api.ScriptedModelServer() as server:
            self.assertTrue(server.base_url.startswith("http://127.0.0.1:"))
            finding = {
                "path": "src/a.ts",
                "line": 1,
                "severity": "warning",
                "rule": "ai.missing-await",
                "message": "missing await",
                "suggestion": None,
            }
            noise = dict(finding)
            noise.update({"line": 2, "rule": "ai.noise", "message": "style"})
            server.set_scenario(
                {
                    "review_findings": [finding, noise],
                    "confirm_locations": [["src/a.ts", 1]],
                }
            )
            status, envelope = self._post(
                server.base_url + "/chat/completions", self._review_request()
            )
            self.assertEqual(status, 200)
            content = json.loads(envelope["choices"][0]["message"]["content"])
            self.assertEqual(len(content["findings"]), 2)
            self.assertEqual(server.snapshot_requests()[0]["stage"], "review")

            status, envelope = self._post(
                server.base_url + "/chat/completions",
                self._verify_request(
                    [
                        {"id": 1, "path": "src/a.ts", "line": 1, "rule": "ai.missing-await"},
                        {"id": 2, "path": "src/a.ts", "line": 2, "rule": "ai.noise"},
                    ]
                ),
            )
            self.assertEqual(status, 200)
            content = json.loads(envelope["choices"][0]["message"]["content"])
            verdicts = {item["id"]: item["verdict"] for item in content["verdicts"]}
            self.assertEqual(verdicts, {1: "confirmed", 2: "refuted"})
            records = server.snapshot_requests()
            self.assertEqual([record["stage"] for record in records], ["review", "verify"])
            verify_record = records[-1]
            self.assertEqual(verify_record["stage"], "verify")
            self.assertEqual(verify_record["candidate_ids"], [1, 2])

    def test_http_error_and_malformed_response_modes(self) -> None:
        with mock_api.ScriptedModelServer() as server:
            server.set_scenario({"http_status": 503})
            status, body = self._post(server.base_url + "/chat/completions", self._review_request())
            self.assertEqual(status, 503)
            self.assertIn("error", body)
            record = server.snapshot_requests()[0]
            self.assertEqual(record["response_kind"], "http_error")
            self.assertEqual(record["stage"], "review")

            server.set_scenario({"malformed_stage": "review", "review_findings": []})
            status, envelope = self._post(server.base_url + "/chat/completions", self._review_request())
            self.assertEqual(status, 200)
            content = envelope["choices"][0]["message"]["content"]
            with self.assertRaises(ValueError):
                json.loads(content)
            self.assertEqual(server.snapshot_requests()[0]["response_kind"], "malformed")


@unittest.skipUnless(HAS_BINARY, "ordnung binary not built; build it or set ORDNUNG_BIN")
class CliIntegrationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        assert BINARY is not None
        cls.tmp = tempfile.TemporaryDirectory(prefix="ordnung-benchmark-tests-")
        cls.tmp_path = Path(cls.tmp.name)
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
        cls.tmp.cleanup()

    def run_cli(self, name: str, extra: List[str]) -> Any:
        assert BINARY is not None
        report_path = self.tmp_path / (name + ".json")
        args = ["--ordnung", str(BINARY), "--report", str(report_path)] + extra
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = benchmark.main(args)
        report = None
        if report_path.is_file():
            report = json.loads(report_path.read_text(encoding="utf-8"))
        return code, report, stdout.getvalue(), stderr.getvalue()

    def test_oracle_full_benchmark_has_machine_readable_metrics_and_manual_review(self) -> None:
        code, report, stdout, stderr = self.run_cli("oracle-default", [])
        self.assertEqual(code, 0, stderr)
        self.assertEqual(report["status"], "complete")
        self.assertEqual(report["exit_code"], 0)
        self.assertTrue(report["metrics"]["valid"])
        self.assertEqual(report["metrics"]["cases_total"], len(MANIFEST["cases"]))
        self.assertEqual(report["metrics"]["runs_attempted"], len(MANIFEST["cases"]) * 2)
        self.assertEqual(report["metrics"]["true_positives"], len(MANIFEST["cases"]))
        self.assertEqual(report["metrics"]["false_negatives"], 0)
        self.assertEqual(report["metrics"]["false_positives_total"], 0)
        self.assertEqual(report["metrics"]["recall"], 1.0)
        self.assertEqual(report["metrics"]["precision"], 1.0)
        self.assertEqual(report["metrics"]["false_alarms_on_fixes"], 0)
        self.assertEqual(report["metrics"]["resolved_cases"], len(MANIFEST["cases"]))
        self.assertEqual(report["metrics"]["operational_errors"], 0)
        self.assertEqual(report["metrics"]["static_findings_seen"], 0)
        self.assertEqual(report["metrics"]["repro_findings_seen"], 0)
        self.assertFalse(report["mode"]["model_quality_measured"])
        self.assertEqual(report["mode"]["kind"], "offline")
        self.assertFalse(report["config"]["context_bytes_configured"])
        self.assertNotIn("context_bytes", report["config"]["llm"])
        self.assertEqual(report["scoring"]["match_basis"], "path_line_localization_only")
        self.assertFalse(report["scoring"]["semantic_agreement_checked"])
        self.assertTrue(report["scoring"]["one_match_per_defect"])
        self.assertEqual(len(report["cases"]), len(MANIFEST["cases"]))
        self.assertTrue(all(case["manual_review"] for case in report["cases"]))
        self.assertTrue(
            all(
                entry["semantic_agreement_checked"] is False
                for case in report["cases"]
                for entry in case["manual_review"]
            )
        )
        self.assertGreater(report["runtime"]["ordnung_process_seconds_total"], 0.0)
        self.assertEqual(report["runtime"]["timed_runs"], len(MANIFEST["cases"]) * 2)
        self.assertIsNone(report["quality_gate"]["passed"])
        self.assertEqual(report["verification"]["review_requests"], len(MANIFEST["cases"]) * 2)
        if self.verify_supported:
            # Default config omits verify, so the binary default (two-stage) applies.
            self.assertEqual(report["verification"]["verify_requests"], len(MANIFEST["cases"]))
            self.assertEqual(report["verification"]["stage_sequence_counts"]["review"], len(MANIFEST["cases"]))
            self.assertEqual(
                report["verification"]["stage_sequence_counts"]["review,verify"],
                len(MANIFEST["cases"]),
            )
        else:
            self.assertEqual(report["verification"]["verify_requests"], 0)
        self.assertIn("recall", stdout)  # human summary is on stdout; JSON report is in the file
        self.assertEqual(stderr, "")

    def test_noisy_stage_one_without_verify_exposes_false_positives(self) -> None:
        if not self.verify_supported:
            self.skipTest("installed ordnung does not support [llm] verify=false")
        code, report, _stdout, stderr = self.run_cli(
            "noisy-verify-off", ["--script", "noisy", "--verify", "off"]
        )
        self.assertEqual(code, 0, stderr)
        self.assertEqual(report["status"], "complete")
        cases = len(MANIFEST["cases"])
        metrics = report["metrics"]
        self.assertEqual(metrics["true_positives"], cases)
        self.assertEqual(metrics["spurious_llm_findings_on_defects"], cases)
        self.assertEqual(metrics["false_alarms_on_fixes"], cases)
        self.assertEqual(metrics["false_positives_total"], cases * 2)
        self.assertEqual(metrics["cases_with_false_alarms"], cases)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["precision"], round(cases / (cases * 3), 6))
        self.assertEqual(metrics["recall"], 1.0)
        self.assertEqual(report["verification"]["config_verify_setting"], False)
        self.assertEqual(report["verification"]["verify_requests"], 0)
        self.assertEqual(report["verification"]["review_requests"], cases * 2)
        manual_types = report["scoring"]["manual_review_entries_by_type"]
        self.assertEqual(manual_types.get("spurious_llm_finding_on_defect"), cases)
        self.assertEqual(manual_types.get("false_alarm_on_clean_fix"), cases)
        for case in report["cases"]:
            notes = {entry["type"] for entry in case["manual_review"]}
            self.assertIn("spurious_llm_finding_on_defect", notes)
            self.assertIn("false_alarm_on_clean_fix", notes)

    def test_noisy_stage_one_with_verify_filters_noise_in_second_request(self) -> None:
        if not self.verify_supported:
            self.skipTest("installed ordnung does not support [llm] verify setting")
        code, report, _stdout, stderr = self.run_cli(
            "noisy-verify-on", ["--script", "noisy", "--verify", "on"]
        )
        self.assertEqual(code, 0, stderr)
        self.assertEqual(report["status"], "complete")
        cases = len(MANIFEST["cases"])
        metrics = report["metrics"]
        self.assertEqual(metrics["true_positives"], cases)
        self.assertEqual(metrics["false_positives_total"], 0)
        self.assertEqual(metrics["precision"], 1.0)
        self.assertEqual(metrics["recall"], 1.0)
        self.assertEqual(metrics["resolved_cases"], cases)
        self.assertEqual(report["verification"]["config_verify_setting"], True)
        self.assertEqual(report["verification"]["review_requests"], cases * 2)
        self.assertEqual(report["verification"]["verify_requests"], cases * 2)
        self.assertEqual(report["verification"]["runs_with_verify_stage"], cases * 2)
        self.assertEqual(report["verification"]["stage_sequence_counts"], {"review,verify": cases * 2})

    def test_empty_model_output_misses_defects_without_a_precision_claim(self) -> None:
        subset = ["ts-refund-missing-await", "php-stale-coupon-discount"]
        code, report, _stdout, stderr = self.run_cli(
            "empty-subset",
            ["--script", "empty", "--case", subset[0], "--case", subset[1]],
        )
        self.assertEqual(code, 0, stderr)
        self.assertEqual(report["status"], "complete")
        metrics = report["metrics"]
        self.assertEqual(metrics["cases_total"], 2)
        self.assertEqual(metrics["true_positives"], 0)
        self.assertEqual(metrics["false_negatives"], 2)
        self.assertEqual(metrics["recall"], 0.0)
        self.assertIsNone(metrics["precision"])
        self.assertIsNone(metrics["f1"])
        self.assertEqual(metrics["false_alarms_on_fixes"], 0)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(report["verification"]["review_requests"], 4)
        self.assertEqual(report["verification"]["verify_requests"], 0)

    def test_http_error_is_reported_as_operational_error_not_a_clean_fix(self) -> None:
        subset = ["ts-refund-missing-await", "rs-reservation-overflow"]
        code, report, _stdout, stderr = self.run_cli(
            "http-error",
            [
                "--script",
                "http-error",
                "--case",
                subset[0],
                "--case",
                subset[1],
                "--min-recall",
                "0.0",
            ],
        )
        self.assertEqual(code, 2, stderr)
        self.assertEqual(report["status"], "operational_error")
        self.assertFalse(report["metrics"]["valid"])
        self.assertFalse(report["metrics"]["complete"])
        metrics = report["metrics"]
        self.assertEqual(metrics["operational_errors"], 4)
        self.assertEqual(metrics["protocol_errors"], 0)
        self.assertEqual(metrics["runs_valid"], 0)
        self.assertEqual(metrics["fix_cases_clean"], 0)
        self.assertEqual(metrics["resolved_cases"], 0)
        self.assertEqual(metrics["defect_cases_caught"], 0)
        self.assertEqual(len(report["errors"]), 4)
        self.assertTrue(all(err["error_kind"] == "operational_error" for err in report["errors"]))
        for case in report["cases"]:
            for variant in ("defect", "fix"):
                run = case["runs"][variant]
                self.assertFalse(run["valid"])
                self.assertEqual(run["error_kind"], "operational_error")
                self.assertEqual(run["exit_code"], 2)
                self.assertIn("operational error", run["error"])
                self.assertIn("LLM endpoint returned HTTP 503", run["stderr"])
            self.assertFalse(case["outcome"]["fix_clean"])
            self.assertFalse(case["outcome"]["defect_caught"])
            self.assertFalse(case["outcome"]["resolved"])
        self.assertFalse(report["quality_gate"]["passed"])
        self.assertTrue(any("incomplete" in item for item in report["quality_gate"]["failures"]))
        self.assertIn("OPERATIONAL_ERROR", _stdout)

    def test_malformed_model_response_is_operational_error(self) -> None:
        code, report, _stdout, _stderr = self.run_cli(
            "malformed",
            ["--script", "malformed", "--case", "js-expire-holds-splice"],
        )
        self.assertEqual(code, 2)
        self.assertEqual(report["status"], "operational_error")
        self.assertEqual(report["metrics"]["operational_errors"], 2)
        self.assertEqual(report["metrics"]["runs_valid"], 0)
        self.assertEqual(report["metrics"]["resolved_cases"], 0)
        self.assertTrue(
            any(err["error_kind"] == "operational_error" for err in report["errors"])
        )

    def test_quality_gate_fails_with_exit_one_only_for_complete_runs(self) -> None:
        code, report, stdout, stderr = self.run_cli(
            "quality-gate",
            [
                "--script",
                "empty",
                "--case",
                "ts-refund-missing-await",
                "--min-recall",
                "0.5",
                "--min-precision",
                "0.9",
                "--max-false-alarms",
                "0",
            ],
        )
        self.assertEqual(code, 1, stderr)
        self.assertEqual(report["status"], "complete")
        self.assertTrue(report["metrics"]["valid"])
        self.assertTrue(report["quality_gate"]["enabled"])
        self.assertFalse(report["quality_gate"]["passed"])
        failures = report["quality_gate"]["failures"]
        self.assertTrue(any("recall" in item for item in failures))
        self.assertTrue(any("precision" in item for item in failures))
        self.assertEqual(report["exit_code"], 1)
        self.assertIn("quality gate: FAILED", stdout)

    def test_live_mode_requires_approval_and_can_run_against_explicit_loopback_endpoint(self) -> None:
        assert BINARY is not None
        case = CASES["php-negative-refund"]
        server = mock_api.ScriptedModelServer().start()
        try:
            report_path = self.tmp_path / "live-loopback.json"
            common = [
                "--ordnung",
                str(BINARY),
                "--live",
                "--base-url",
                server.base_url,
                "--model",
                "local-test-model",
                "--api-key-env",
                "",
                "--case",
                case["id"],
                "--report",
                str(report_path),
            ]
            # Without explicit approval no request may reach the endpoint and no
            # report may be produced.
            server.set_scenario({"review_findings": [], "confirm_locations": []})
            out, err = io.StringIO(), io.StringIO()
            with mock.patch.object(benchmark.sys, "stdin", io.StringIO()), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                refused = benchmark.main(common)
            self.assertEqual(refused, 2)
            self.assertIn("approve-external-api", err.getvalue())
            self.assertFalse(report_path.exists())
            self.assertEqual(server.snapshot_requests(), [])

            # With the flag, the same loopback endpoint receives real requests.
            # The script intentionally returns the defect location for both runs,
            # so the fix run must be scored as a false alarm.
            server.set_scenario(
                benchmark.build_scripted_scenario(case, "defect", "oracle", BENCH_DIR)
            )
            out, err = io.StringIO(), io.StringIO()
            with mock.patch.object(benchmark.sys, "stdin", io.StringIO()), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = benchmark.main(common + ["--approve-external-api"])
            self.assertEqual(code, 0, err.getvalue())
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["mode"]["kind"], "live")
            self.assertTrue(report["mode"]["model_quality_measured"])
            self.assertIsNone(report["mode"]["offline_script"])
            self.assertEqual(report["verification"]["stage_observability"], "unavailable_in_live_mode")
            self.assertIsNone(report["verification"]["review_requests"])
            self.assertIsNone(report["verification"]["verify_requests"])
            self.assertEqual(report["config"]["llm"]["model"], "local-test-model")
            self.assertEqual(report["config"]["llm"]["api_key_env"], "")
            self.assertTrue(report["config"]["llm"]["require_complete"])
            self.assertFalse(report["config"]["context_bytes_configured"])
            self.assertEqual(report["metrics"]["true_positives"], 1)
            self.assertEqual(report["metrics"]["false_alarms_on_fixes"], 1)
            self.assertEqual(report["metrics"]["resolved_cases"], 0)
            self.assertEqual(report["metrics"]["precision"], 0.5)
            self.assertTrue(report["metrics"]["valid"])
            self.assertIsNone(report["cases"][0]["runs"]["defect"]["http_requests"])
            self.assertIsNone(report["cases"][0]["runs"]["defect"]["stage_sequence"])
            seen = server.snapshot_requests()
            stages = [item["stage"] for item in seen]
            self.assertGreaterEqual(stages.count("review"), 2)
            self.assertTrue(all(stage in ("review", "verify") for stage in stages))
            if self.verify_supported:
                self.assertGreaterEqual(stages.count("verify"), 1)
            case_outcome = report["cases"][0]["manual_review"]
            self.assertTrue(
                any(entry["type"] == "false_alarm_on_clean_fix" for entry in case_outcome)
            )
        finally:
            server.stop()

    def test_checked_in_config_produces_zero_static_findings_for_all_fixtures(self) -> None:
        assert BINARY is not None
        combined = self.tmp_path / "all-fixtures.diff"
        parts = []
        for case in MANIFEST["cases"]:
            for relative in (case["defect_diff"], case["fix_diff"]):
                parts.append((BENCH_DIR / relative).read_text(encoding="utf-8"))
        combined.write_text("".join(parts), encoding="utf-8")
        proc = subprocess.run(
            [
                str(BINARY),
                "check",
                "--diff",
                str(combined),
                "--config",
                str(benchmark.DEFAULT_CONFIG),
                "--format",
                "json",
                "--fail-on",
                "info",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(json.loads(proc.stdout), [])
        self.assertEqual(proc.stdout.strip(), "[]")


if __name__ == "__main__":
    unittest.main()
