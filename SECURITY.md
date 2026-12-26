# Security policy

Report vulnerabilities through [GitHub private vulnerability reporting](https://github.com/ordframe/ordnung/security/advisories/new), not a public issue. Include the affected version, platform, impact and the smallest safe reproducer available. Remove credentials and private code. Security fixes target the latest release.

## Running reviews safely

- Treat submitted code, diffs, configurations, reports and workflow changes as untrusted. Pin the reviewer and other CI actions to reviewed commits. Use short-lived runners and read-only permissions.
- Use a trusted base commit or external policy. Do not put AI credentials into an untrusted workflow. Secret filtering is not a guarantee.
- Keep comment publishing separate from untrusted jobs. Recompute the review from verified commits in the protected job rather than publishing an artifact supplied by a contributor.
- Run reproduction tests only with a trusted external test definition and a preloaded, pinned image on an isolated runner. Containers do not make arbitrary code trustworthy.
- An operational error is not a passing review. Preserve exit code 2 and inspect the logs before retrying.
