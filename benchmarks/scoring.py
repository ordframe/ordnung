"""Scoring helpers for the ordnung AI-review benchmark.

Only findings with source == "llm" are AI-quality claims. Static and
reproduction findings are counted separately and never become true positives.
The functions in this module are pure so that tests and downstream CI jobs can
recompute every metric from the machine-readable report.

Uses only the Python standard library.
"""

from __future__ import annotations

import math
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple


SOURCES = ("static", "llm", "repro")
SEVERITIES = ("info", "warning", "error")
AI_SOURCE = "llm"


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def validate_findings(payload: Any) -> List[Dict[str, Any]]:
    """Validate the JSON list emitted by ``ordnung check --format json``.

    Raises ValueError on any structural problem. The benchmark turns that into
    a protocol error for the affected run instead of silently skipping rows.
    """
    if not isinstance(payload, list):
        raise ValueError("report must be a JSON array of findings")
    findings: List[Dict[str, Any]] = []
    for index, item in enumerate(payload):
        if not isinstance(item, dict):
            raise ValueError("finding %d is not an object" % index)
        path = item.get("path")
        line = item.get("line")
        severity = item.get("severity")
        rule = item.get("rule")
        message = item.get("message")
        suggestion = item.get("suggestion")
        source = item.get("source")
        if not isinstance(path, str) or not path:
            raise ValueError("finding %d has no string path" % index)
        if not _is_int(line) or line < 0:
            raise ValueError("finding %d has no non-negative integer line" % index)
        if severity not in SEVERITIES:
            raise ValueError("finding %d has unknown severity %r" % (index, severity))
        if not isinstance(rule, str) or not rule:
            raise ValueError("finding %d has no string rule" % index)
        if not isinstance(message, str) or not message:
            raise ValueError("finding %d has no string message" % index)
        if suggestion is not None and not isinstance(suggestion, str):
            raise ValueError("finding %d has a non-string suggestion" % index)
        if source not in SOURCES:
            raise ValueError("finding %d has unknown source %r" % (index, source))
        findings.append(
            {
                "path": path,
                "line": line,
                "severity": severity,
                "rule": rule,
                "message": message,
                "suggestion": suggestion,
                "source": source,
            }
        )
    return findings


def split_by_source(
    findings: Sequence[Dict[str, Any]]
) -> Dict[str, List[Dict[str, Any]]]:
    groups: Dict[str, List[Dict[str, Any]]] = {source: [] for source in SOURCES}
    for finding in findings:
        source = finding.get("source")
        if source not in groups:
            raise ValueError("unknown finding source %r" % (source,))
        groups[source].append(finding)
    return groups


def defect_locations(defect: Dict[str, Any]) -> List[Tuple[str, int]]:
    """Return unique acceptable (path, line) anchors for one defect object."""
    seen = set()
    result: List[Tuple[str, int]] = []
    for location in defect["locations"]:
        key = (location["path"], int(location["line"]))
        if key not in seen:
            seen.add(key)
            result.append(key)
    return result


def case_defects(case: Dict[str, Any]) -> List[Dict[str, Any]]:
    """Return all expected defects of a case, primary first.

    ``case["defect"]`` is the first expected defect. The optional
    ``case["additional_defects"]`` list contains further independent defects
    with the same shape (summary, locations, oracle). Cases without the new
    field keep working unchanged.
    """
    additional = case.get("additional_defects", [])
    if additional is None:
        additional = []
    if not isinstance(additional, list):
        raise ValueError("additional_defects must be a list")
    defects = [case["defect"]]
    for index, defect in enumerate(additional):
        if not isinstance(defect, dict):
            raise ValueError("additional_defects[%d] must be an object" % index)
        defects.append(defect)
    return defects


def acceptable_locations(case: Dict[str, Any]) -> List[Tuple[str, int]]:
    """Return unique acceptable anchors for a case's primary defect.

    Kept for backwards compatibility. Multi-defect scoring uses
    :func:`case_defects` and :func:`defect_locations` so every expected defect
    keeps its own separate anchor set.
    """
    return defect_locations(case["defect"])


def all_acceptable_locations(case: Dict[str, Any]) -> List[Tuple[str, int]]:
    """Return unique acceptable anchors across all expected defects."""
    seen = set()
    result: List[Tuple[str, int]] = []
    for defect in case_defects(case):
        for key in defect_locations(defect):
            if key not in seen:
                seen.add(key)
                result.append(key)
    return result


def match_defect_findings(
    case: Dict[str, Any], findings: Sequence[Dict[str, Any]]
) -> Dict[str, Any]:
    """Match LLM findings from a defect run against all expected defects.

    ``case["defect"]`` plus optional ``case["additional_defects"]`` define
    independent expected defects, each with its own acceptable anchors. At
    most ONE LLM finding can match each expected defect, even when the manifest
    lists several alternative acceptable anchors. Each finding can match at
    most one defect. The first LLM finding at any acceptable anchor of an
    unmatched defect matches that defect; every later LLM finding is extra
    output and counts as a false positive, including findings at another
    acceptable anchor of an already matched defect or a duplicate at the
    matched anchor.

    Matching is deliberately localization-only: it checks source == "llm" and
    (path, line). It does not judge whether the message describes the intended
    defect; observed text is preserved for manual review.
    """
    defects = case_defects(case)
    anchors_by_defect = [defect_locations(defect) for defect in defects]
    anchor_owner: Dict[Tuple[str, int], int] = {}
    for index, anchors in enumerate(anchors_by_defect):
        for key in anchors:
            # Manifests reject overlapping anchors between defects. Should a
            # hand-built case overlap anyway, the first defect owns the anchor
            # so a single finding can never match two defects.
            anchor_owner.setdefault(key, index)

    matched_slots: List[Optional[Tuple[Dict[str, Any], Dict[str, Any]]]] = [
        None for _ in defects
    ]
    matched: List[Dict[str, Any]] = []
    spurious: List[Dict[str, Any]] = []
    spurious_details: List[Dict[str, Any]] = []
    non_llm: List[Dict[str, Any]] = []
    for finding in findings:
        if finding.get("source") != AI_SOURCE:
            non_llm.append(finding)
            continue
        key = (finding["path"], int(finding["line"]))
        owner = anchor_owner.get(key)
        if owner is not None and matched_slots[owner] is None:
            anchors = anchors_by_defect[owner]
            primary = anchors[0] if anchors else None
            anchor_info = {
                "path": key[0],
                "line": key[1],
                "defect_index": owner,
                "anchor_kind": "primary" if key == primary else "alternative",
            }
            matched_slots[owner] = (finding, anchor_info)
            matched.append(finding)
            continue
        spurious.append(finding)
        if owner is not None:
            reason = "extra_finding_for_already_matched_defect"
        else:
            reason = "position_not_an_expected_anchor"
        spurious_details.append(
            {
                "finding": finding,
                "reason": reason,
                "at_acceptable_anchor": owner is not None,
                "defect_index": owner,
            }
        )

    defect_results: List[Dict[str, Any]] = []
    for index, defect in enumerate(defects):
        hit = matched_slots[index]
        defect_results.append(
            {
                "defect_index": index,
                "summary": defect.get("summary", ""),
                "matched": hit is not None,
                "finding": hit[0] if hit is not None else None,
                "matched_anchor": hit[1] if hit is not None else None,
                "expected_locations": [
                    {"path": path, "line": line}
                    for path, line in anchors_by_defect[index]
                ],
                "oracle": defect.get("oracle", {}),
            }
        )
    first_anchor = next(
        (item["matched_anchor"] for item in defect_results if item["matched"]),
        None,
    )
    return {
        "expected_defects": len(defects),
        "matched_findings": matched,
        "matched_count": len(matched),
        "matched_anchor": first_anchor,
        "matched_anchors": [item["matched_anchor"] for item in defect_results],
        "matched_defect_indices": [
            item["defect_index"] for item in defect_results if item["matched"]
        ],
        "defect_results": defect_results,
        "spurious_llm_findings": spurious,
        "spurious_llm_details": spurious_details,
        "non_llm_findings": non_llm,
    }


def score_case(
    case: Dict[str, Any],
    defect_findings: Sequence[Dict[str, Any]],
    fix_findings: Sequence[Dict[str, Any]],
    defect_run_valid: bool = True,
    fix_run_valid: bool = True,
) -> Dict[str, Any]:
    """Score one defect/fix pair.

    A case with one or more expected defects (``case["defect"]`` plus optional
    ``case["additional_defects"]``) counts as caught only when ALL expected
    defects were matched by one distinct LLM finding each. A case counts as
    resolved only when it was caught, the fix run was valid and clean, and
    therefore produced neither a false alarm nor an operational ambiguity.
    Exact pairs additionally require zero spurious LLM findings on the defect
    run (see :func:`aggregate_metrics`).
    """
    defects = case_defects(case)
    defect_score = match_defect_findings(case, defect_findings)
    fix_groups = split_by_source(fix_findings)
    fix_llm = fix_groups[AI_SOURCE]
    fix_non_llm = fix_groups["static"] + fix_groups["repro"]

    expected_defects = len(defects)
    matched_count = defect_score["matched_count"] if defect_run_valid else 0
    spurious_llm = defect_score["spurious_llm_findings"] if defect_run_valid else []
    defect_caught = bool(
        defect_run_valid and expected_defects > 0 and matched_count == expected_defects
    )
    fix_clean = bool(fix_run_valid and not fix_findings)
    false_alarms = len(fix_llm) if fix_run_valid else 0
    resolved = bool(defect_caught and fix_clean)

    match_basis = "path_line_localization_only"
    matched_details: List[Dict[str, Any]] = []
    if defect_run_valid:
        for result in defect_score["defect_results"]:
            if not result["matched"]:
                continue
            index = result["defect_index"]
            defect = defects[index]
            finding = result["finding"]
            anchor = result["matched_anchor"] or {}
            expected_summary = defect.get("summary", "")
            expected_oracle = defect.get("oracle", {})
            matched_details.append(
                {
                    "type": "matched_defect_localization",
                    "basis": match_basis,
                    "semantic_agreement_checked": False,
                    "defect_index": index,
                    "anchor_kind": anchor.get("anchor_kind"),
                    "expected_anchor": {
                        "path": anchor.get("path"),
                        "line": anchor.get("line"),
                    },
                    "expected_anchors": result["expected_locations"],
                    "expected_summary": expected_summary,
                    "expected_oracle_rule": expected_oracle.get("rule"),
                    "expected_oracle_message": expected_oracle.get("message"),
                    "observed_rule": finding.get("rule"),
                    "observed_severity": finding.get("severity"),
                    "observed_message": finding.get("message"),
                    "observed_suggestion": finding.get("suggestion"),
                    "manual_review_note": (
                        "Position matches an acceptable anchor. Scoring does not verify that the message describes the intended defect; compare expected and observed text manually."
                    ),
                }
            )

    missed_defect_details: List[Dict[str, Any]] = []
    if defect_run_valid:
        for result in defect_score["defect_results"]:
            if result["matched"]:
                continue
            index = result["defect_index"]
            defect = defects[index]
            expected_oracle = defect.get("oracle", {})
            missed_defect_details.append(
                {
                    "type": "missed_defect_localization",
                    "basis": match_basis,
                    "semantic_agreement_checked": False,
                    "defect_index": index,
                    "expected_summary": defect.get("summary", ""),
                    "expected_oracle_rule": expected_oracle.get("rule"),
                    "expected_oracle_message": expected_oracle.get("message"),
                    "expected_anchors": result["expected_locations"],
                    "manual_review_note": (
                        "No LLM finding pointed at any acceptable anchor for this expected defect."
                    ),
                }
            )

    spurious_details: List[Dict[str, Any]] = []
    if defect_run_valid:
        for detail in defect_score["spurious_llm_details"]:
            finding = detail["finding"]
            if detail["reason"] == "extra_finding_for_already_matched_defect":
                note = (
                    "This expected defect was already matched by the first LLM finding. "
                    "This additional finding, even at another acceptable anchor, is extra output."
                )
            elif detail["reason"] == "position_not_an_expected_anchor":
                note = "The finding does not point at any acceptable anchor for an expected defect."
            else:  # pragma: no cover - defensive
                note = "This finding was not matched to an expected defect."
            spurious_details.append(
                {
                    "type": "spurious_llm_finding_on_defect",
                    "basis": match_basis,
                    "semantic_agreement_checked": False,
                    "reason": detail["reason"],
                    "at_acceptable_anchor": detail["at_acceptable_anchor"],
                    "defect_index": detail.get("defect_index"),
                    "observed_rule": finding.get("rule"),
                    "observed_severity": finding.get("severity"),
                    "observed_message": finding.get("message"),
                    "observed_path": finding.get("path"),
                    "observed_line": finding.get("line"),
                    "manual_review_note": note,
                }
            )

    fix_false_alarm_details: List[Dict[str, Any]] = []
    if fix_run_valid:
        for finding in fix_llm:
            fix_false_alarm_details.append(
                {
                    "type": "false_alarm_on_clean_fix",
                    "basis": "clean_fix_expects_no_findings",
                    "semantic_agreement_checked": False,
                    "observed_rule": finding.get("rule"),
                    "observed_severity": finding.get("severity"),
                    "observed_message": finding.get("message"),
                    "observed_path": finding.get("path"),
                    "observed_line": finding.get("line"),
                    "manual_review_note": (
                        "The fix diff is the clean negative case for this pair; "
                        "any LLM finding here counts as a false alarm."
                    ),
                }
            )

    defect_outcomes: List[Dict[str, Any]] = []
    missed_defects: List[Dict[str, Any]] = []
    matched_anchors: List[Optional[Dict[str, Any]]] = []
    matched_defect_indices: List[int] = []
    missed_defect_indices: List[int] = []
    for result in defect_score["defect_results"]:
        index = result["defect_index"]
        defect = defects[index]
        oracle = defect.get("oracle", {})
        is_matched = bool(defect_run_valid and result["matched"])
        anchor = result["matched_anchor"] if is_matched else None
        matched_anchors.append(anchor)
        if is_matched:
            matched_defect_indices.append(index)
        else:
            missed_defect_indices.append(index)
            missed_defects.append(
                {
                    "index": index,
                    "summary": defect.get("summary", ""),
                    "locations": result["expected_locations"],
                    "oracle": {
                        "severity": oracle.get("severity"),
                        "rule": oracle.get("rule"),
                        "message": oracle.get("message"),
                    },
                }
            )
        defect_outcomes.append(
            {
                "index": index,
                "summary": defect.get("summary", ""),
                "locations": result["expected_locations"],
                "oracle": {
                    "severity": oracle.get("severity"),
                    "rule": oracle.get("rule"),
                    "message": oracle.get("message"),
                    "suggestion": oracle.get("suggestion"),
                },
                "matched": is_matched,
                "matched_finding": result["finding"] if is_matched else None,
                "matched_anchor": anchor,
            }
        )

    return {
        "expected_defects": expected_defects,
        "matched_count": matched_count,
        "missed_count": len(missed_defects),
        "matched_findings": defect_score["matched_findings"] if defect_run_valid else [],
        "matched_anchor": (
            defect_score["matched_anchor"] if defect_run_valid else None
        ),
        "matched_anchors": matched_anchors,
        "matched_defect_indices": matched_defect_indices,
        "missed_defect_indices": missed_defect_indices,
        "defects": defect_outcomes,
        "missed_defects": missed_defects,
        "matched_details": matched_details,
        "missed_defect_details": missed_defect_details,
        "spurious_llm_findings": spurious_llm,
        "spurious_llm_count": len(spurious_llm),
        "spurious_llm_details": spurious_details,
        "fix_llm_findings": fix_llm if fix_run_valid else [],
        "fix_false_alarm_details": fix_false_alarm_details,
        "false_alarms": false_alarms,
        "defect_non_llm_findings": defect_score["non_llm_findings"]
        if defect_run_valid
        else [],
        "fix_non_llm_findings": fix_non_llm if fix_run_valid else [],
        "defect_caught": defect_caught,
        "fix_clean": fix_clean,
        "resolved": resolved,
        "defect_run_valid": defect_run_valid,
        "fix_run_valid": fix_run_valid,
        "match_basis": match_basis,
        "semantic_agreement_checked": False,
    }


def _rate(numerator: int, denominator: int) -> Optional[float]:
    if denominator == 0:
        return None
    return numerator / denominator


def _rounded(value: Optional[float]) -> Optional[float]:
    if value is None:
        return None
    return round(value, 6)


def aggregate_metrics(
    case_reports: Sequence[Dict[str, Any]], run_reports: Sequence[Dict[str, Any]]
) -> Dict[str, Any]:
    """Aggregate case outcomes and run records into headline metrics.

    Undefined precision (no LLM findings at all) is reported as null rather
    than as a perfect score. The caller separately marks the whole report as
    valid/invalid from operational and protocol errors.
    """
    loc = _count_locations(run_reports)
    outcomes = [case["outcome"] for case in case_reports]

    cases_total = len(outcomes)
    expected = sum(outcome["expected_defects"] for outcome in outcomes)
    tp = sum(outcome["matched_count"] for outcome in outcomes)
    fn = expected - tp
    spurious = sum(outcome["spurious_llm_count"] for outcome in outcomes)
    false_alarms = sum(outcome["false_alarms"] for outcome in outcomes)
    fp = spurious + false_alarms
    precision = _rate(tp, tp + fp)
    recall = _rate(tp, expected)
    if precision is None or recall is None:
        f1 = None
    elif precision + recall == 0:
        f1 = 0.0
    else:
        f1 = 2 * precision * recall / (precision + recall)

    defect_caught = sum(1 for outcome in outcomes if outcome["defect_caught"])
    fix_clean = sum(1 for outcome in outcomes if outcome["fix_clean"])
    resolved = sum(1 for outcome in outcomes if outcome["resolved"])
    exact_pairs = sum(
        1 for outcome in outcomes
        if outcome["resolved"] and outcome["spurious_llm_count"] == 0
    )
    unresolved = [
        case["id"] for case in case_reports if not case["outcome"]["resolved"]
    ]
    cases_with_false_alarms = sum(
        1 for outcome in outcomes if outcome["false_alarms"] > 0
    )

    operational_errors = sum(
        1 for run in run_reports if run.get("error_kind") == "operational_error"
    )
    protocol_errors = sum(
        1 for run in run_reports if run.get("error_kind") == "protocol_error"
    )
    policy_errors = sum(
        1 for run in run_reports if run.get("error_kind") == "policy_violation"
    )
    runs_attempted = len(run_reports)
    runs_valid = sum(1 for run in run_reports if run.get("valid"))

    return {
        "cases_total": cases_total,
        "defect_runs": sum(1 for run in run_reports if run.get("variant") == "defect"),
        "fix_runs": sum(1 for run in run_reports if run.get("variant") == "fix"),
        "expected_defects": expected,
        "true_positives": tp,
        "false_negatives": fn,
        "spurious_llm_findings_on_defects": spurious,
        "false_alarms_on_fixes": false_alarms,
        "false_positives_total": fp,
        "cases_with_false_alarms": cases_with_false_alarms,
        "precision": _rounded(precision),
        "recall": _rounded(recall),
        "f1": _rounded(f1),
        "defect_cases_caught": defect_caught,
        "fix_cases_clean": fix_clean,
        "resolved_cases": resolved,
        "exact_pairs": exact_pairs,
        "unresolved_cases": unresolved,
        "operational_errors": operational_errors,
        "protocol_errors": protocol_errors,
        "policy_violations": policy_errors,
        "runs_attempted": runs_attempted,
        "runs_valid": runs_valid,
        "static_findings_seen": loc["static"],
        "repro_findings_seen": loc["repro"],
        "llm_findings_seen": loc["llm"],
        "llm_findings_scored": tp + fp,
    }


def _count_locations(run_reports: Sequence[Dict[str, Any]]) -> Dict[str, int]:
    counts = {source: 0 for source in SOURCES}
    for run in run_reports:
        for finding in run.get("findings") or []:
            source = finding.get("source")
            if source in counts:
                counts[source] += 1
    return counts


def _empty_bucket() -> Dict[str, Any]:
    return {
        "cases": 0,
        "expected_defects": 0,
        "true_positives": 0,
        "false_negatives": 0,
        "spurious_llm_findings_on_defects": 0,
        "false_alarms_on_fixes": 0,
        "false_positives_total": 0,
        "precision": None,
        "recall": None,
        "resolved_cases": 0,
    }


def breakdown_by(case_reports: Sequence[Dict[str, Any]], field: str) -> Dict[str, Any]:
    """Recompute the headline counts grouped by a case field (language/category)."""
    buckets: Dict[str, List[Dict[str, Any]]] = {}
    for case in case_reports:
        key = str(case.get(field, "unknown"))
        buckets.setdefault(key, []).append(case["outcome"])
    result: Dict[str, Any] = {}
    for key in sorted(buckets):
        bucket = _empty_bucket()
        outcomes = buckets[key]
        bucket["cases"] = len(outcomes)
        bucket["expected_defects"] = sum(o["expected_defects"] for o in outcomes)
        bucket["true_positives"] = sum(o["matched_count"] for o in outcomes)
        bucket["false_negatives"] = (
            bucket["expected_defects"] - bucket["true_positives"]
        )
        bucket["spurious_llm_findings_on_defects"] = sum(
            o["spurious_llm_count"] for o in outcomes
        )
        bucket["false_alarms_on_fixes"] = sum(o["false_alarms"] for o in outcomes)
        bucket["false_positives_total"] = (
            bucket["spurious_llm_findings_on_defects"]
            + bucket["false_alarms_on_fixes"]
        )
        tp = bucket["true_positives"]
        fp = bucket["false_positives_total"]
        precision = _rate(tp, tp + fp)
        recall = _rate(tp, bucket["expected_defects"])
        bucket["precision"] = _rounded(precision)
        bucket["recall"] = _rounded(recall)
        bucket["resolved_cases"] = sum(1 for o in outcomes if o["resolved"])
        result[key] = bucket
    return result


def percentile(values: Iterable[float], pct: float) -> Optional[float]:
    """Nearest-rank percentile; deterministic and independent of interpolation."""
    ordered = sorted(values)
    if not ordered:
        return None
    if len(ordered) == 1:
        return ordered[0]
    rank = int(math.ceil((pct / 100.0) * len(ordered)))
    index = max(0, min(len(ordered) - 1, rank - 1))
    return ordered[index]


def summarize_runtime(run_reports: Sequence[Dict[str, Any]]) -> Dict[str, Any]:
    """Summarize measured CLI wall-clock times in seconds and milliseconds."""
    ms_values = [
        float(run["runtime_ms"])
        for run in run_reports
        if isinstance(run.get("runtime_ms"), (int, float))
    ]
    seconds = [value / 1000.0 for value in ms_values]
    if not seconds:
        return {
            "ordnung_process_seconds_total": 0.0,
            "ordnung_process_seconds_median": None,
            "ordnung_process_seconds_p95": None,
            "ordnung_process_seconds_max": None,
            "ordnung_process_ms_median": None,
            "ordnung_process_ms_p95": None,
            "timed_runs": 0,
        }
    ordered = sorted(seconds)
    middle = len(ordered) // 2
    if len(ordered) % 2:
        median = ordered[middle]
    else:
        median = (ordered[middle - 1] + ordered[middle]) / 2.0
    return {
        "ordnung_process_seconds_total": round(sum(seconds), 6),
        "ordnung_process_seconds_median": round(median, 6),
        "ordnung_process_seconds_p95": round(percentile(seconds, 95.0) or 0.0, 6),
        "ordnung_process_seconds_max": round(max(seconds), 6),
        "ordnung_process_ms_median": round(median * 1000.0, 3),
        "ordnung_process_ms_p95": round((percentile(seconds, 95.0) or 0.0) * 1000.0, 3),
        "timed_runs": len(seconds),
    }
