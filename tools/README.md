# Ordnung comments for GitHub PRs and GitLab MRs

An optional, small helper tool built on the Python 3 standard library (tested with Python 3.9+).
It reads the JSON output of `ordnung check --format json`, creates **one** comment with linked file
lines, and updates that comment on later runs. It is not part of the Rust binary and is not called
automatically by `ordnung`.

- **Dry run by default:** `publish` without `--apply` does not read a token, does not build an HTTP
  transport, and only prints the comment text. For `publish --apply`, `--check-exit-code 0` or `1`
  is **mandatory**; `2` is always rejected. An empty findings array with exit code `1` is considered
  inconsistent and is rejected.
- **Trusted report for `--apply`:** The tool cannot tell whether a report is genuine or forged. A
  forged empty `[]` with exit code `0` marks an existing comment as "resolved". Therefore, `--apply`
  must **never** use a report from a PR/MR job or a PR artifact. The protected job must generate the
  report for the verified SHAs itself, using a trustworthily installed `ordnung`, `--base`, and
  `--head` in a bare Git repository (see the CI pattern).
- **Only its own bot:** Only comments that have exactly `--bot-login` as their author and the hidden
  marker in the first line are considered. Foreign comments — including forged ones carrying the
  marker — are left untouched.
- **One comment, no spam:** If the text is unchanged, there is no write access. New findings update
  the same comment; duplicate marker comments by the same bot are removed.
- **AI review status:** A new AI finding can include `verification` as `confirmed`
  or `unverified`. A second model judgment is not an executable test result.
  Older reports without this field remain valid. Always publish a full review,
  never a partial follow-up.
- **Resolved after a fix:** If `ordnung` reports no findings (empty JSON array) with exit code `0`,
  the existing comment is marked as "resolved". If there is no comment yet, no empty "resolved"
  comment is created either.
- **SHA protection:** `--head-sha` must be a full commit SHA. The tool reads the current PR/MR head
  SHA before listing and once more immediately before writes. If it differs, the tool aborts without
  making changes. On GitLab, the current MR `sha` is authoritative; `diff_refs.head_sha` is only a
  fallback if `sha` is missing or invalid.
- **Symlink-safe report files:** The tool opens `--report` with `O_NOFOLLOW`, rejects symlinks and
  non-regular files, and reads at most 8 MiB. Reports are additionally created in a fresh directory
  with `noclobber`.
- **No token leak:** The token comes only from the explicitly named environment variable (default
  `ORDNUNG_COMMENT_TOKEN`), never from arguments, URLs, or files. Redirects are disabled, only HTTPS
  is allowed, and error messages are redacted before output.
- **No write-capable tokens in untrusted contexts:** Untrusted PR/MR jobs receive only read
  permissions, no secrets, and no bot tokens. `--apply` runs exclusively in a separate, protected job
  (see the CI pattern).
- **No checkout of untrusted code in the publish job:** The protected job only fetches Git
  objects/refs into a bare repository, checks the base and head SHAs against trusted values, and runs
  exclusively the trustworthily installed `ordnung` and the helper tool. It does not check out the
  PR/MR head and does not execute any files, scripts, hooks, or tests from the PR.
- **Untrusted text:** Paths, rule names, messages, and suggestions are validated, control/bidi
  characters are removed, and they are rendered exclusively in code spans or code blocks with
  dynamically extended backtick fences. They cannot inject HTML, links, or mentions. The comment is
  capped at 60,000 characters; further findings are omitted with a note.

## Usage

### Local or preview-only use

The following steps are intended for local previews and `render`/dry runs. The report is explicitly
generated **by yourself**; for `--apply`, see the protected job below.

```sh
report_dir="$(mktemp -d "${TMPDIR:-/tmp}/ordnung-report.XXXXXX")"
set +e
( set -C; ordnung check --base "$BASE_SHA" --head "$HEAD_SHA" --format json > "$report_dir/ordnung-report.json" )
code=$?
set -e
printf '%s\n' "$code" > "$report_dir/ordnung-exit-code.txt"
case "$code" in 0|1|2) ;; *) echo "Unexpected ordnung exit code: $code" >&2; exit 1 ;; esac
test ! -L "$report_dir/ordnung-report.json"
test -f "$report_dir/ordnung-report.json"

# Offline preview
python3 tools/ordnung_comment.py render \
  --report "$report_dir/ordnung-report.json" --kind github \
  --server-url https://github.com --repo owner/repo --number 42 \
  --head-sha "$HEAD_SHA" --bot-login "ordnung-bot[bot]" \
  --check-exit-code "$code" --output "$report_dir/kommentar.md"

# Dry run (default, no token, no network)
python3 tools/ordnung_comment.py publish \
  --report "$report_dir/ordnung-report.json" --kind github \
  --server-url https://github.com --repo owner/repo --number 42 \
  --head-sha "$HEAD_SHA" --bot-login "ordnung-bot[bot]" \
  --check-exit-code "$code"
```

`set -C` (noclobber) prevents a redirection from writing to an existing file or a symlink; the fresh
`mktemp -d` ensures that no PR-controlled path is used. `--check-exit-code 1` with an empty `[]`
aborts, as does `--check-exit-code 2`; with `--apply` and no `--check-exit-code`, the tool aborts
without reading a token or using the network.

**`--apply` only in the protected job:** In CI, the report for `--apply` must not come from a PR/MR
check job or artifact. The protected job generates it itself from a bare Git repository using trusted
`ordnung`, `--base`, and `--head`; examples and security prerequisites are in "Secure CI pattern".

For GitLab, use `--kind gitlab` and the full project path as `--repo` (e.g.
`group/subgroup/project`). `--number` is the MR IID. The token is sent as a `PRIVATE-TOKEN` header
(personal, project, or group access token); GitHub tokens are sent as `Authorization: Bearer`.

### Commands and parameters

| Parameter | Meaning |
|---|---|
| `render` | Generates the comment text offline (no token, no network) and writes it to stdout or to `--output`. |
| `publish` | In the default dry run, prints the comment text; with `--apply`, performs API calls. |
| `--report PATH` | Path to the JSON output of `ordnung check --format json`; `-` reads from stdin. Maximum 8 MiB. For file paths, symlinks and non-regular files are rejected (`O_NOFOLLOW`). With `--apply`, only a report generated by the protected job itself is accepted, never a PR artifact. |
| `--kind github\|gitlab` | Target platform. |
| `--server-url URL` | Explicit, trusted web base (only `https://`, no credentials/query/fragment), e.g. `https://github.com` or `https://gitlab.example`. |
| `--repo OWNER/REPO` or `GROUP/PROJECT` | Explicit repository/project. GitLab supports nested groups; allowed characters are letters, digits, `_`, `.`, `-`. |
| `--number N` | PR number or MR IID. |
| `--head-sha SHA` | Full SHA (40 or 64 hex characters) of the reviewed commit, taken from a trusted event or a trusted API query. On GitLab, it is checked against the current MR `sha` (`diff_refs.head_sha` is only a fallback). |
| `--bot-login LOGIN` | Exact login of your own bot account (e.g. `ordnung-bot[bot]`, `github-actions[bot]`, GitLab bot user). |
| `--check-exit-code 0\|1\|2` | Exit code of `ordnung check`. **Mandatory for `publish --apply`, and only `0` or `1` are allowed:** if missing, or if the exit code is `2` or `1` with an empty findings array, the tool aborts before any token or network access. `render` and the dry run accept an omitted value; an explicitly provided code is validated there too (`2` and `1` with an empty array are rejected). |
| `--output PATH` | Additionally write the comment text to a file (`-` = stdout). |
| `--apply` | `publish` only: actually perform write operations. Requires `--check-exit-code 0\|1`, `--token-env`, and a report generated by the protected job itself. |
| `--dry-run` | `publish` only: explicit default dry run; not allowed together with `--apply`. |
| `--token-env NAME` | `publish --apply` only: name of the environment variable holding the token (default `ORDNUNG_COMMENT_TOKEN`). |

Exit codes: `0` on success or in a dry run, `2` on validation, token, SHA, or API errors. In a dry
run, no token is read and no network connection is opened. Report and parameter validation
(including `--check-exit-code`) always runs before token access.

### What happens during publication?

The table applies to `publish --apply` with a valid `--check-exit-code 0` or `1` and a report
generated by the protected job itself:

| Findings | Existing own marker comment | Action |
|---|---|---|
| yes | none | create comment |
| yes | identical text | do nothing |
| yes | different text (including previously "resolved") | update the same comment |
| no (only with exit code `0`) | open comment | mark the same comment as "resolved" |
| no (only with exit code `0`) | already "resolved" | do nothing (even with a new SHA, no repeated updates) |
| no (only with exit code `0`) | none | do nothing, do not create a comment |
| no with exit code `1` | any | error, no change (inconsistent report) |

**Important:** An empty array with exit code `0` deliberately marks an existing comment as
"resolved". The tool cannot verify whether this report actually came from the trusted `ordnung`. A
PR able to submit an artifact with a forged `[]` and `0` would thereby close existing findings. This
is exactly why `--apply` never accepts a PR report and instead recomputes the report in the
protected job for the verified SHA.

If there are several own marker comments (e.g. after manual tampering), the oldest is updated and
the remaining own marker comments are deleted. After a `POST`, the author identity in the API
response is checked; if the new comment does not belong to `--bot-login`, it is immediately deleted
and the run aborts with an error.

The line links point to `https://<server>/<repo>/blob/<head-sha>/<path>#L<line>` (GitHub) or
`https://<server>/<repo>/-/blob/<head-sha>/<path>#L<line>` (GitLab). Findings with `line: 0` (e.g.
repro hints) are shown as general findings without a link. Paths are URL-encoded and validated before
link creation (relative paths, no `..` segments, no control characters).

## Secure CI pattern: a trusted job computes findings itself

PR/MR code and all artifacts from untrusted jobs are untrusted. Therefore, for `--apply` there is
**no** flow of "untrusted check job generates report → protected job publishes that report". Instead:

1. The protected job runs from a protected workflow/pipeline (base branch on GitHub, default branch
   on GitLab) and is the only one with write permissions, secrets, and `--apply`.
2. It uses a **trustworthily installed `ordnung`** (pinned version outside the PR checkout, e.g. in
   the runner image; not built from the PR, not from the PR's `./target`).
3. It fetches the commits only as Git objects into a **bare repository** (`git init --bare` +
   `git fetch`), without a worktree or checkout of the PR head. Hooks are disabled; no submodules,
   LFS files, or PR scripts are executed.
4. It verifies the trusted SHA values: the head must exactly match the PR/MR head ref, and the base
   must exist as a commit and be an ancestor of the base ref.
5. It runs `ordnung check --base "$BASE_SHA" --head "$HEAD_SHA" --format json` with `GIT_DIR` pointing
   to the bare repository and an empty working directory. **No `--llm`, no `--repro`, no `--config`
   from the PR**; `ordnung` reads the `.ordnung.toml` configuration via `--base` from the protected
   base commit. The static check does not execute any PR code.
6. It writes the report into a fresh directory owned only by the job, checks the exit code and file
   type, and passes the report directly to `publish --apply`. The helper tool verifies the current
   head SHA once more through the platform API.

An optional check job on the PR for developer feedback is allowed as long as it has only read
permissions/no secrets and its report is **never** passed to `--apply` or a protected job. Such
reports are deliberately no longer used as a publish artifact here.

### GitHub: protected `pull_request_target` job with bare Git

`pull_request_target` runs the workflow from the protected base branch and provides write
permissions/secrets. This is safe here only because **no PR code is checked out or executed**: the
checkout reads only the helper tool from the trusted base commit, and the analysis runs via a
separate bare repository. The base branch must be protected so that a PR cannot modify the workflow.

```yaml
name: Ordnung Publish
on:
  pull_request_target:
    types: [opened, synchronize, reopened]
permissions:
  contents: read
  issues: write
  pull-requests: write
jobs:
  publish:
    runs-on: ubuntu-latest
    steps:
      # Only the helper tool from the trusted base commit; never check out the PR head.
      - name: Checkout trusted helper from base commit
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          ref: ${{ github.event.pull_request.base.sha }}
          sparse-checkout: tools
          persist-credentials: false
      - name: Verify SHAs, compute findings in bare repo, publish
        env:
          ORDNUNG_COMMENT_TOKEN: ${{ secrets.ORDNUNG_COMMENT_TOKEN }}
          ORDNUNG_GIT_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          PR_NUMBER: ${{ github.event.pull_request.number }}
          HEAD_SHA: ${{ github.event.pull_request.head.sha }}
          BASE_SHA: ${{ github.event.pull_request.base.sha }}
          BASE_REF: ${{ github.event.pull_request.base.ref }}
        run: |
          set -euo pipefail
          # Validate trusted event values.
          case "$PR_NUMBER" in ''|*[!0-9]*) echo "Invalid PR number" >&2; exit 1 ;; esac
          for sha in "$HEAD_SHA" "$BASE_SHA"; do
            case "$sha" in *[!0-9a-f]*) echo "Invalid SHA" >&2; exit 1 ;; esac
            [ "${#sha}" -eq 40 ] || [ "${#sha}" -eq 64 ] || { echo "Invalid SHA length" >&2; exit 1; }
          done
          git check-ref-format "refs/heads/${BASE_REF}"

          # Bare Git: fetch only objects/refs, no checkout, no hooks.
          trusted_tmp="$(mktemp -d "${RUNNER_TEMP:-/tmp}/ordnung-trusted.XXXXXX")"
          chmod 700 "$trusted_tmp"
          bare="$trusted_tmp/repo.git"
          git init --bare --quiet "$bare"
          git -C "$bare" symbolic-ref HEAD refs/heads/ordnung-unborn
          git -C "$bare" remote add origin "https://github.com/${GITHUB_REPOSITORY}.git"
          cat > "$trusted_tmp/askpass.sh" <<'EOF'
          #!/bin/sh
          case "$1" in
            Username*) printf '%s\n' "x-access-token" ;;
            *) printf '%s\n' "$ORDNUNG_GIT_TOKEN" ;;
          esac
          EOF
          chmod 700 "$trusted_tmp/askpass.sh"
          GIT_ASKPASS="$trusted_tmp/askpass.sh" GIT_TERMINAL_PROMPT=0 \
            git -C "$bare" -c core.hooksPath=/dev/null fetch --quiet --no-tags --no-write-fetch-head origin \
              "+refs/heads/${BASE_REF}:refs/ordnung/base" \
              "+refs/pull/${PR_NUMBER}/head:refs/ordnung/head"
          test "$(git -C "$bare" rev-parse --verify 'refs/ordnung/head^{commit}')" = "$HEAD_SHA"
          git -C "$bare" cat-file -e "${BASE_SHA}^{commit}"
          git -C "$bare" merge-base --is-ancestor "$BASE_SHA" refs/ordnung/base

          # Generate the report in the protected job itself: no PR artifact, no PR code.
          report_dir="$trusted_tmp/report"
          empty_cwd="$trusted_tmp/cwd"
          mkdir -m 700 "$report_dir" "$empty_cwd"
          set +e
          (
            set -C
            cd "$empty_cwd"
            unset GIT_WORK_TREE GIT_INDEX_FILE
            GIT_DIR="$bare" GIT_TERMINAL_PROMPT=0 GIT_OPTIONAL_LOCKS=0 \
              ordnung check --base "$BASE_SHA" --head "$HEAD_SHA" --format json \
              > "$report_dir/ordnung-report.json"
          )
          code=$?
          set -e
          case "$code" in 0|1|2) ;; *) echo "Unexpected ordnung exit code: $code" >&2; exit 1 ;; esac
          test ! -L "$report_dir/ordnung-report.json"
          test -f "$report_dir/ordnung-report.json"

          # Publish the trusted result; the tool verifies the current PR head SHA.
          python3 tools/ordnung_comment.py publish \
            --report "$report_dir/ordnung-report.json" \
            --kind github --server-url https://github.com \
            --repo "$GITHUB_REPOSITORY" --number "$PR_NUMBER" \
            --head-sha "$HEAD_SHA" --bot-login "ordnung-bot[bot]" \
            --check-exit-code "$code" --apply
```

Notes on the GitHub pattern:

- `ordnung` must be preinstalled and pinned in the runner image (`command -v ordnung` points to the
  trusted installation, not to a PR directory). Pin actions to fixed commit SHAs. Use
  `pull_request_target` only if the base branch is protected and the workflow never checks out,
  builds, or tests PR code, nor starts scripts from it. When in doubt, run the same bare Git step in
  a separate, even more strictly controlled pipeline.
- `ORDNUNG_COMMENT_TOKEN` should be the token of a dedicated bot account/GitHub App (for
  `GITHUB_TOKEN`, use `--bot-login "github-actions[bot]"`). `ORDNUNG_GIT_TOKEN` is used only for the
  read-only fetch; a separate read-only token can be used for it. Both tokens are passed only via the
  environment, never written to URLs or logs.
- The helper tool comes from the reviewed base commit (`github.event.pull_request.base.sha`) and is
  not loaded from the PR. The PR head is fetched exclusively as a Git object and statically analyzed
  by `ordnung`.
- `github.event.pull_request` provides the PR number, head/base SHA, and base ref as trusted event
  metadata. The PR cannot forge these values via files in the PR. The helper tool additionally checks
  the current PR head SHA via API before writing.
- For closed or force-pushed PRs, the fetch/ref comparison may fail; in that case the job aborts
  without writing.

### GitLab: protected pipeline on the default branch with bare Git

The publish job does **not** run in an MR pipeline (whose `.gitlab-ci.yml` and code come from the MR).
It belongs in a protected pipeline on the default branch, e.g. manually via "Run pipeline" or via a
trusted API/trigger call. `ORDNUNG_COMMENT_TOKEN` and `ORDNUNG_GIT_READ_TOKEN` are **protected and
masked**; MR pipelines do not receive them. Optional MR check jobs have no secrets and no
write-capable tokens; their report is never accepted by `--apply`.

```yaml
ordnung-publish:
  stage: deploy
  # Only a protected default-branch pipeline, e.g. triggered manually/via API; never an MR pipeline.
  rules:
    - if: '$CI_PIPELINE_SOURCE == "web" && $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH && $ORDNUNG_PUBLISH == "1"'
  variables:
    GIT_STRATEGY: fetch
  script:
    - |
      set -eu
      # Trusted inputs (e.g. manual/API); never from an MR artifact.
      case "${ORDNUNG_MR_IID:-}" in ''|*[!0-9]*) echo "Invalid MR IID" >&2; exit 1 ;; esac
      for sha in "${ORDNUNG_HEAD_SHA:-}" "${ORDNUNG_BASE_SHA:-}"; do
        case "$sha" in *[!0-9a-f]*) echo "Invalid SHA" >&2; exit 1 ;; esac
        [ "${#sha}" -eq 40 ] || [ "${#sha}" -eq 64 ] || { echo "Invalid SHA length" >&2; exit 1; }
      done
      git check-ref-format "refs/heads/${ORDNUNG_BASE_REF:-}"

      # Bare Git: fetch only objects/refs, no checkout of the MR head, no hooks.
      trusted_tmp="$(mktemp -d "${TMPDIR:-/tmp}/ordnung-trusted.XXXXXX")"
      chmod 700 "$trusted_tmp"
      bare="$trusted_tmp/repo.git"
      git init --bare --quiet "$bare"
      git -C "$bare" symbolic-ref HEAD refs/heads/ordnung-unborn
      git -C "$bare" remote add origin "${CI_SERVER_URL}/${CI_PROJECT_PATH}.git"
      cat > "$trusted_tmp/askpass.sh" <<'EOF'
      #!/bin/sh
      case "$1" in
        Username*) printf '%s\n' "oauth2" ;;
        *) printf '%s\n' "$ORDNUNG_GIT_READ_TOKEN" ;;
      esac
      EOF
      chmod 700 "$trusted_tmp/askpass.sh"
      GIT_ASKPASS="$trusted_tmp/askpass.sh" GIT_TERMINAL_PROMPT=0 \
        git -C "$bare" -c core.hooksPath=/dev/null fetch --quiet --no-tags --no-write-fetch-head origin \
          "+refs/heads/${ORDNUNG_BASE_REF}:refs/ordnung/base" \
          "+refs/merge-requests/${ORDNUNG_MR_IID}/head:refs/ordnung/head"
      test "$(git -C "$bare" rev-parse --verify 'refs/ordnung/head^{commit}')" = "$ORDNUNG_HEAD_SHA"
      git -C "$bare" cat-file -e "${ORDNUNG_BASE_SHA}^{commit}"
      git -C "$bare" merge-base --is-ancestor "$ORDNUNG_BASE_SHA" refs/ordnung/base

      # Generate the report in the protected job itself: no MR artifact, no MR code.
      report_dir="$trusted_tmp/report"
      empty_cwd="$trusted_tmp/cwd"
      mkdir -m 700 "$report_dir" "$empty_cwd"
      set +e
      (
        set -C
        cd "$empty_cwd"
        unset GIT_WORK_TREE GIT_INDEX_FILE
        GIT_DIR="$bare" GIT_TERMINAL_PROMPT=0 GIT_OPTIONAL_LOCKS=0 \
          ordnung check --base "$ORDNUNG_BASE_SHA" --head "$ORDNUNG_HEAD_SHA" --format json \
          > "$report_dir/ordnung-report.json"
      )
      code=$?
      set -e
      case "$code" in 0|1|2) ;; *) echo "Unexpected ordnung exit code: $code" >&2; exit 1 ;; esac
      test ! -L "$report_dir/ordnung-report.json"
      test -f "$report_dir/ordnung-report.json"

      # The tool verifies the current MR SHA (sha) against ORDNUNG_HEAD_SHA before writing.
      python3 tools/ordnung_comment.py publish \
        --report "$report_dir/ordnung-report.json" \
        --kind gitlab --server-url "$CI_SERVER_URL" \
        --repo "$CI_PROJECT_PATH" --number "$ORDNUNG_MR_IID" \
        --head-sha "$ORDNUNG_HEAD_SHA" --bot-login "$ORDNUNG_BOT_LOGIN" \
        --check-exit-code "$code" --apply
```

Notes on the GitLab pattern:

- `ORDNUNG_MR_IID`, `ORDNUNG_HEAD_SHA`, `ORDNUNG_BASE_SHA`, and `ORDNUNG_BASE_REF` must come from a
  trusted source (manually approved pipeline or server-side API query), never from an MR job, MR
  artifact, or MR variable. The helper tool verifies the current MR head (`sha`) via API before
  writes; `diff_refs.head_sha` is only a fallback if `sha` is missing.
- `ORDNUNG_GIT_READ_TOKEN` is a read-only token (`read_repository`, e.g. a project/group access
  token; askpass username may be `oauth2` or `gitlab-ci-token` for `CI_JOB_TOKEN`).
  `ORDNUNG_COMMENT_TOKEN` is a separate bot token. Both are protected/masked and available only in
  the protected default-branch context. MR pipelines and fork jobs must receive neither;
  do not grant write permissions to `CI_JOB_TOKEN` in MR jobs.
- The runner checks out only the trusted default-branch commit to obtain `tools/ordnung_comment.py`.
  MR refs are fetched exclusively as Git objects into the bare repository, never checked out as a
  worktree or executed. `ordnung` must be trustworthily installed in the runner image.
- `refs/merge-requests/:iid/head` must be provided by the GitLab server for the fetch; if the ref
  comparison or fetch fails, nothing is written.

## Tests

The tests are fully offline, use only `unittest`, and inject a mock transport. No real GitHub/GitLab
API calls are made (not even against local servers).

```sh
python3 -m unittest discover -s tools -p 'test_*.py' -v
# alternatively:
python3 tools/test_ordnung_comment.py
```

Covered areas include GitHub/GitLab rendering with encoded line links, escaping of
Markdown/HTML/mentions/bidi characters, strict report and parameter validation (including
`--report` symlink rejection), dry runs without token or network access, mandatory
`--check-exit-code` for `--apply` (missing, `2`, and an empty report with `1` are rejected), token
redaction in errors, head SHA checks before and immediately before writing, GitLab SHA priority
(`sha` before `diff_refs.head_sha`), ignoring foreign authors, in-place updates, resolved status,
pagination, and resolving duplicate bot comments.

## Limitations and deliberate design decisions

- **Report provenance is the decisive trust boundary:** The tool cannot determine whether a JSON
  report really comes from the trusted `ordnung` run for the specified SHA. A forged `[]` with
  `--check-exit-code 0` marks the comment as "resolved" and thereby closes existing findings.
  Therefore, `--apply` is permitted only with a report generated by the protected job itself. The
  examples above deliberately do not use PR artifacts. If the chain of trust is broken (e.g. base
  branch unprotected, workflow or runner image modifiable by the PR, `ordnung`/Git/helper from the
  PR, secrets in the untrusted job), the tool offers no protection against forged findings.
- **Bare Git assumptions:** The protected job needs the full history, or at least the necessary
  commits from both sides (merge base), for `--base` and `--head` to work. The Git server must
  provide the base refs and PR/MR head refs used; this may differ for forks or self-hosted servers.
  If the base SHA is not an ancestor of the base ref (force push) or the head ref is not exactly the
  expected SHA (force push/new push), the job aborts. `ordnung` must support `--head` and be
  trustworthily installed. Do not use `--llm` (no network/model calls with PR content), `--repro` (no
  containers/tests), or `--config` from untrusted locations; the base configuration `.ordnung.toml`
  comes from the protected base commit. Static analysis does not execute PR code, but it does expect
  an intact, trusted Git and operating system.
- **Base freshness:** The base SHA may come from the event and be older than the current target
  branch, as long as it is verified as an ancestor of the base ref. The review then refers to that
  base (merge base from base and head). Progress on the target branch is not automatically picked up
  without a new trigger; a renewed trusted run with current values corrects this. The head SHA is
  additionally verified by the helper tool against the current PR/MR state.
- **GitHub `pull_request_target`:** This trigger gives the workflow originating from the base branch
  write permissions and secrets. It is justifiable only if the base branch is protected and the
  workflow never checks out, builds, or tests PR code, nor calls PR scripts. No PR checkout actions,
  no `ordnung` from the PR, no artifacts as report. If you cannot guarantee this separation, run the
  same bare Git step in an isolated trusted pipeline with manual approval.
- **GitLab protection:** MR pipelines are untrusted; the publish job must run in a protected
  default-branch pipeline triggered by a maintainer or a trusted service. Protected/masked variables
  must not reach MR or fork pipelines. Verify that the runner and image used are trusted (no shared
  runner with untrusted jobs without isolation) and that the default branch is protected.
- **One conversation comment, no native review threads:** An issue/PR comment (GitHub
  `issues/{n}/comments`) or an MR note (GitLab `merge_requests/{iid}/notes`) is maintained. "Resolved"
  is a status in the comment text; native GitHub review threads are not resolved, and GitLab
  discussions are not marked as resolved. Inline comments on individual diffs are not part of this
  tool.
- **Residual TOCTOU risk:** The head SHA is checked before listing and immediately before writing.
  The platform APIs offer no conditional write operation with SHA verification for comments; if the
  branch moves between the last check and the write call, the comment may briefly show an outdated
  state. The next run corrects this; on the next check, the SHA verification prevents writing
  against the wrong state.
- **Only `https`, no redirects:** HTTP servers are rejected. GitHub is addressed at
  `https://api.github.com` (for `https://github.com`), otherwise `<server>/api/v3`; GitLab at
  `<server>/api/v4`. Self-hosted servers must receive their web base explicitly.
- **GitLab token type:** The `PRIVATE-TOKEN` header is used; OAuth bearer tokens for GitLab are not
  supported.
- **No retries, no rate-limit handling:** API errors result in exit code 2. With more than 2,000
  comments on a PR/MR, listing aborts instead of paginating indefinitely.
- **Report limits:** Maximum 8 MiB, 5,000 findings; individual fields at most 1,024 (path), 256
  (rule), or 8,000 characters (message/suggestion). The comment is truncated at 60,000 characters;
  the number of omitted findings is stated at the end. Findings are not reordered; they are shown in
  the order of the `ordnung` output.
- **Mandatory exit code:** `publish --apply` strictly requires `--check-exit-code 0` or `1` and aborts
  before any token or network access if the value is missing, if it is `2`, or if the findings array
  is empty with `1`. `render` and the dry run remain usable without an exit code and are pure
  previews: without a value, an incomplete `ordnung` run (exit code 2, e.g. an AI error with an empty
  result) cannot be detected there. If the code is provided there, the same rules apply (`2` and
  empty with `1` are rejected).
- **Symlinks and file types:** The tool rejects symlinks and non-regular files for `--report` via
  `O_NOFOLLOW`. The examples create reports and outputs in fresh directories owned only by the job,
  with `noclobber`, and check file types. Shell redirections outside the tool, `--output` paths, and
  runner/CI configuration must be kept secure by other means; the tool cannot secure unsafe shell
  flows or compromised runners.
- **No protection against a compromised protected job:** The trusted `ordnung`, Git, and runner are
  also assumptions. Whoever controls the protected job, the runner image, or the base/default branch
  also controls the findings and the bot.
