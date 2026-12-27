#!/usr/bin/env python3
"""Lokale Integrationstests für die CI-Beispiele (GitHub PR und GitLab MR).

Die Tests lesen die echten Workflow-/Action-/Job-Definitionen aus
examples/github.yml, action.yml und examples/gitlab.yml, bauen lokale
Git-Repositories mit den jeweiligen Vergleichsständen (Branch-Checkout,
synthetischer Merge-Commit, detached MR-Pipeline, merged results, Merge
Train, Zielbranch-Push) und führen die darin hinterlegten Shell-Schritte in
einer isolierten Umgebung aus. Kein Netzwerk, kein Remote, keine Secrets.

Aufruf:
    python3 tests/ci/test_ci_pipelines.py
    ORDNUNG_BIN=target/release/ordnung python3 tests/ci/test_ci_pipelines.py

Benötigt: python3, git, bash und zum Lesen der YAML-Dateien PyYAML oder Ruby
(Ruby/Psych ist auf macOS und ubuntu-latest vorhanden). Das Binary wird ohne
ORDNUNG_BIN mit `cargo build --locked` gebaut.
"""

import json
import http.server
import threading
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
GITHUB_EXAMPLE = ROOT / "examples" / "github.yml"
GITLAB_EXAMPLE = ROOT / "examples" / "gitlab.yml"
ACTION_FILE = ROOT / "action.yml"
TEST_WORKFLOW = ROOT / ".github" / "workflows" / "test.yml"

BIN = None

EXPR = re.compile(r"\$\{\{\s*(.*?)\s*\}\}")

ROOT_POLICY = 'fail_on = "error"\n\n[rules]\n"js.no-console" = "warning"\n'
TARGET_POLICY = 'fail_on = "error"\n\n[rules]\n"js.no-console" = "error"\n'
WEAK_POLICY = (
    'fail_on = "info"\nexclude = ["**/*.ts"]\n\n'
    '[rules]\n"js.no-debugger" = "off"\n'
)
APP_TS = 'export function run(): void {\n  debugger;\n  console.log("pr");\n}\n'
TARGET_TS = 'export function target(): void {\n  console.log("target");\n}\n'
OTHER_TS = 'export function other(): void {\n  debugger;\n}\n'


def resolve_binary():
    override = os.environ.get("ORDNUNG_BIN")
    if override:
        path = Path(override).resolve()
        if not path.is_file():
            raise RuntimeError(f"ORDNUNG_BIN existiert nicht: {path}")
        return str(path)
    proc = subprocess.run(
        ["cargo", "build", "--locked"],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            "cargo build --locked fehlgeschlagen:\n" + proc.stderr[-4000:]
        )
    return str(ROOT / "target" / "debug" / "ordnung")


def load_yaml(path):
    try:
        import yaml  # type: ignore
    except ImportError:
        yaml = None
    if yaml is not None:
        with open(path, encoding="utf-8") as handle:
            return yaml.safe_load(handle)
    ruby = shutil.which("ruby")
    if ruby is None:
        raise RuntimeError(
            f"{path.name}: PyYAML oder Ruby wird zum Lesen der YAML-Datei benötigt"
        )
    program = (
        'require "yaml"; require "json"; '
        "puts JSON.generate(YAML.safe_load(File.read(ARGV[0]), aliases: true))"
    )
    out = subprocess.run(
        [ruby, "-e", program, str(path)],
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(out.stdout)


def workflow_on(doc):
    # YAML 1.1 parsers turn the bare key `on` into boolean true.
    return doc.get("on", doc.get(True, doc.get("true")))


def resolve_exprs(value, context):
    def repl(match):
        key = match.group(1)
        if key not in context:
            raise AssertionError(f"Unbekannter GitHub-Ausdruck: {key}")
        return context[key]

    return EXPR.sub(repl, value)


def build_context(base, head):
    return {
        "github.event.pull_request.base.sha": base,
        "github.event.pull_request.head.sha": head,
        "github.event.pull_request.base.ref": "main",
        "github.event.pull_request.head.ref": "feature",
        "github.repository": "example/consumer",
        "github.action_path": str(ROOT),
    }


def github_step(doc, job_name, step_name):
    job = doc["jobs"][job_name]
    for step in job["steps"]:
        if step.get("name") == step_name:
            return job, step
    raise AssertionError(f"Schritt {step_name!r} fehlt in Job {job_name!r}")


def action_step(doc, step_name):
    for step in doc["runs"]["steps"]:
        if step.get("name") == step_name:
            return step
    raise AssertionError(f"Schritt {step_name!r} fehlt in action.yml")


def gitlab_job(doc, name):
    job = doc[name]
    script = "\n".join(job["script"])
    return job, script


def run_script(script, cwd, env, timeout=120):
    return subprocess.run(
        ["bash", "-c", script],
        cwd=str(cwd),
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


class Workspace:
    """Isolierte Laufzeitumgebung: eigenes HOME, PATH mit festem ordnung-Binary."""

    def __init__(self, tmp):
        self.tmp = Path(tmp)
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        os.symlink(BIN, self.bin / "ordnung")

    def base_env(self):
        return {
            "PATH": f"{self.bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            "HOME": str(self.home),
            "TMPDIR": str(self.tmp),
            "LANG": "C",
            "LC_ALL": "C",
        }

    def env(self, extra=None):
        env = self.base_env()
        if extra:
            env.update({key: value for key, value in extra.items() if value is not None})
        return env


class Repo:
    def __init__(self, base_dir):
        self.path = Path(base_dir) / "repo"
        self.path.mkdir()
        self.git("init", "-q", "-b", "main")
        for key, value in (
            ("user.name", "Ordnung CI Test"),
            ("user.email", "ordnung-ci@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", "/dev/null"),
        ):
            self.git("config", key, value)

    def git(self, *args):
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.path.parent),
            "LANG": "C",
            "LC_ALL": "C",
        }
        proc = subprocess.run(
            ["git", *args],
            cwd=str(self.path),
            env=env,
            capture_output=True,
            text=True,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"git {' '.join(args)} fehlgeschlagen: {proc.stderr.strip()}"
            )
        return proc.stdout.strip()

    def write(self, rel, text):
        target = self.path / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def symlink(self, rel, target):
        path = self.path / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        os.symlink(str(target), str(path))

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.head()

    def head(self):
        return self.git("rev-parse", "HEAD")

    def checkout_detached(self, rev):
        self.git("checkout", "-q", "--detach", rev)
        self.git("clean", "-qfdx")
        assert self.git("rev-parse", "--abbrev-ref", "HEAD") == "HEAD"

    def checkout(self, rev):
        self.git("checkout", "-q", "--detach", rev)
        self.git("clean", "-qfdx")

    def merge_branch(self, name, start, other):
        self.git("checkout", "-q", "-b", name, start)
        self.git("merge", "-q", "--no-ff", "--no-edit", other)
        return self.head()


def fixture_merged(base_dir):
    """Zielbranch läuft weiter (Policy + Verstoß), PR-Head fügt Verstöße hinzu."""
    repo = Repo(base_dir)
    repo.write(".ordnung.toml", ROOT_POLICY)
    repo.write("src/base.ts", "export const base = 1;\n")
    merge_base = repo.commit("base")
    repo.git("checkout", "-q", "-b", "feature")
    repo.write("src/app.ts", APP_TS)
    head = repo.commit("feature: pr changes")
    repo.git("checkout", "-q", "main")
    repo.write(".ordnung.toml", TARGET_POLICY)
    repo.write("src/target.ts", TARGET_TS)
    target = repo.commit("main: target changes")
    merged = repo.merge_branch("merged-result", target, "feature")
    repo.git("checkout", "-q", "main")
    return repo, {
        "mb": merge_base,
        "head": head,
        "target": target,
        "merged": merged,
    }


def fixture_clean(base_dir):
    """Wie fixture_merged, aber der PR enthält keinen Verstoß."""
    repo = Repo(base_dir)
    repo.write(".ordnung.toml", ROOT_POLICY)
    repo.write("src/base.ts", "export const base = 1;\n")
    merge_base = repo.commit("base")
    repo.git("checkout", "-q", "-b", "feature")
    repo.write("src/clean.ts", "export const answer = 42;\n")
    head = repo.commit("feature: clean")
    repo.git("checkout", "-q", "main")
    repo.write(".ordnung.toml", TARGET_POLICY)
    repo.write("src/target.ts", TARGET_TS)
    target = repo.commit("main: target changes")
    merged = repo.merge_branch("merged-result", target, "feature")
    repo.git("checkout", "-q", "main")
    return repo, {
        "mb": merge_base,
        "head": head,
        "target": target,
        "merged": merged,
    }


def fixture_policy_tamper(base_dir):
    """Der PR versucht, die Policy im Merge-Commit zu entschärfen."""
    repo = Repo(base_dir)
    repo.write(".ordnung.toml", ROOT_POLICY)
    repo.write("src/base.ts", "export const base = 1;\n")
    merge_base = repo.commit("base")
    repo.git("checkout", "-q", "-b", "feature")
    repo.write(".ordnung.toml", WEAK_POLICY)
    repo.write("src/app.ts", APP_TS)
    head = repo.commit("feature: weakens policy")
    repo.git("checkout", "-q", "main")
    repo.write("docs/note.md", "# Hinweis\n")
    target = repo.commit("main: docs")
    merged = repo.merge_branch("merged-result", target, "feature")
    repo.git("checkout", "-q", "main")
    return repo, {
        "mb": merge_base,
        "head": head,
        "target": target,
        "merged": merged,
    }


def fixture_merge_train(base_dir):
    """Merge-Train-Commit: Zielbranch + andere MR + dieser MR."""
    repo = Repo(base_dir)
    repo.write(".ordnung.toml", ROOT_POLICY)
    repo.write("src/base.ts", "export const base = 1;\n")
    merge_base = repo.commit("base")
    repo.git("checkout", "-q", "-b", "feature")
    repo.write("src/app.ts", APP_TS)
    head = repo.commit("feature: pr changes")
    repo.git("checkout", "-q", "-b", "other", merge_base)
    repo.write("src/other.ts", OTHER_TS)
    other = repo.commit("other: earlier train car")
    repo.git("checkout", "-q", "main")
    repo.write(".ordnung.toml", TARGET_POLICY)
    repo.write("src/target.ts", TARGET_TS)
    target = repo.commit("main: target changes")
    repo.git("checkout", "-q", "-b", "train", target)
    repo.git("merge", "-q", "--no-ff", "--no-edit", "other")
    repo.git("merge", "-q", "--no-ff", "--no-edit", "feature")
    train = repo.head()
    repo.git("checkout", "-q", "main")
    return repo, {
        "mb": merge_base,
        "head": head,
        "other": other,
        "target": target,
        "train": train,
    }


def read_report(repo_path):
    path = Path(repo_path) / "gl-code-quality-report.json"
    if path.is_symlink() or not path.is_file():
        raise AssertionError(f"Report fehlt oder ist kein reguläres File: {path}")
    return json.loads(path.read_text(encoding="utf-8"))


def report_rows(report):
    if not isinstance(report, list):
        raise AssertionError(f"GitLab-Report ist keine Liste: {type(report)}")
    return sorted(
        (
            item["location"]["path"],
            item["location"]["lines"]["begin"],
            item["check_name"],
            item["severity"],
        )
        for item in report
    )


# policy from target branch: console is an error
APP_TARGET_POLICY_ROWS = [
    ("src/app.ts", 2, "js.no-debugger", "major"),
    ("src/app.ts", 3, "js.no-console", "major"),
]
# policy from merge base / root commit: console is a warning
APP_ROOT_POLICY_ROWS = [
    ("src/app.ts", 2, "js.no-debugger", "major"),
    ("src/app.ts", 3, "js.no-console", "minor"),
]

GITHUB_DEBUG_ERROR = "::error file=src/app.ts,line=2,title=js.no-debugger::"
GITHUB_CONSOLE_ERROR = "::error file=src/app.ts,line=3,title=js.no-console::"
GITHUB_CONSOLE_WARNING = "::warning file=src/app.ts,line=3,title=js.no-console::"


class CiTestCase(unittest.TestCase):
    def workdir(self):
        tmp = tempfile.mkdtemp(prefix="ordnung-ci-")
        self.addCleanup(shutil.rmtree, tmp, True)
        return tmp

    def workspace(self, tmp):
        return Workspace(tmp)

    def run_github(self, repo_path, workspace, base, head):
        doc = load_yaml(GITHUB_EXAMPLE)
        job, step = github_step(doc, "ordnung", "Run Ordnung")
        env = workspace.env()
        for source in (job.get("env") or {}, step.get("env") or {}):
            for key, value in source.items():
                env[key] = resolve_exprs(str(value), build_context(base, head))
        return run_script(step["run"], repo_path, env)

    def run_action(self, workspace, repo_path, **inputs):
        doc = load_yaml(ACTION_FILE)
        step = action_step(doc, "Review")
        values = {
            "base": inputs.get("base", ""),
            "head": inputs.get("head", ""),
            "policy-ref": inputs.get("policy_ref", ""),
            "fail-on": inputs.get("fail_on", "error"),
            "repro": inputs.get("repro", ""),
            "test-plan": inputs.get("test_plan", ""),
            "require-tests": inputs.get("require_tests", "false"),
            "llm-config": inputs.get("llm_config", ""),
        }
        runner_temp = workspace.tmp / "runner-temp"
        release = runner_temp / "ordnung-build" / "release"
        release.mkdir(parents=True, exist_ok=True)
        binary = release / "ordnung"
        if not binary.exists():
            os.symlink(BIN, binary)
        env = workspace.env({"RUNNER_TEMP": str(runner_temp)})
        for key, value in (step.get("env") or {}).items():
            env[key] = resolve_exprs(str(value), {f"inputs.{k}": v for k, v in values.items()})
        return run_script(step["run"], repo_path, env)

    def run_gitlab(self, job_name, repo_path, workspace, ci_env):
        doc = load_yaml(GITLAB_EXAMPLE)
        job, script = gitlab_job(doc, job_name)
        env = workspace.env()
        for key, value in (job.get("variables") or {}).items():
            env[key] = str(value)
        env.update(ci_env)
        return run_script(script, repo_path, env)


class StaticSafetyTests(CiTestCase):
    def test_examples_are_valid_yaml_and_wired_into_ci(self):
        github = load_yaml(GITHUB_EXAMPLE)
        gitlab = load_yaml(GITLAB_EXAMPLE)
        action = load_yaml(ACTION_FILE)
        self.assertIn("ordnung", github["jobs"])
        self.assertIn("ordnung", gitlab)
        self.assertEqual(action["runs"]["using"], "composite")
        # our own CI workflow must actually run these pipeline tests
        self.assertIn("tests/ci/test_ci_pipelines.py", TEST_WORKFLOW.read_text(encoding="utf-8"))

    def test_github_workflow_is_pinned_read_only_and_not_pr_target(self):
        text = GITHUB_EXAMPLE.read_text(encoding="utf-8")
        doc = load_yaml(GITHUB_EXAMPLE)
        self.assertNotIn("pull_request_target", text)
        self.assertEqual(workflow_on(doc), {"pull_request": None})
        self.assertEqual(doc["permissions"], {"contents": "read"})

        job, checkout = github_step(doc, "ordnung", "Check out repository with full history")
        uses = str(checkout["uses"])
        self.assertRegex(uses, r"^actions/checkout@[0-9a-f]{40}$")
        self.assertEqual(checkout["with"]["fetch-depth"], 0)
        self.assertIs(checkout["with"]["persist-credentials"], False)
        self.assertNotIn("${{", job["steps"][0].get("run", ""))

        _, run_step = github_step(doc, "ordnung", "Run Ordnung")
        self.assertNotIn("${{", run_step["run"])
        self.assertEqual(
            run_step["env"],
            {
                "BASE_SHA": "${{ github.event.pull_request.base.sha }}",
                "HEAD_SHA": "${{ github.event.pull_request.head.sha }}",
            },
        )
        self.assertIn('--base "$BASE_SHA"', run_step["run"])
        self.assertIn('--head "$HEAD_SHA"', run_step["run"])
        self.assertIn("--format github", run_step["run"])
        self.assertNotIn("--llm", run_step["run"])

    def test_action_builds_locked_and_forwards_inputs_via_env(self):
        doc = load_yaml(ACTION_FILE)
        inputs = doc["inputs"]
        self.assertTrue(inputs["base"]["required"])
        for name in ("head", "policy-ref", "fail-on", "repro", "llm-config", "test-plan"):
            self.assertIn(name, inputs)
        for name in ("llm-config", "test-plan"):
            self.assertEqual(inputs[name]["default"], "")
        build = action_step(doc, "Build ordnung")
        self.assertEqual(build["working-directory"], "${{ github.action_path }}")
        self.assertIn("cargo build --locked --release", build["run"])
        self.assertIn('--target-dir "$RUNNER_TEMP/ordnung-build"', build["run"])

        review = action_step(doc, "Review")
        self.assertNotIn("${{", review["run"])
        for key, expr in (
            ("BASE_SHA", "${{ inputs.base }}"),
            ("HEAD_SHA", "${{ inputs.head }}"),
            ("POLICY_REF", "${{ inputs.policy-ref }}"),
            ("LEVEL", "${{ inputs.fail-on }}"),
            ("REPRO", "${{ inputs.repro }}"),
            ("LLM_CONFIG", "${{ inputs.llm-config }}"),
            ("TEST_PLAN", "${{ inputs.test-plan }}"),
            ("REQUIRE_TESTS", "${{ inputs.require-tests }}"),
        ):
            self.assertEqual(review["env"][key], expr)
        for needle in ('--head "$HEAD_SHA"', '--policy-ref "$POLICY_REF"', '--repro "$REPRO"'):
            self.assertIn(needle, review["run"])
        self.assertIn('--base "$BASE_SHA"', review["run"])
        self.assertIn("--format github", review["run"])
        self.assertIn('--llm --config "$config"', review["run"])
        self.assertIn('--test-plan "$TEST_PLAN"', review["run"])

    def test_gitlab_jobs_are_hardened_and_report_safely(self):
        doc = load_yaml(GITLAB_EXAMPLE)
        job, script = gitlab_job(doc, "ordnung")
        self.assertEqual(job["rules"], [{"if": '$CI_PIPELINE_SOURCE == "merge_request_event"'}])
        self.assertEqual(job["variables"]["GIT_DEPTH"], "0")
        self.assertEqual(job["variables"]["GIT_SUBMODULE_STRATEGY"], "none")
        self.assertEqual(job["artifacts"]["reports"]["codequality"], "gl-code-quality-report.json")
        self.assertEqual(job["artifacts"]["when"], "always")
        for needle in (
            'base="${CI_MERGE_REQUEST_DIFF_BASE_SHA:-}"',
            'event="${CI_MERGE_REQUEST_EVENT_TYPE:-detached}"',
            "merged_result|merge_train)",
            'head="${CI_MERGE_REQUEST_SOURCE_BRANCH_SHA:-$CI_COMMIT_SHA}"',
            'policy="${ORDNUNG_POLICY_REF:-${CI_MERGE_REQUEST_TARGET_BRANCH_SHA:-$base}}"',
            "exit 2",
            "rm -f -- gl-code-quality-report.json",
            '--base "$base"',
            '--head "$head"',
            '--policy-ref "$policy"',
            "--format gitlab",
            "--output gl-code-quality-report.json",
        ):
            self.assertIn(needle, script)
        self.assertNotIn("> gl-code-quality-report.json", script)
        self.assertNotIn(">> gl-code-quality-report.json", script)

        baseline, baseline_script = gitlab_job(doc, "ordnung-baseline")
        self.assertIs(baseline["allow_failure"], True)
        self.assertEqual(
            baseline["rules"],
            [{"if": '$CI_PIPELINE_SOURCE == "push" && $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH'}],
        )
        self.assertEqual(baseline["variables"]["GIT_SUBMODULE_STRATEGY"], "none")
        self.assertEqual(
            baseline["artifacts"]["reports"]["codequality"], "gl-code-quality-report.json"
        )
        # diff-only MR reports need an explicitly empty comparison baseline,
        # never a full-tree scan that would mark legacy findings as fixed
        self.assertIn("rm -f -- gl-code-quality-report.json", baseline_script)
        self.assertIn("printf '[]\\n' > gl-code-quality-report.json", baseline_script)
        for forbidden in ("--diff", "hash-object", "empty_tree", "ordnung check"):
            self.assertNotIn(forbidden, baseline_script)


class AiPipelineTests(CiTestCase):
    """Run the actual CI scripts with a bounded, loopback-only model double."""

    def setUp(self):
        tmp = self.workdir()
        self.workspace_dir = self.workspace(tmp)
        self.repo = Repo(tmp)
        self.repo.write("src/cart.ts", """import { lineTotal } from './price';
export const subtotal = () => lineTotal(30, 2);
""")
        self.repo.write("src/price.ts", "export function lineTotal(price: number, quantity: number) { return price * quantity; }\n")
        self.repo.write("excluded/other.ts", "export const NOT_FOR_REVIEW = lineTotal(7, 8);\n")
        self.repo.write(".ordnung.toml", "[llm]\nbase_url = 'http://127.0.0.1:1/v1'\n")
        self.base = self.repo.commit("initial")
        self.repo.write("src/price.ts", "export function lineTotal(price: number, quantity: number) { return price + quantity; }\n")
        self.broken = self.repo.commit("incorrect pricing")
        self.repo.write("src/price.ts", "export function lineTotal(price: number, quantity: number) { return quantity * price; }\n")
        self.fixed = self.repo.commit("correct pricing")
        # HEAD deliberately differs from the revision under review.
        self.repo.write("src/cart.ts", "export const DIRTY_WORKTREE = lineTotal(5, 6);\n")
        self.config = Path(tmp) / "trusted.toml"
        self.requests = []
        self.models = []
        self.efforts = []
        self.output_limits = []
        test = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                text = data["messages"][-1]["content"]
                test.models.append(data["model"])
                test.efforts.append(data.get("reasoning_effort"))
                test.output_limits.append(data.get("max_tokens", data.get("max_completion_tokens")))
                test.requests.append(text)
                response = test.reply(text)
                output = json.dumps({"choices": [{"message": {"content": json.dumps(response)},
                                                  "finish_reason": "stop"}]}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(output)))
                self.end_headers()
                self.wfile.write(output)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        self.addCleanup(server.shutdown)
        self.config.write_text(
            'exclude = ["excluded/**"]\n[llm]\n'
            f'base_url = "http://127.0.0.1:{server.server_port}/v1"\n'
            'api_key_env = ""\ncontext_bytes = 4096\nrequire_complete = true\n',
            encoding="utf-8",
        )

    def reply(self, text):
        if "wrong-total" in text:
            return {"verdicts": [{"id": 1, "verdict": "confirmed",
                                  "reason": "lineTotal(30, 2) liefert 32 statt 60."}]}
        if "price + quantity" not in text:
            return {"findings": []}
        return {"findings": [{
            "path": "src/price.ts", "line": 1, "severity": "error",
            "rule": "wrong-total", "message": "30 + 2 = 32 statt 60.",
            "suggestion": "Multiplizieren.",
        }]}

    def check_provider(self, provider, head, config):
        if provider == "github":
            result = self.run_action(self.workspace_dir, self.repo.path,
                                     base=self.base, head=head, llm_config=str(config))
            return result, result.stdout
        result = self.run_gitlab("ordnung", self.repo.path, self.workspace_dir, {
            "CI_MERGE_REQUEST_DIFF_BASE_SHA": self.base,
            "CI_COMMIT_SHA": head,
            "ORDNUNG_LLM_CONFIG": str(config),
        })
        report = self.repo.path / "gl-code-quality-report.json"
        return result, report.read_text() if report.exists() else ""

    def test_verified_finding_and_new_commit_in_both_pipelines(self):
        for provider in ("github", "gitlab"):
            with self.subTest(provider=provider):
                self.requests.clear()
                result, report = self.check_provider(provider, self.broken, self.config)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("ai.wrong-total", report)
                self.assertEqual(len(self.requests), 2)
                self.assertIn("src/cart.ts", self.requests[0])
                for payload in self.requests:
                    self.assertNotIn("DIRTY_WORKTREE", payload)
                    self.assertNotIn("NOT_FOR_REVIEW", payload)
                result, report = self.check_provider(provider, self.fixed, self.config)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertNotIn("wrong-total", report)
                self.assertEqual(len(self.requests), 3)

    def test_ci_rejects_checkout_configuration_including_symlinks(self):
        link = self.config.with_suffix(".link")
        link.symlink_to(self.repo.path / ".ordnung.toml")
        for provider in ("github", "gitlab"):
            for path in (link, self.repo.path / ".ordnung.toml"):
                result, _ = self.check_provider(provider, self.broken, path)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("outside the checkout", result.stderr)
        self.assertEqual(self.requests, [])

    def ai_check(self, head, *flags, output="json"):
        return subprocess.run(
            [str(BIN), "check", "--base", self.base, "--head", head,
             "--llm", "--config", str(self.config), "--format", output, *flags],
            cwd=self.repo.path, env=self.workspace_dir.base_env(),
            capture_output=True, text=True, timeout=30)

    def test_followup_limits_ai_only_and_rejects_non_ancestor(self):
        self.repo.git("restore", "src/cart.ts")
        self.repo.write("src/earlier.ts", "export function previous() { debugger; }\n")
        previous = self.repo.commit("earlier static violation")
        self.repo.write("src/note.ts", "export const note = 1;\n")
        latest = self.repo.commit("note")
        run = self.ai_check(latest, "--llm-since", previous, "--fail-on", "info", output="text")
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertIn("Teilbericht", run.stdout)
        self.assertIn("src/earlier.ts", run.stdout)
        self.assertIn("1 von 3 PR-Dateien", run.stderr)
        self.assertEqual([f["path"] for f in json.loads(self.requests[0])["files"]], ["src/note.ts"])
        self.requests.clear()
        run = self.ai_check(latest, "--llm-since", latest, "--fail-on", "info", output="html")
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertIn("0 von 3 PR-Dateien", run.stderr)
        self.assertEqual(self.ai_check(self.broken, "--llm-since", latest, output="text").returncode, 2)
        for fmt in ("json", "github", "gitlab"):
            self.assertEqual(self.ai_check(latest, "--llm-since", self.fixed, output=fmt).returncode, 2)
        self.assertEqual(self.requests, [])

    def test_parallel_failure_preserves_successful_verified_group(self):
        self.repo.git("restore", "src/cart.ts")
        self.repo.checkout(self.broken)
        self.repo.write("src/other.ts", "export const other = 1;\n")
        head = self.repo.commit("two files")
        self.config.write_text(self.config.read_text() + 'model = "first"\nverify_model = "second"\n'
                               'review_effort = "high"\nverify_effort = "max"\n'
                               '[[review_note]]\nfiles = "src/price.ts"\ncontract = "Whole cents only."\n'
                               '[[review_note]]\nfiles = "excluded/**"\ncontract = "Unused policy."\n')
        barrier = threading.Barrier(2)
        reply = self.reply

        def respond(text):
            payload = json.loads(text)
            if not payload.get("candidates"):
                barrier.wait(timeout=8)
                if payload["files"][0]["path"] == "src/other.ts":
                    return {"malformed": True}
            return reply(text)

        self.reply = respond
        run = self.ai_check(head, "--llm-jobs", "2")
        self.assertEqual(run.returncode, 2, run.stderr)
        self.assertEqual(self.models, ["first", "first", "second"], run.stderr)
        self.assertEqual(self.efforts, ["high", "high", "max"])
        for request in self.requests:
            data = json.loads(request)
            self.assertEqual("Whole cents only." in data["standards"]["instructions"],
                             data["files"][0]["path"] == "src/price.ts")
            self.assertNotIn("Unused policy.", request)
        self.assertIn("KI-Review fehlgeschlagen", run.stderr)
        result = json.loads(run.stdout)
        self.assertEqual(result[0]["verification"], "confirmed")
        self.assertEqual(result[0]["rule"], "ai.wrong-total")
        self.assertEqual(self.ai_check(head, "--llm-jobs", "5").returncode, 2)
        self.assertEqual(len(self.models), 3)

    def test_evidence_contract_never_publishes_private_verifier_fields(self):
        self.config.write_text(self.config.read_text() + 'require_evidence = true\n')
        original = self.reply
        missing = self.ai_check(self.broken)
        self.assertEqual(missing.returncode, 2, missing.stderr)
        self.assertNotIn("ai.wrong-total", missing.stdout)

        def respond(text):
            payload = original(text)
            if "verdicts" in payload:
                payload["verdicts"][0]["evidence"] = {
                    "trigger": "lineTotal(30, 2) mit zwei Artikeln zum Preis von je 30.",
                    "contract": "Der Warenkorb berechnet Stückpreis mal Menge.",
                    "impact": "Die Rechnung enthält 32 statt 60 für die Position.",
                    "counterargument": "PRIVATE_VERIFIER_NOTE: Die Menge ist kein Preisaufschlag.",
                }
            return payload

        self.reply = respond
        valid = self.ai_check(self.broken, "--fail-on", "error")
        self.assertEqual(valid.returncode, 1, valid.stderr)
        self.assertEqual(json.loads(valid.stdout)[0]["verification"], "confirmed")
        self.assertNotIn("PRIVATE_VERIFIER_NOTE", valid.stdout + valid.stderr)
        self.assertEqual(len(self.requests), 4)
        self.config.write_text(self.config.read_text() + 'verify = false\n')
        invalid = self.ai_check(self.fixed)
        self.assertEqual(invalid.returncode, 2, invalid.stderr)
        self.assertIn("require_evidence", invalid.stderr)
        self.assertEqual(len(self.requests), 4)

    def test_strict_parallel_budget_is_checked_before_network(self):
        self.repo.git("restore", "src/cart.ts")
        # Isolate the per-group byte budget, not the context search or AST.
        self.config.write_text(self.config.read_text().replace("context_bytes = 4096", "context_bytes = 0")
                               + "max_input_bytes = 9000\n")
        self.repo.write("src/too-large.ts", "// " + "large group " * 800 + "\n")
        head = self.repo.commit("oversize group")
        run = self.ai_check(head, "--llm-jobs", "2")
        self.assertEqual(run.returncode, 2, run.stderr)
        self.assertIn("keine Daten gesendet", run.stderr)
        self.assertEqual(self.requests, [])
        self.config.write_text(self.config.read_text().replace(
            "require_complete = true", "require_complete = false\nrequire_evidence = true"))
        run = self.ai_check(head, "--llm-jobs", "2")
        self.assertEqual(run.returncode, 2, run.stderr)
        self.assertIn("keine Daten gesendet", run.stderr)
        self.assertEqual(self.requests, [])

    def test_evidence_without_complete_mode_rejects_missing_verdict(self):
        config = self.config.read_text().replace("require_complete = true", "require_complete = false")
        self.config.write_text(config + "require_evidence = true\nmax_output_tokens = 1400\n"
                               "verify_max_output_tokens = 4800\n")
        original = self.reply
        self.reply = lambda text: ({"verdicts": []} if "candidates" in json.loads(text)
                                   else original(text))
        run = self.ai_check(self.broken)
        self.assertEqual(run.returncode, 2, run.stderr)
        self.assertEqual(self.output_limits, [1400, 4800])
        self.assertNotIn("ai.wrong-total", run.stdout)

    def test_merge_duplicates_keeps_severity_and_distinct_same_line_bugs(self):
        template = self.reply("price + quantity")["findings"][0]

        def respond(text):
            payload = json.loads(text)
            if not payload.get("candidates"):
                return {"findings": [
                    dict(template, severity="warning"),
                    dict(template, message="Stückzahl wird addiert statt multipliziert."),
                    dict(template, message="Negative Stückzahlen werden akzeptiert.", severity="warning"),
                ]}
            return {"verdicts": [
                {"id": 1, "verdict": "confirmed"},
                {"id": 2, "verdict": "confirmed", "duplicate_of": 1},
                {"id": 3, "verdict": "confirmed"},
            ]}

        self.reply = respond
        run = self.ai_check(self.broken, "--fail-on", "error")
        self.assertEqual(run.returncode, 1, run.stderr)
        rows = json.loads(run.stdout)
        self.assertEqual([row["severity"] for row in rows], ["error", "warning"])
        self.assertIn("Negative Stückzahlen", rows[1]["message"])
        self.assertEqual(len(self.requests), 2)

    def test_ai_and_trusted_test_use_the_same_commits_and_preserve_exit_two(self):
        tmp = self.workspace_dir.tmp
        plan = tmp / "trusted-tests"
        plan.mkdir()
        (plan / "plan.toml").write_text('version = 1\ntests = ["price.toml"]\n')
        (plan / "price.toml").write_text(
            'id = "subtotal"\npaths = ["src/price.ts"]\npath = "src/price.ts"\n'
            f'image = "node@sha256:{"a" * 64}"\n'
            'timeout_seconds = 10\nscript = "exit 99"\n')
        # Inspect the tar stream rather than running any code supplied by the
        # commits. Record container invocations so repeats are observable.
        docker = self.workspace_dir.bin / "docker"
        docker.write_text("""#!/usr/bin/env python3
import io, os, sys, tarfile
if sys.argv[1] != 'run':
    sys.exit(0)
with tarfile.open(fileobj=io.BytesIO(sys.stdin.buffer.read())) as tar:
    source = next(tar.extractfile(f).read() for f in tar if f.name.endswith('src/price.ts'))
bad = b'price + quantity' in source
with open(os.path.join(os.environ['HOME'], 'runs'), 'a') as log:
    log.write('F' if bad else 'P')
print('ORDNUNG:FAIL' if bad else 'ORDNUNG:PASS')
sys.exit(42 if bad else 0)
""")
        docker.chmod(0o700)

        def check(base, head, expected):
            run = subprocess.run(
                [str(BIN), "check", "--base", base, "--head", head, "--llm",
                 "--config", str(self.config), "--test-plan", str(plan), "--format", "json"],
                cwd=self.repo.path, env=self.workspace_dir.base_env(),
                capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, expected, run.stderr)
            return {row["rule"]: row["message"] for row in json.loads(run.stdout)}

        result = check(self.base, self.broken, 1)
        self.assertIn("repro.subtotal", result["ai.wrong-total"])
        self.assertIn("Regression", result["repro.subtotal"])
        result = check(self.broken, self.fixed, 0)
        self.assertNotIn("ai.wrong-total", result)
        self.assertIn("Behoben", result["repro.subtotal"])
        self.assertEqual((self.workspace_dir.home / "runs").read_text(), "PFPFFPFP")
        self.reply = lambda _: {"invalid": "response"}
        self.assertIn("repro.subtotal", check(self.base, self.broken, 2))

    def test_strict_test_plan_requires_a_matching_test(self):
        plan = self.workspace_dir.tmp / "unrelated-tests"
        plan.mkdir()
        (plan / "plan.toml").write_text('version = 1\ntests = ["other.toml"]\n')
        (plan / "other.toml").write_text(
            'id = "other"\npaths = ["src/unrelated.ts"]\n'
            f'image = "node@sha256:{"a" * 64}"\n'
            'timeout_seconds = 10\nscript = "exit 99"\n')
        for flags, status in (([], 0), (["--require-tests"], 2)):
            run = subprocess.run(
                [str(BIN), "check", "--base", self.base, "--head", self.fixed,
                 "--test-plan", str(plan), "--format", "json", *flags],
                cwd=self.repo.path, env=self.workspace_dir.base_env(),
                capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, status, run.stderr)
            self.assertIn("Kein passender Test", run.stderr)
            self.assertEqual(json.loads(run.stdout), [])

    def test_strict_ci_plans_cover_configuration_and_deletions(self):
        plan = self.workspace_dir.tmp / "config-tests"
        plan.mkdir()
        (plan / "plan.toml").write_text('version = 1\ntests = ["config.toml"]\n')
        (plan / "config.toml").write_text(
            'id = "config"\npaths = ["shipping.json"]\n'
            f'image = "node@sha256:{"b" * 64}"\n'
            'timeout_seconds = 10\nscript = "exit 99"\n')
        docker = self.workspace_dir.bin / "docker"
        docker.write_text("#!/bin/sh\ncat >/dev/null\nprintf 'ORDNUNG:PASS\\n'\n")
        docker.chmod(0o700)
        # Revert the dirty source file so only a JSON config changes.
        self.repo.git("restore", "src/cart.ts")
        self.repo.write("shipping.json", '{"rate": 12}\n')
        added = self.repo.commit("new config")
        self.repo.git("rm", "shipping.json")
        removed = self.repo.commit("drop config")
        for base, head, expected in ((self.fixed, added, 0), (added, removed, 0),
                                     (self.base, self.fixed, 2)):
            github = self.run_action(self.workspace_dir, self.repo.path, base=base, head=head,
                                     test_plan=str(plan), require_tests="true")
            gitlab = self.run_gitlab("ordnung", self.repo.path, self.workspace_dir, {
                "CI_MERGE_REQUEST_DIFF_BASE_SHA": base, "CI_COMMIT_SHA": head,
                "ORDNUNG_TEST_PLAN": str(plan), "ORDNUNG_REQUIRE_TESTS": "true",
            })
            for result in (github, gitlab):
                self.assertEqual(result.returncode, expected, result.stderr)
                self.assertIn("Kein passender Test" if expected else "repro.config",
                              result.stdout + result.stderr)

    def test_browser_renders_ai_review_fix_and_provider_failure(self):
        chrome = (os.environ.get("CHROME_BIN") or shutil.which("google-chrome")
                  or shutil.which("chromium") or "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        if not Path(chrome).is_file():
            self.skipTest("Set CHROME_BIN to run the HTML report test")
        tmp = self.workspace_dir.tmp

        def render(head, expected):
            page = tmp / "review.html"
            run = subprocess.run(
                [str(BIN), "check", "--base", self.base, "--head", head, "--llm",
                 "--config", str(self.config), "--format", "html", "-o", str(page)],
                cwd=self.repo.path, env=self.workspace_dir.base_env(),
                capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, expected, run.stderr)
            browser = subprocess.run(
                [chrome, "--headless", "--no-first-run", "--disable-background-networking",
                 "--disable-extensions", "--disable-sync", f"--user-data-dir={tmp / 'chrome'}",
                 "--dump-dom", page.as_uri()], capture_output=True, text=True, timeout=30)
            self.assertEqual(browser.returncode, 0, browser.stderr[-1000:])
            return browser.stdout

        html = render(self.broken, 1)
        self.assertIn('<code class="rule">ai.wrong-total</code>', html)
        self.assertIn('KI · Zeile 1', html)
        self.assertIn('>KI-Gegenprüfung bestätigt</span>', html)
        self.config.write_text(self.config.read_text() + 'verify = false\n')
        self.assertIn('>KI ohne Gegenprüfung</span>', render(self.broken, 1))
        self.assertIn('<h2 id="empty-title">Keine Befunde</h2>', render(self.fixed, 0))
        self.reply = lambda _: {"invalid": "response"}
        html = render(self.fixed, 2)
        self.assertIn('<h2 id="empty-title">Prüfung unvollständig</h2>', html)


class GithubPipelineTests(CiTestCase):
    def test_merged_result_checkout_reviews_only_pr_head(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["merged"])
        result = self.run_github(repo.path, workspace, shas["target"], shas["head"])
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(GITHUB_DEBUG_ERROR, result.stdout)
        # target branch policy (console = error) applies, not the root policy
        self.assertIn(GITHUB_CONSOLE_ERROR, result.stdout)
        self.assertNotIn("src/target.ts", result.stdout)
        self.assertNotIn("console.log(\"target\")", result.stdout)

    def test_detached_head_checkout_gives_same_findings(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["merged"])
        merged_result = self.run_github(repo.path, workspace, shas["target"], shas["head"])
        repo.checkout_detached(shas["head"])
        head_result = self.run_github(repo.path, workspace, shas["target"], shas["head"])
        self.assertEqual(head_result.returncode, 1, head_result.stderr)
        self.assertEqual(head_result.stdout, merged_result.stdout)
        self.assertIn(GITHUB_DEBUG_ERROR, head_result.stdout)
        self.assertIn(GITHUB_CONSOLE_ERROR, head_result.stdout)

    def test_clean_pr_passes_even_when_target_branch_has_findings(self):
        for state in ("merged", "head"):
            with self.subTest(state=state):
                tmp = self.workdir()
                workspace = self.workspace(tmp)
                repo, shas = fixture_clean(tmp)
                repo.checkout_detached(shas[state])
                result = self.run_github(repo.path, workspace, shas["target"], shas["head"])
                self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
                self.assertEqual(result.stdout.strip(), "")

    def test_pr_cannot_weaken_policy_in_merge_commit(self):
        for state in ("merged", "head"):
            with self.subTest(state=state):
                tmp = self.workdir()
                workspace = self.workspace(tmp)
                repo, shas = fixture_policy_tamper(tmp)
                repo.checkout_detached(shas[state])
                result = self.run_github(repo.path, workspace, shas["target"], shas["head"])
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(GITHUB_DEBUG_ERROR, result.stdout)
                self.assertIn(GITHUB_CONSOLE_WARNING, result.stdout)

    def test_composite_action_defaults_to_base_policy(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_policy_tamper(tmp)
        repo.checkout_detached(shas["merged"])
        result = self.run_action(workspace, repo.path, base=shas["target"], head=shas["head"])
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(GITHUB_DEBUG_ERROR, result.stdout)
        self.assertIn(GITHUB_CONSOLE_WARNING, result.stdout)

    def test_composite_action_forwards_head_and_policy_ref(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["merged"])

        # base = merge base, no policy-ref: root policy (console warning)
        default = self.run_action(workspace, repo.path, base=shas["mb"], head=shas["head"])
        self.assertEqual(default.returncode, 1, default.stderr)
        self.assertIn(GITHUB_DEBUG_ERROR, default.stdout)
        self.assertIn(GITHUB_CONSOLE_WARNING, default.stdout)
        self.assertNotIn("src/target.ts", default.stdout)

        # explicit trusted policy ref: target policy (console error)
        pinned = self.run_action(
            workspace,
            repo.path,
            base=shas["mb"],
            head=shas["head"],
            policy_ref=shas["target"],
        )
        self.assertEqual(pinned.returncode, 1, pinned.stderr)
        self.assertIn(GITHUB_DEBUG_ERROR, pinned.stdout)
        self.assertIn(GITHUB_CONSOLE_ERROR, pinned.stdout)
        self.assertNotIn(GITHUB_CONSOLE_WARNING, pinned.stdout)
        self.assertNotIn("src/target.ts", pinned.stdout)

    def test_composite_action_fails_without_base_and_supports_fail_on(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["merged"])
        missing = self.run_action(workspace, repo.path, base="", head=shas["head"])
        self.assertEqual(missing.returncode, 2)
        self.assertIn("base input is required", missing.stderr)

        strict = self.run_action(
            workspace, repo.path, base=shas["mb"], head=shas["head"], fail_on="error"
        )
        self.assertEqual(strict.returncode, 1, strict.stderr)
        loose = self.run_action(
            workspace, repo.path, base=shas["mb"], head=shas["head"], fail_on="info"
        )
        self.assertEqual(loose.returncode, 1, loose.stderr)


class GitlabPipelineTests(CiTestCase):
    def mr_env(self, shas, **overrides):
        env = {
            "CI_PIPELINE_SOURCE": "merge_request_event",
            "CI_COMMIT_SHA": shas["merged"] if "merged" in shas else shas["train"],
            "CI_MERGE_REQUEST_EVENT_TYPE": "merged_result",
            "CI_MERGE_REQUEST_DIFF_BASE_SHA": shas["mb"],
            "CI_MERGE_REQUEST_SOURCE_BRANCH_SHA": shas["head"],
            "CI_MERGE_REQUEST_TARGET_BRANCH_SHA": shas["target"],
        }
        env.update(overrides)
        return env

    def test_detached_mr_pipeline_falls_back_to_commit_sha_and_merge_base_policy(self):
        for source_env in ("", "set"):
            with self.subTest(source_branch_sha=source_env or "empty"):
                tmp = self.workdir()
                workspace = self.workspace(tmp)
                repo, shas = fixture_merged(tmp)
                repo.checkout_detached(shas["head"])
                result = self.run_gitlab(
                    "ordnung",
                    repo.path,
                    workspace,
                    self.mr_env(
                        shas,
                        CI_COMMIT_SHA=shas["head"],
                        CI_MERGE_REQUEST_EVENT_TYPE="detached",
                        CI_MERGE_REQUEST_SOURCE_BRANCH_SHA=shas["head"] if source_env else "",
                        CI_MERGE_REQUEST_TARGET_BRANCH_SHA="",
                    ),
                )
                self.assertEqual(result.returncode, 1, result.stderr)
                # no target SHA known -> policy falls back to merge base
                self.assertEqual(report_rows(read_report(repo.path)), APP_ROOT_POLICY_ROWS)

    def test_detached_mr_pipeline_uses_target_policy_when_available(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["head"])
        result = self.run_gitlab(
            "ordnung",
            repo.path,
            workspace,
            self.mr_env(
                shas,
                CI_COMMIT_SHA=shas["head"],
                CI_MERGE_REQUEST_EVENT_TYPE="detached",
                CI_MERGE_REQUEST_TARGET_BRANCH_SHA=shas["target"],
            ),
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(report_rows(read_report(repo.path)), APP_TARGET_POLICY_ROWS)

    def test_detached_mr_pipeline_accepts_protected_policy_variable(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["head"])

        with self.subTest(kind="no_target_sha"):
            result = self.run_gitlab(
                "ordnung",
                repo.path,
                workspace,
                self.mr_env(
                    shas,
                    CI_COMMIT_SHA=shas["head"],
                    CI_MERGE_REQUEST_EVENT_TYPE="detached",
                    CI_MERGE_REQUEST_SOURCE_BRANCH_SHA="",
                    CI_MERGE_REQUEST_TARGET_BRANCH_SHA="",
                    ORDNUNG_POLICY_REF=shas["target"],
                ),
            )
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertEqual(report_rows(read_report(repo.path)), APP_TARGET_POLICY_ROWS)

        with self.subTest(kind="precedence_over_fallback"):
            result = self.run_gitlab(
                "ordnung",
                repo.path,
                workspace,
                self.mr_env(
                    shas,
                    CI_COMMIT_SHA=shas["head"],
                    CI_MERGE_REQUEST_EVENT_TYPE="detached",
                    CI_MERGE_REQUEST_SOURCE_BRANCH_SHA="",
                    CI_MERGE_REQUEST_TARGET_BRANCH_SHA=shas["target"],
                    ORDNUNG_POLICY_REF=shas["mb"],
                ),
            )
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertEqual(report_rows(read_report(repo.path)), APP_ROOT_POLICY_ROWS)

    def test_merged_results_pipeline_ignores_target_changes_and_uses_target_policy(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["merged"])
        result = self.run_gitlab(
            "ordnung",
            repo.path,
            workspace,
            # ORDNUNG_POLICY_REF must not override the authoritative target SHA
            self.mr_env(shas, CI_MERGE_REQUEST_EVENT_TYPE="merged_result", ORDNUNG_POLICY_REF=shas["mb"]),
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        rows = report_rows(read_report(repo.path))
        self.assertEqual(rows, APP_TARGET_POLICY_ROWS)
        self.assertFalse(any(row[0] == "src/target.ts" for row in rows))

    def test_merge_train_pipeline_reports_only_this_merge_request(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merge_train(tmp)
        repo.checkout_detached(shas["train"])
        result = self.run_gitlab(
            "ordnung",
            repo.path,
            workspace,
            self.mr_env(
                shas,
                CI_COMMIT_SHA=shas["train"],
                CI_MERGE_REQUEST_EVENT_TYPE="merge_train",
            ),
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        rows = report_rows(read_report(repo.path))
        self.assertEqual(rows, APP_TARGET_POLICY_ROWS)
        paths = {row[0] for row in rows}
        self.assertNotIn("src/other.ts", paths)
        self.assertNotIn("src/target.ts", paths)

    def test_report_path_symlink_or_directory_does_not_touch_other_files(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        env = self.mr_env(shas, CI_MERGE_REQUEST_EVENT_TYPE="merged_result")

        with self.subTest(kind="symlink"):
            repo.checkout_detached(shas["merged"])
            victim = Path(tmp) / "victim.txt"
            victim.write_text("SENTINEL\n", encoding="utf-8")
            repo.symlink("gl-code-quality-report.json", victim)
            result = self.run_gitlab("ordnung", repo.path, workspace, env)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertEqual(victim.read_text(encoding="utf-8"), "SENTINEL\n")
            self.assertEqual(report_rows(read_report(repo.path)), APP_TARGET_POLICY_ROWS)

        with self.subTest(kind="directory"):
            repo.checkout_detached(shas["merged"])
            victim = Path(tmp) / "victim-dir.txt"
            victim.write_text("SENTINEL\n", encoding="utf-8")
            report_dir = repo.path / "gl-code-quality-report.json"
            report_dir.mkdir()
            (report_dir / "keep.txt").write_text("keep\n", encoding="utf-8")
            result = self.run_gitlab("ordnung", repo.path, workspace, env)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(victim.read_text(encoding="utf-8"), "SENTINEL\n")
            self.assertTrue((report_dir / "keep.txt").is_file())

    def test_merged_pipelines_fail_closed_without_source_and_target_sha(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["merged"])

        for event in ("merged_result", "merge_train"):
            for missing in ("source", "target"):
                with self.subTest(event=event, missing=missing):
                    env = self.mr_env(
                        shas,
                        CI_MERGE_REQUEST_EVENT_TYPE=event,
                        CI_MERGE_REQUEST_SOURCE_BRANCH_SHA="" if missing == "source" else shas["head"],
                        CI_MERGE_REQUEST_TARGET_BRANCH_SHA="" if missing == "target" else shas["target"],
                    )
                    result = self.run_gitlab("ordnung", repo.path, workspace, env)
                    # Never fall back to CI_COMMIT_SHA (the synthetic merge commit)
                    self.assertEqual(result.returncode, 2, result.stderr + result.stdout)
                    self.assertFalse((repo.path / "gl-code-quality-report.json").exists())

    def test_mr_job_fails_closed_on_missing_or_unknown_refs(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout_detached(shas["merged"])

        with self.subTest(kind="missing_diff_base"):
            result = self.run_gitlab(
                "ordnung",
                repo.path,
                workspace,
                self.mr_env(shas, CI_MERGE_REQUEST_DIFF_BASE_SHA=""),
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertFalse((repo.path / "gl-code-quality-report.json").exists())

        with self.subTest(kind="unknown_event_type"):
            result = self.run_gitlab(
                "ordnung",
                repo.path,
                workspace,
                self.mr_env(shas, CI_MERGE_REQUEST_EVENT_TYPE="something_else"),
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertFalse((repo.path / "gl-code-quality-report.json").exists())

        with self.subTest(kind="unknown_source_sha"):
            result = self.run_gitlab(
                "ordnung",
                repo.path,
                workspace,
                self.mr_env(shas, CI_MERGE_REQUEST_SOURCE_BRANCH_SHA="0" * 40),
            )
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertFalse((repo.path / "gl-code-quality-report.json").exists())

    def test_target_branch_baseline_is_explicitly_empty(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout(shas["target"])
        victim = Path(tmp) / "baseline-victim.txt"
        victim.write_text("SENTINEL\n", encoding="utf-8")
        repo.symlink("gl-code-quality-report.json", victim)
        result = self.run_gitlab(
            "ordnung-baseline",
            repo.path,
            workspace,
            {
                "CI_PIPELINE_SOURCE": "push",
                "CI_COMMIT_BRANCH": "main",
                "CI_DEFAULT_BRANCH": "main",
                "CI_COMMIT_SHA": shas["target"],
            },
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(victim.read_text(encoding="utf-8"), "SENTINEL\n")
        # Diff-only MR reports never contain legacy findings; a full-tree
        # baseline would make GitLab report those old findings as fixed.
        self.assertEqual(read_report(repo.path), [])

    def test_target_branch_baseline_never_writes_into_report_directory(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        repo.checkout(shas["target"])
        report_dir = repo.path / "gl-code-quality-report.json"
        report_dir.mkdir()
        (report_dir / "keep.txt").write_text("keep\n", encoding="utf-8")
        result = self.run_gitlab(
            "ordnung-baseline",
            repo.path,
            workspace,
            {
                "CI_PIPELINE_SOURCE": "push",
                "CI_COMMIT_BRANCH": "main",
                "CI_DEFAULT_BRANCH": "main",
                "CI_COMMIT_SHA": shas["target"],
            },
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue((report_dir / "keep.txt").is_file())


class CliContractTests(CiTestCase):
    def run_cli(self, cwd, args, workspace):
        return subprocess.run(
            [BIN, *args],
            cwd=str(cwd),
            env=workspace.env(),
            capture_output=True,
            text=True,
            timeout=60,
        )

    def test_policy_ref_requires_base(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        result = self.run_cli(
            repo.path, ["check", "--policy-ref", shas["target"], "--format", "json"], workspace
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--base", result.stderr)

    def test_head_and_policy_ref_must_be_known_commits(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)
        unknown = "0" * 40
        bad_head = self.run_cli(
            repo.path,
            ["check", "--base", shas["target"], "--head", unknown, "--format", "json"],
            workspace,
        )
        self.assertEqual(bad_head.returncode, 2)
        bad_policy = self.run_cli(
            repo.path,
            [
                "check",
                "--base",
                shas["target"],
                "--head",
                shas["head"],
                "--policy-ref",
                unknown,
                "--format",
                "json",
            ],
            workspace,
        )
        self.assertEqual(bad_policy.returncode, 2)

    def test_base_policy_default_and_policy_ref_override(self):
        tmp = self.workdir()
        workspace = self.workspace(tmp)
        repo, shas = fixture_merged(tmp)

        default = self.run_cli(
            repo.path,
            ["check", "--base", shas["mb"], "--head", shas["head"], "--format", "json"],
            workspace,
        )
        self.assertEqual(default.returncode, 1, default.stderr)
        rows = {(row["path"], row["line"], row["rule"]): row["severity"] for row in json.loads(default.stdout)}
        self.assertEqual(rows.get(("src/app.ts", 2, "js.no-debugger")), "error")
        self.assertEqual(rows.get(("src/app.ts", 3, "js.no-console")), "warning")
        self.assertFalse(any(path == "src/target.ts" for path, _, _ in rows))

        pinned = self.run_cli(
            repo.path,
            [
                "check",
                "--base",
                shas["mb"],
                "--head",
                shas["head"],
                "--policy-ref",
                shas["target"],
                "--format",
                "json",
            ],
            workspace,
        )
        self.assertEqual(pinned.returncode, 1, pinned.stderr)
        rows = {(row["path"], row["line"], row["rule"]): row["severity"] for row in json.loads(pinned.stdout)}
        self.assertEqual(rows.get(("src/app.ts", 3, "js.no-console")), "error")
        self.assertFalse(any(path == "src/target.ts" for path, _, _ in rows))

def setUpModule():
    global BIN
    if os.name != "posix":
        raise unittest.SkipTest("CI-Pipelines werden nur auf POSIX-Systemen ausgeführt")
    BIN = resolve_binary()


if __name__ == "__main__":
    unittest.main(verbosity=2)
