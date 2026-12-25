#!/usr/bin/env python3
"""Test suite for bin/qa-loop: the argument shapes, the knob mapping, the gh
gate, the qa label bootstrap, the prompt assembly (URL block, QA framing, no
refactor pass) and the run-app skill auto-commit. Everything runs against temp
git trees and a fake `gh` on PATH -- no pi session, no browser, no network, no
TTY needed.

Run:  python3 -B tests/qa-loop/test_qa_loop.py
"""
import importlib.machinery
import importlib.util
import io
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
QA_LOOP = os.path.join(REPO, "bin", "qa-loop")

FAKE_GH = """#!/bin/sh
echo "gh $@" >> "${QA_FAKE_GH_LOG:-/dev/null}"
case "$1 $2" in
  "api user")
    [ -n "${QA_FAKE_GH_AUTH_FAIL:-}" ] && exit 1
    echo octocat ;;
  "repo view")
    echo "acme/widgets" ;;
  "label list")
    for l in ${QA_FAKE_GH_LABELS-qa bug}; do echo "$l"; done ;;
  "api repos/"*)
    echo '[{"number":1,"title":"Login form fails silently","labels":[{"name":"qa"}],"assignees":[],"status":{"name":"Todo"}}]' ;;
esac
exit 0
"""


def load_qa_loop():
    """Import bin/qa-loop (which imports bin/ai-loop) as a fresh module.

    A fresh module per test keeps the ai_loop copy, the REPO global and the
    env-derived knobs clean.
    """
    loader = importlib.machinery.SourceFileLoader("qa_loop", QA_LOOP)
    spec = importlib.util.spec_from_loader("qa_loop", loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class LoopTest(unittest.TestCase):
    """Base: a fresh qa-loop module, a temp state dir, and a temp git repo."""

    def setUp(self):
        self.qa = load_qa_loop()
        self.apps = []
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        # The log file must land in the temp tree, never in the real
        # ~/.local/state/qa-loop.
        state = os.path.join(self.tmp.name, "state")
        old_xdg = os.environ.get("XDG_STATE_HOME")
        os.environ["XDG_STATE_HOME"] = state
        self.addCleanup(self._restore_env, "XDG_STATE_HOME", old_xdg)
        self.repo = os.path.join(self.tmp.name, "repo")
        os.makedirs(self.repo)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "loop@test")
        self.git("config", "user.name", "loop test")
        self.write("file.txt", "hello\n")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "initial commit")
        # Module-level git() calls use the ai_loop REPO global; App.__init__
        # re-points it, but tests that skip App need it too.
        self.qa.ai_loop.REPO = self.repo

    @staticmethod
    def _restore_env(name, value):
        if value is None:
            os.environ.pop(name, None)
        else:
            os.environ[name] = value

    def git(self, *args):
        proc = subprocess.run(["git", *args], cwd=self.repo,
                              capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def write(self, relpath, text):
        path = os.path.join(self.repo, relpath)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)

    def make_app(self, directive=""):
        """A QAApp with no screen: enough for every logic path but rendering."""
        app = self.qa.QAApp(None, self.repo, directive)
        self.apps.append(app)
        return app

    def tearDown(self):
        for app in self.apps:
            if app.log_file:
                app.log_file.close()

    # ---- fake gh -------------------------------------------------------
    def make_fake_gh(self, labels="qa bug", auth_fail=False):
        """A fake gh on PATH that records every call; labels/auth are knobs."""
        fakebin = os.path.join(self.tmp.name, "fakebin")
        os.makedirs(fakebin, exist_ok=True)
        gh = os.path.join(fakebin, "gh")
        with open(gh, "w") as f:
            f.write(FAKE_GH)
        os.chmod(gh, 0o755)
        old_path = os.environ["PATH"]
        os.environ["PATH"] = fakebin + os.pathsep + old_path
        self.addCleanup(self._restore_env, "PATH", old_path)
        log = os.path.join(self.tmp.name, "gh-calls.log")
        self.addCleanup(self._restore_env, "QA_FAKE_GH_LOG",
                        os.environ.get("QA_FAKE_GH_LOG"))
        os.environ["QA_FAKE_GH_LOG"] = log
        self.addCleanup(self._restore_env, "QA_FAKE_GH_LABELS",
                        os.environ.get("QA_FAKE_GH_LABELS"))
        os.environ["QA_FAKE_GH_LABELS"] = labels if labels is not None else ""
        if auth_fail:
            self.addCleanup(self._restore_env, "QA_FAKE_GH_AUTH_FAIL",
                            os.environ.get("QA_FAKE_GH_AUTH_FAIL"))
            os.environ["QA_FAKE_GH_AUTH_FAIL"] = "1"
        return log

    @staticmethod
    def gh_calls(log):
        with open(log) as f:
            return f.read()

    def stub_pi_which(self, missing_gh=False):
        """pi is not on every box that runs the gate; fake its presence."""
        real_which = self.qa.ai_loop.which

        def fake(name):
            if name == "gh" and missing_gh:
                return None
            if name == "pi":
                return "/bin/true"
            return real_which(name)

        self.qa.ai_loop.which = fake


class ParseArgsTest(unittest.TestCase):
    def setUp(self):
        self.qa = load_qa_loop()
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def test_shapes(self):
        repo, url, model, directive = self.qa.parse_args(
            [self.tmp.name, "http://localhost:3000", "focus", "on login"])
        self.assertEqual(repo, self.tmp.name)
        self.assertEqual(url, "http://localhost:3000")
        self.assertEqual(model, "")
        self.assertEqual(directive, "focus on login")

    def test_model_flag(self):
        repo, url, model, directive = self.qa.parse_args(
            ["--model", "openrouter/auto", self.tmp.name, "http://localhost:3000", "focus"])
        self.assertEqual(repo, self.tmp.name)
        self.assertEqual(url, "http://localhost:3000")
        self.assertEqual(model, "openrouter/auto")
        self.assertEqual(directive, "focus")
        _, _, model, _ = self.qa.parse_args(["--model=llamacpp/qwen3.8"])
        self.assertEqual(model, "llamacpp/qwen3.8")

    def test_defaults_to_cwd_and_no_url(self):
        repo, url, model, directive = self.qa.parse_args([])
        self.assertEqual(repo, os.getcwd())
        self.assertEqual(url, "")
        self.assertEqual(model, "")
        self.assertEqual(directive, "")

    def test_https_url(self):
        _, url, _, _ = self.qa.parse_args(["https://example.dev/app"])
        self.assertEqual(url, "https://example.dev/app")

    def test_unknown_path_is_a_directive(self):
        repo, _, _, directive = self.qa.parse_args(["some text"])
        self.assertEqual(repo, os.getcwd())
        self.assertEqual(directive, "some text")


class KnobMappingTest(unittest.TestCase):
    def test_qa_knob_maps_to_the_ai_loop_knob(self):
        old = os.environ.get("QA_LOOP_PAUSE")
        os.environ["QA_LOOP_PAUSE"] = "7"
        self.addCleanup(self._restore, "QA_LOOP_PAUSE", old)
        qa = load_qa_loop()
        self.assertEqual(qa.ai_loop.PAUSE, 7.0)

    def test_qa_model_knob_maps_to_the_ai_loop_model(self):
        old = os.environ.get("QA_LOOP_MODEL")
        os.environ["QA_LOOP_MODEL"] = "openrouter/auto"
        self.addCleanup(self._restore, "QA_LOOP_MODEL", old)
        qa = load_qa_loop()
        self.assertEqual(qa.ai_loop.MODEL, "openrouter/auto")

    @staticmethod
    def _restore(name, value):
        if value is None:
            os.environ.pop(name, None)
        else:
            os.environ[name] = value


class GateTest(LoopTest):
    def test_missing_gh_stops(self):
        self.make_fake_gh()
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        self.stub_pi_which(missing_gh=True)
        app = self.make_app()
        with self.assertRaises(SystemExit):
            app.setup()

    def test_missing_remote_stops(self):
        self.make_fake_gh()
        self.stub_pi_which()
        app = self.make_app()
        with self.assertRaises(SystemExit):
            app.setup()

    def test_unauthenticated_gh_stops(self):
        self.make_fake_gh(auth_fail=True)
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        self.stub_pi_which()
        app = self.make_app()
        with self.assertRaises(SystemExit):
            app.setup()

    def test_all_gates_pass_and_issues_get_qa_framing(self):
        log = self.make_fake_gh()
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        self.stub_pi_which()
        app = self.make_app()
        app.setup()
        self.assertIn("QA queue", app.issue_block)
        self.assertIn("#1 Login form fails silently", app.issue_block)
        # The framing carries the issue status rules (In progress / Done).
        self.assertIn('-f status="In progress"', app.issue_block)
        self.assertIn('-f status="Done"', app.issue_block)
        # The qa label already exists in the fake, so nothing was created.
        self.assertNotIn("label create", self.gh_calls(log))


class LabelBootstrapTest(LoopTest):
    def test_missing_label_is_created(self):
        log = self.make_fake_gh(labels=None)
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        self.stub_pi_which()
        app = self.make_app()
        app.setup()
        calls = self.gh_calls(log)
        self.assertIn("label create qa", calls)
        self.assertIn("created the qa label", "\n".join(
            text for kind, _ts, text in app.chat.entries if kind == "log"))

    def test_existing_label_is_left_alone(self):
        log = self.make_fake_gh(labels="qa bug enhancement")
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        self.stub_pi_which()
        app = self.make_app()
        app.setup()
        self.assertNotIn("label create", self.gh_calls(log))


class PromptTest(LoopTest):
    def test_url_block_prepends_the_qa_prompt(self):
        app = self.make_app()
        app.app_url = "http://localhost:3000"
        prompt = app.build_run_prompt("")
        self.assertIn("http://localhost:3000", prompt)
        self.assertIn(".agents/skills/run-app/SKILL.md", prompt)
        self.assertIn("browse MCP", prompt)
        self.assertTrue(prompt.endswith(self.qa.QA_BASE_PROMPT))

    def test_no_url_says_discover(self):
        app = self.make_app()
        prompt = app.build_run_prompt("")
        self.assertIn("No URL was given", prompt)

    def test_prompt_asks_for_responsive_validation(self):
        app = self.make_app()
        prompt = app.build_run_prompt("")
        self.assertIn("responsive web skill", prompt)
        self.assertIn("setviewport", prompt)
        self.assertIn("375x667", prompt)
        self.assertIn("1920x1080", prompt)
        self.assertIn("edge cases", prompt)

    def test_user_block_and_directive_survive(self):
        app = self.make_app(directive="focus on signup")
        app.notes = ["check the empty state"]
        prompt = app.build_run_prompt(app.build_user_block())
        self.assertIn("check the empty state", prompt)
        self.assertIn("Special directive for this run: focus on signup", prompt)

    def test_refactor_pass_never_runs(self):
        app = self.make_app()
        app.total_commits = 10 ** 6  # way past any refactor threshold
        sink = []

        def fake_start(prompt, label):
            sink.append((label, prompt))
            app.state = app.S_DONE

        app.start_pi = fake_start
        app.step()  # S_TREE: clean tree -> S_BUILD
        app.step()  # S_BUILD: builds the prompt, calls start_pi
        (_label, prompt), = sink
        self.assertNotIn("zeachco-refactor-simplify", prompt)


class SkillCommitTest(LoopTest):
    def test_skill_change_is_committed(self):
        app = self.make_app()
        self.write(".agents/skills/run-app/SKILL.md",
                   "---\nname: run-app\ndescription: d\n---\n")
        app.check_tree()
        self.assertEqual(app.state, self.qa.ai_loop.App.S_BUILD)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertEqual(self.git("log", "-1", "--format=%s"),
                         "qa-loop: run-app skill update")

    def test_dirty_code_tree_is_committed_and_the_loop_moves_on(self):
        app = self.make_app()
        self.write(".agents/skills/run-app/SKILL.md", "skill\n")
        self.write("src/app.py", "dirty\n")
        app.check_tree()
        # The skill was committed first, then the leftover code changes.
        self.assertEqual(self.git("log", "-1", "--format=%s"),
                         "qa-loop: uncommitted changes left by the previous run")
        self.assertEqual(self.git("log", "-1", "--format=%s", "HEAD~1"),
                         "qa-loop: run-app skill update")
        self.assertEqual(app.state, self.qa.ai_loop.App.S_BUILD)
        self.assertEqual(app.exit_notice, "")

    def test_rejected_commit_discards_and_moves_on(self):
        app = self.make_app()
        hooks = os.path.join(self.repo, ".git", "hooks")
        os.makedirs(hooks, exist_ok=True)
        hook = os.path.join(hooks, "pre-commit")
        with open(hook, "w") as f:
            f.write("#!/bin/sh\nexit 1\n")
        os.chmod(hook, 0o755)
        self.write("src/app.py", "dirty\n")
        app.check_tree()
        # The hook blocks the commit; the loop discards and moves on.
        self.assertEqual(app.state, self.qa.ai_loop.App.S_BUILD)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertFalse(os.path.exists(os.path.join(self.repo, "src",
                                                     "app.py")))
        self.assertIn("Note from the loop", app.tree_note)
        self.assertIn("discarded", app.tree_note)

    def test_ignored_agents_folder_is_left_alone(self):
        app = self.make_app()
        self.write(".gitignore", ".agents/\n")
        self.git("add", ".gitignore")
        self.git("commit", "-q", "-m", "ignore .agents")
        self.write(".agents/skills/run-app/SKILL.md", "skill\n")
        app.check_tree()
        self.assertEqual(app.state, self.qa.ai_loop.App.S_BUILD)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertEqual(self.git("log", "-1", "--format=%s"), "ignore .agents")


class PlainAppTest(LoopTest):
    def test_plain_app_merges_the_qa_hooks_with_the_plain_hooks(self):
        qa = self.qa
        app = qa.QAPlainApp(None, self.repo, "")
        self.apps.append(app)
        # One loop body, shared with ai-loop.
        self.assertIs(qa.QAPlainApp.run_loop, qa.ai_loop.App.run_loop)
        # The plain hooks (stdout logging, no screen) win over App's.
        self.assertIs(qa.QAPlainApp.log, qa.ai_loop.PlainApp.log)
        self.assertIs(qa.QAPlainApp.render, qa.ai_loop.PlainApp.render)
        # The QA hooks win too.
        self.assertIs(qa.QAPlainApp.check_tree, qa.QAApp.check_tree)
        self.assertIs(qa.QAPlainApp.base_prompt, qa.QA_BASE_PROMPT)
        self.assertFalse(qa.QAPlainApp.refactor_enabled)


class HelpTest(unittest.TestCase):
    def test_help_prints_usage_without_running(self):
        qa = load_qa_loop()
        buf = io.StringIO()
        old_argv = sys.argv
        sys.argv = ["qa-loop", "--help"]
        try:
            with redirect_stdout(buf):
                qa.main()
        finally:
            sys.argv = old_argv
        out = buf.getvalue()
        self.assertIn("Usage: qa-loop", out)
        self.assertIn("QA_LOOP_TIMEOUT", out)


if __name__ == "__main__":
    unittest.main(verbosity=2)