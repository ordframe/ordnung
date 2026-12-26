# Multi-defect scoring schema

Backward-compatible extension for PR cases with several independent defects.
Existing single-defect manifests and reports (`benchmarks/cases.json`,
`benchmarks/hard/cases.json`) keep working unchanged.

## Manifest schema (schema_version 1)

`case["defect"]` remains the **first expected defect**. A case may optionally
add `case["additional_defects"]`, a list of objects with the same shape as
`case["defect"]`: `summary`, `locations`, `oracle`.

```json
{
  "id": "example-multi-defect",
  "defect": {
    "summary": "First independent defect.",
    "locations": [{"path": "src/a.ts", "line": 8, "code": "await gateway.refund(...)"}],
    "oracle": {"severity": "error", "rule": "first-rule", "message": "...", "suggestion": "..."}
  },
  "additional_defects": [
    {
      "summary": "Second independent defect.",
      "locations": [{"path": "src/b.ts", "line": 14, "code": "return total;"}],
      "oracle": {"severity": "warning", "rule": "second-rule", "message": "...", "suggestion": "..."}
    }
  ]
}
```

`load_manifest` validates every expected defect (`defect` and each entry in
`additional_defects`):

- `additional_defects` must be a list (omitted or empty means one defect).
- Every defect object needs a non-empty `summary`, a non-empty `locations`
  list and an `oracle` object with non-empty `severity`, `rule`, `message`;
  `severity` must be `info`, `warning` or `error`.
- Every location needs `path` and an integer (not boolean) `line` that is an
  added line in the case's `defect.diff`. If `code` is a string it must occur
  in that added line.
- Acceptable anchors `(path, line)` of different defects must be disjoint.
  Duplicate entries inside one defect are deduplicated. This guarantees that a
  finding at an anchor can belong to at most one defect.

The single `fix_diff` is the clean control for the whole case: it must contain
no LLM findings.

## Matching and scoring

For each case the expected defects are `[defect] + additional_defects`. Each
defect has its own acceptable anchor set (`locations`), including alternative
anchors.

- Only findings with `source == "llm"` are scored.
- A finding matches a defect when its `(path, line)` is one of that defect's
  anchors and that defect has no match yet.
- **At most one finding matches each defect.** Later findings at any anchor of
  an already matched defect are spurious with reason
  `extra_finding_for_already_matched_defect` (including alternative anchors
  and duplicates).
- **Each finding matches at most one defect.** A matched finding is consumed.
- Findings at no expected anchor are spurious with reason
  `position_not_an_expected_anchor`.
- Matching stays localization-only (`path_line_localization_only`); semantic
  agreement is not checked. Observed and expected text stay in
  `manual_review`.
- If the defect run is invalid, no defect counts as matched and all expected
  defects count as missed. If the fix run is invalid, the fix is not clean.
- `defect_caught` requires **all** expected defects to be matched.
- `fix_clean` requires a valid fix run with zero findings.
- `resolved` requires `defect_caught` and `fix_clean`.
- An `exact_pair` requires `resolved` **and** zero spurious LLM findings on the
  defect run (all defects found, no extras, clean fix).

Aggregate metrics keep their existing names and semantics:
`expected_defects` is the total number of expected defects across cases,
`true_positives` counts matched defects, `false_negatives` counts missed
defects, `resolved_cases` counts cases with all defects caught and clean fixes,
and `exact_pairs` applies the stricter condition above. For single-defect
cases every metric is identical to the previous behavior.

## Report fields

Per case, existing fields remain (`defect_summary`, `expected_locations`,
`primary_expected_anchor`, and all previous `outcome` and `manual_review`
fields). Additional fields:

Case level:

- `defect_count`: number of expected defects (`1 + len(additional_defects)`).
- `multi_defect`: `defect_count > 1`.
- `defects`: list of expected defect descriptors `{index, summary, locations,
  primary_anchor, oracle}`; index 0 is `case.defect`.
- `outcome.expected_defects`: number of expected defects for this case.
- `outcome.matched_count` / `outcome.missed_count`.
- `outcome.matched_defect_indices` / `outcome.missed_defect_indices`.
- `outcome.matched_anchors`: per-defect matched anchor (or `null` when missed).
  `outcome.matched_anchor` remains the first matched anchor for compatibility.
- `outcome.defects`: per-defect result `{index, summary, locations, oracle,
  matched, matched_finding, matched_anchor}`.
- `outcome.missed_defects`: list of `{index, summary, locations, oracle}` for
  each unmatched or invalid-run expected defect.
- `outcome.missed_defect_details` and matching `manual_review` entries of type
  `missed_defect_localization` with `defect_index`, expected summary, oracle
  rule/message and acceptable anchors.
- `matched_details` / `spurious_llm_details` carry `defect_index`;
  `expected_anchors` lists all acceptable anchors of the matched defect.
- `defect_caught` is `true` only when all expected defects were matched.

`report.scoring` adds `one_defect_per_finding`, `unit_per_defect` and
`multi_defect_policy`; `one_match_per_defect`, `match_basis` and
`semantic_agreement_checked` remain.

## Offline mock scripts

`build_scripted_scenario` produces one oracle finding per expected defect
(using each defect's first location):

- `oracle`: defect run returns every oracle finding; fix run returns none.
- `noisy`: defect run returns every oracle finding plus one unrelated noise
  finding that avoids all anchors of all defects; fix run returns only noise.
  `confirm_locations` contains every acceptable anchor of every defect, so
  verification confirms all oracle findings and refutes noise.
- `empty`: returns nothing (all expected defects are reported as missed).
- `http-error` / `malformed`: unchanged operational-error probes.

## Running the offline tests

```sh
python3 -m unittest benchmarks.test_benchmark benchmarks.test_multi_defect
# or from the repository root:
python3 -m unittest discover -s benchmarks -p 'test_*.py'
```

The multi-defect tests build temporary manifests/fixtures and never make live
network calls.
