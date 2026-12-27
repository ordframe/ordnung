# DeepSeek V4.1 Flash: default vs. high/max

Two sequential OpenCode Go trials used the same `ordnung 0.2.0-dev`
binary and the same 32 synthetic PR inputs, with verification enabled.
The first left both variants unspecified. The second requested `#high`
on 32 first passes and `#max` on 24 verification calls. These are requested
variants, not a measurement of internal reasoning tokens.

Both runs exited 2. A 165-second adapter timeout affected the VAT rounding
control in the first run and the insurance control in the second. Neither
timeout is a clean review. Excluding **both entire pairs from both runs**
leaves 14 pairs with 21 target defects:

| Metric on the same 14 pairs | Default | High / max |
| --- | ---: | ---: |
| Defects matched by location | 20/21 | 20/21 |
| Additional findings on defective PRs | 3 | 4 |
| Findings on corrected PRs | 17 | 12 |
| Localization precision | 50.0% | 55.6% |
| All targets matched and correction clean | 6/14 | 8/14 |
| Exact pairs (also no extras on defective PR) | 6/14 | 7/14 |
| Median time per review, including CLI overhead | 86.8 s | 33.4 s |

Across all 16 defective PRs, both matched 23/24 targets. In both runs,
the remaining webhook finding described concurrent duplicate handler calls
but pointed at the initial guard rather than either expected anchor. Extra
findings are not necessarily false alarms: the first run identified
overlapping outbox relays publishing the same row on the control.

The high/max run improved three resolved pairs and lost one. One run per
setting, differing service load and different timeouts do not establish
that a higher effort is faster or more accurate. Use this as a pilot,
not a merge gate. The webhook pair has since been revised to reserve rows
across overlapping relays. The original manifest SHA-256 was
`12a4c4c076c33881269a07d1bcc6a39a40beb91a13044807f133da403675254c`.

## Follow-up: stricter prompts, same high/max variants

The follow-up used the frozen inputs above, with optional structured
evidence disabled. Eleven of 32 reviews failed (eight bridge failures and
three invalid JSON responses). Only eight complete pairs were comparable:

| Same eight pairs | Earlier high/max | Stricter prompts |
| --- | ---: | ---: |
| Targets matched by location | 11/12 | 9/12 |
| Additional findings on defective PRs | 3 | 3 |
| Findings on corrected PRs | 4 | 7 |
| All targets matched and correction clean | 6/8 | 2/8 |

Two of the three missed locations still had correct diagnoses (webhook
concurrency and warehouse reservation status). The checkout rate-limit
boundary received no finding. This trial does not support a precision
improvement. All inputs were new-file diffs; this does not evaluate how
well the model traces regressions into unchanged callers.

**Decision:** Restore the earlier review and verification instructions at
all three prompt sizes. Keep structured evidence opt-in and keep incomplete
responses distinct from clean reviews. The earlier high/max run is the
reference for this choice, not a fresh score for the restored build.
