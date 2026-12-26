# Security policy

Report vulnerabilities through [GitHub private vulnerability reporting](https://github.com/ordframe/ordnung/security/advisories/new), not a public issue. Include the affected version, platform, impact and the smallest safe reproducer available. Remove credentials and private code. Security fixes target the latest release.

## Running reviews safely

- Treat submitted code, diffs, configurations, reports and workflow changes as untrusted. Pin the reviewer and other CI actions to reviewed commits. Use short-lived runners and read-only permissions.
- Use a trusted base commit or external policy. Do not put AI credentials into an untrusted workflow. Secret filtering is not a guarantee. A nonzero `llm.context_bytes` permits additional tracked source excerpts to leave the machine. Keep it at zero unless you have permission to share those files.
- A second model request challenges the first pass, but is not independent test evidence. Model outputs are data only. Do not turn suggestions into CI commands, dependency installs or test definitions.
- Treat path-specific `review_note` entries like project standards. Review them before merging; they are sent to the configured endpoint when their paths match. Never use an automated feedback loop to amend policy from a model response or a PR comment.
- `--llm-jobs` multiplies per-request budgets. Strict mode checks all initial group budgets before sending, not the size of future model responses. Do not treat a partial `--llm-since` report or a failed group as approval.
- Keep comment publishing separate from untrusted jobs. Recompute the review from verified commits in the protected job rather than publishing an artifact supplied by a contributor.
- Run reproduction tests only with a trusted external test definition or test-plan directory and a preloaded, pinned image on an isolated runner. Protect the entire directory against untrusted writes. A contributor can influence which tests run by changing matching paths. Containers do not make arbitrary code trustworthy. Keep the runner free of API keys and private data.
- An operational error is not a passing review. Preserve exit code 2 and inspect the logs before retrying.
