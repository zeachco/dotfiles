#!/usr/bin/env python3
"""Test suite for bin/ai-loop: the pure helpers, the chat log, the queued-note
flow (inline injection, specs/todo plan files, the inline fallback), the prompt
assembly, the pi JSON event handling, the tree cleanup, and the startup gates.
Everything runs against temp git trees and a fake `gh` on PATH -- no pi
session, no network, no TTY needed.

The chat-log tests pin the scroll contract the TUI hint line promises:
PageUp/PageDown must survive incoming pi output. Before the fix these tests
pinned, every log line snapped the view back to the bottom, so the log could
not be read while pi was streaming.

Run:  python3 -B tests/ai-loop/test_ai_loop.py
"""
import importlib.machinery
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
AI_LOOP = os.path.join(REPO, "bin", "ai-loop")


def load_ai_loop():
    """Import bin/ai-loop (no .py suffix) as a fresh module.

    A fresh module per test keeps the REPO global and the env-derived knobs
    (TIMEOUT, PAUSE, ...) clean.
    """
    loader = importlib.machinery.SourceFileLoader("ai_loop", AI_LOOP)
    spec = importlib.util.spec_from_loader("ai_loop", loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class LoopTest(unittest.TestCase):
    """Base: a fresh ai-loop module, a temp state dir, and a temp git repo."""

    def setUp(self):
        self.loop = load_ai_loop()
        self.apps = []
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        # The log file must land in the temp tree, never in the real
        # ~/.local/state/ai-loop.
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
        # Module-level git() calls (fetch_trusted_issues) use the REPO global;
        # App.__init__ re-points it, but tests that skip App need it too.
        self.loop.REPO = self.repo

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
        """An App with no screen: enough for every logic path but rendering."""
        app = self.loop.App(None, self.repo, directive)
        self.apps.append(app)
        return app

    def tearDown(self):
        # The real loop keeps its log file open for the process lifetime;
        # close the handles here so the test output stays clean.
        for app in self.apps:
            if app.log_file:
                app.log_file.close()

    def stub_start_pi(self, app, sink):
        """Record prompts instead of spawning pi; end the loop after one run."""
        def fake_start(prompt, label):
            sink.append((label, prompt))
            app.state = app.S_DONE
        app.start_pi = fake_start


class PureHelperTest(LoopTest):
    def test_message_text(self):
        self.assertEqual(self.loop.message_text("hi"), "hi")
        self.assertEqual(
            self.loop.message_text([
                {"type": "text", "text": "a"},
                {"type": "thinking", "text": "hidden"},
                "not-a-dict",
                {"type": "text"},
            ]), "a")
        self.assertEqual(self.loop.message_text(None), "")
        self.assertEqual(self.loop.message_text(42), "")

    def test_action_summary(self):
        s = self.loop.action_summary
        self.assertEqual(s("bash", {"command": "ls -la"}), "bash: ls -la")
        self.assertEqual(len(s("bash", {"command": "x" * 200})), len("bash: ") + 60)
        self.assertEqual(s("read", {"path": "a/b.txt"}), "read a/b.txt")
        self.assertEqual(s("todo", {"action": "create",
                                    "tasks": [{}, {}]}), "todo: create 2 task(s)")
        self.assertEqual(s("todo", {"action": "update", "id": 3}),
                         "todo: update 3")
        self.assertEqual(s("todo", {"action": "list"}), "todo: list")
        # Fallback: the tool name plus its first string argument.
        self.assertEqual(s("web_search", {"query": "cats", "n": 3}),
                         "web_search cats")

    def test_slugify(self):
        self.assertEqual(self.loop.slugify("Fix the THING!"), "fix-the-thing")
        self.assertEqual(self.loop.slugify("???"), "note")
        self.assertEqual(self.loop.slugify("x" * 100)[:40], "x" * 40)
        self.assertEqual(self.loop.slugify("a" * 45), "a" * 40)
        self.assertEqual(self.loop.slugify("trailing-"), "trailing")

    def test_setup_requires_pi_on_path(self):
        app = self.make_app()
        real_which = self.loop.which
        self.loop.which = lambda name: None if name == "pi" else real_which(name)
        with self.assertRaises(SystemExit):
            app.setup()
        self.loop.which = real_which  # not cleaned up: the module is per-test


class ChatLogTest(LoopTest):
    def test_wrapped_lines_indent_and_width(self):
        chat = self.loop.Chat()
        chat.add("log", "x" * 200)
        lines = chat.wrapped_lines(80)
        self.assertGreater(len(lines), 1)
        for _, line in lines:
            self.assertLessEqual(len(line), 80)
        # Continuation lines keep the timestamp prefix column blank.
        prefix = len("HH:MM:SS ")
        for kind, line in lines[1:]:
            self.assertEqual(line[:prefix], " " * prefix)

    def test_trims_to_max_entries(self):
        chat = self.loop.Chat()
        chat.MAX_ENTRIES = 5  # instance shadow keeps the class default intact
        for i in range(7):
            chat.add("log", f"line {i}")
        self.assertEqual(len(chat.entries), 5)
        self.assertEqual(chat.entries[0][2], "line 2")  # oldest dropped

    def test_new_output_keeps_a_scrolled_view_in_place(self):
        # The bug these tests were written for: add() used to reset scroll to
        # 0 on every line, so PageUp never survived incoming pi output.
        chat = self.loop.Chat()
        for i in range(20):
            chat.add("log", f"line {i}")
        chat.scroll = 10  # the user pressed PageUp-ish
        chat.add("log", "new output")
        self.assertEqual(chat.scroll, 11)
        chat.add("log", "more output")
        self.assertEqual(chat.scroll, 12)

    def test_follow_mode_stays_at_the_bottom(self):
        chat = self.loop.Chat()
        for i in range(10):
            chat.add("log", f"line {i}")
        self.assertEqual(chat.scroll, 0)
        chat.add("log", "new output")
        self.assertEqual(chat.scroll, 0)

    def test_multi_line_text_shifts_scroll_by_its_lines(self):
        chat = self.loop.Chat()
        chat.add("log", "one\ntwo\nthree")
        chat.scroll = 5
        chat.add("log", "a\nb")
        self.assertEqual(chat.scroll, 7)


class TodoStateTest(LoopTest):
    def test_apply_todo_args_create_update_delete(self):
        app = self.make_app()
        app._apply_todo_args({"action": "create", "tasks": [
            {"subject": "first"},
            "not-a-dict",
            {"id": "t2", "subject": "second"},
        ]})
        self.assertEqual([t["subject"] for t in app.todos], ["first", "second"])
        app._apply_todo_args({"action": "update", "id": "t2",
                              "status": "in_progress"})
        self.assertEqual(app.todos[1]["status"], "in_progress")
        app._apply_todo_args({"action": "delete", "id": "c1"})
        self.assertEqual([t["id"] for t in app.todos], ["t2"])

    def test_apply_todo_result_replaces_the_list(self):
        app = self.make_app()
        good = [{"id": "1", "subject": "a", "status": "pending"}]
        app._apply_todo_result({"content": json.dumps(good)})
        self.assertEqual(app.todos, good)
        # Garbage results are ignored, not stored.
        app.todos = []
        app._apply_todo_result({"content": "not json"})
        self.assertEqual(app.todos, [])
        app._apply_todo_result({"content": json.dumps({"id": 1})})
        self.assertEqual(app.todos, [])

    def test_handle_event_never_raises_and_tracks_errors(self):
        app = self.make_app()
        for ev in [None, {}, {"type": "unknown"},
                   {"type": "tool_execution_start"},  # args missing
                   {"type": "tool_execution_end", "toolName": "todo"},
                   {"type": "message_end"},
                   {"type": "assistant"} ]:
            app.handle_event(ev)
        app.handle_event({"type": "message_update",
                          "assistantMessageEvent": {"type": "error",
                                                    "error": "boom"}})
        self.assertEqual(app.last_error, "boom")
        app.handle_event({"type": "auto_retry_end", "success": False,
                          "finalError": "gave up"})
        self.assertEqual(app.last_error, "gave up")


class NoteFlowTest(LoopTest):
    def test_no_notes_yields_empty_block(self):
        app = self.make_app()
        self.assertEqual(app.build_user_block(), "")

    def test_single_note_is_injected_inline(self):
        app = self.make_app()
        app.notes = ["please fix the typo"]
        block = app.build_user_block()
        self.assertIn("<USER>", block)
        self.assertIn("please fix the typo", block)
        self.assertEqual(app.notes, [])  # drained
        # No plan files were written.
        self.assertFalse(os.path.exists(os.path.join(self.repo, "specs")))

    def test_two_notes_become_spec_files_and_one_commit(self):
        app = self.make_app()
        app.notes = ["first plan", "second plan"]
        block = app.build_user_block()
        self.assertIn("specs/todo/", block)
        todo = os.path.join(self.repo, "specs", "todo")
        files = sorted(os.listdir(todo))
        self.assertEqual(len(files), 2)
        self.assertTrue(files[0].startswith("2") and files[0].endswith("-01-first-plan.md"))
        # The AGENTS.md section was added and everything is committed.
        with open(os.path.join(self.repo, "AGENTS.md")) as f:
            agents = f.read()
        self.assertIn(self.loop.AGENTS_MARKER, agents)
        subject = self.git("log", "-1", "--format=%s")
        self.assertEqual(subject, "specs: 2 queued user note(s)")
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_spec_commit_failure_falls_back_to_inline_notes(self):
        app = self.make_app()
        app.notes = ["note one", "note two"]
        self.loop.git = lambda *args, **kwargs: (1, "git is broken")
        block = app.build_user_block()
        self.assertIn("note one", block)
        self.assertIn("note two", block)
        self.assertIn("---", block)  # the inline joiner

    def test_resolve_refs_expands_known_hashes(self):
        sha = self.git("rev-parse", "HEAD")
        short = self.git("log", "-1", "--format=%h")
        app = self.make_app()
        app.notes = [f"see @{sha[:8]} for context"]
        block = app.build_user_block()
        self.assertIn(f"@{short} (initial commit)", block)

    def test_resolve_refs_keeps_unknown_hashes(self):
        app = self.make_app()
        app.notes = ["look at @0000000 please"]
        block = app.build_user_block()
        self.assertIn("@0000000", block)


class PromptAssemblyTest(LoopTest):
    def run_one_build(self, app, issues=""):
        """Drive S_TREE -> S_BUILD with a stubbed pi launch; return prompts."""
        self.loop.fetch_trusted_issues = lambda: issues
        sink = []
        self.stub_start_pi(app, sink)
        app.step()  # S_TREE: clean tree -> S_BUILD
        self.assertEqual(app.state, self.loop.App.S_BUILD)
        app.step()  # S_BUILD: builds the prompt, calls start_pi
        return sink

    def test_base_prompt_carries_directive_and_issues(self):
        app = self.make_app(directive="focus on tests")
        (label, prompt), = self.run_one_build(app, issues="ISSUES-BLOCK")
        self.assertEqual(label, "loop 1")
        self.assertIn("ISSUES-BLOCK", prompt)
        self.assertIn("Special directive for this run: focus on tests", prompt)
        self.assertTrue(prompt.endswith(self.loop.BASE_PROMPT))

    def test_refactor_pass_replaces_the_base_prompt(self):
        app = self.make_app()
        app.total_commits = 20  # next_refactor defaults to REFACTOR_COMMITS
        (label, prompt), = self.run_one_build(app)
        self.assertEqual(prompt, "/skill:zeachco-refactor-simplify")
        self.assertEqual(app.next_refactor,
                         (20 // self.loop.REFACTOR_COMMITS + 1)
                         * self.loop.REFACTOR_COMMITS)

    def test_refactor_pass_keeps_queued_notes(self):
        app = self.make_app()
        app.total_commits = 20
        app.notes = ["a side quest"]
        (_, prompt), = self.run_one_build(app)
        self.assertTrue(prompt.startswith("/skill:zeachco-refactor-simplify"))
        self.assertIn("a side quest", prompt)


class TreeCleanupTest(LoopTest):
    """The pre-run tree check cleans the tree instead of stopping the loop."""

    def chat_text(self, app):
        return "\n".join(text for _kind, _ts, text in app.chat.entries)

    def stub_hook(self, body):
        """A pre-commit hook that always fails, to force the commit to fail."""
        hooks = os.path.join(self.repo, ".git", "hooks")
        os.makedirs(hooks, exist_ok=True)
        path = os.path.join(hooks, "pre-commit")
        with open(path, "w") as f:
            f.write(body)
        os.chmod(path, 0o755)

    def test_dirty_tree_is_committed_and_the_loop_moves_on(self):
        app = self.make_app()
        self.write("uncommitted.txt", "dirty\n")
        sink = []
        self.stub_start_pi(app, sink)
        app.step()  # S_TREE: dirty tree -> commit the leftovers -> S_BUILD
        self.assertEqual(app.state, self.loop.App.S_BUILD)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertEqual(self.git("log", "-1", "--format=%s"),
                         "ai-loop: uncommitted changes left by the previous run")
        self.assertIn("committed the leftovers", self.chat_text(app))
        app.step()  # S_BUILD -> start_pi; the stub ends the loop
        self.assertEqual(len(sink), 1)

    def test_the_note_reaches_the_next_run_prompt(self):
        app = self.make_app()
        self.write("wip.txt", "wip\n")
        sink = []
        self.stub_start_pi(app, sink)
        app.step()  # dirty -> committed -> S_BUILD
        app.step()  # S_BUILD -> pi
        (_label, prompt), = sink
        self.assertIn("Note from the loop", prompt)
        self.assertIn("Do not redo that work", prompt)

    def test_timed_out_leftovers_keep_their_message(self):
        app = self.make_app()
        app.timed_out = True
        self.write("wip.txt", "wip\n")
        sink = []
        self.stub_start_pi(app, sink)
        app.step()
        self.assertEqual(app.state, self.loop.App.S_BUILD)
        self.assertEqual(self.git("log", "-1", "--format=%s"),
                         "ai-loop: leftover changes from the timed-out run")

    def test_a_rejected_git_commit_in_the_run_is_remembered(self):
        app = self.make_app()
        app.handle_event({"type": "tool_execution_start", "toolCallId": "c1",
                          "toolName": "bash",
                          "args": {"command": "git commit -m wip"}})
        app.handle_event({"type": "tool_execution_end", "toolCallId": "c1",
                          "toolName": "bash", "isError": True,
                          "result": {"content": [{"type": "text",
                                                  "text": "pre-commit hook failed"}]}})
        self.assertIn("pre-commit hook failed", app.commit_rejected)
        # A failed non-commit bash call is not a rejected commit.
        app.handle_event({"type": "tool_execution_start", "toolCallId": "c2",
                          "toolName": "bash", "args": {"command": "ls"}})
        app.handle_event({"type": "tool_execution_end", "toolCallId": "c2",
                          "toolName": "bash", "isError": True,
                          "result": {"content": []}})
        self.assertEqual(app.commit_rejected, "pre-commit hook failed")

    def test_the_rejection_reason_is_logged_before_cleanup(self):
        app = self.make_app()
        app.commit_rejected = "pre-commit hook failed"
        self.write("wip.txt", "wip\n")
        sink = []
        self.stub_start_pi(app, sink)
        app.step()
        self.assertIn("git commit was rejected", self.chat_text(app))
        # The commit succeeds here (no hook); the note carries the reason.
        self.assertIn("pre-commit hook failed", app.tree_note)

    def test_rejected_commit_discards_and_moves_on(self):
        app = self.make_app()
        self.stub_hook("#!/bin/sh\nexit 1\n")
        self.write("doomed.txt", "never committed\n")
        sink = []
        self.stub_start_pi(app, sink)
        app.step()  # S_TREE: the commit fails (hook), the discard cleans
        self.assertEqual(app.state, self.loop.App.S_BUILD)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertFalse(os.path.exists(os.path.join(self.repo, "doomed.txt")))
        text = self.chat_text(app)
        self.assertIn("could not commit the leftovers", text)
        self.assertIn("were discarded", text)
        app.step()  # S_BUILD -> pi
        (_label, prompt), = sink
        self.assertIn("Note from the loop", prompt)
        self.assertIn("discarded", prompt)

    def test_mid_merge_stops_the_loop(self):
        app = self.make_app()
        merge_head = os.path.join(self.repo, ".git", "MERGE_HEAD")
        with open(merge_head, "w") as f:
            f.write(self.git("rev-parse", "HEAD") + "\n")
        self.write("conflict.txt", "x\n")
        sink = []
        self.stub_start_pi(app, sink)
        app.step()
        self.assertEqual(app.state, self.loop.App.S_DONE)
        self.assertEqual(sink, [])  # no pi run started
        self.assertIn("mid rebase/merge", app.exit_notice)
        # The dirty tree was left alone: the file is still there.
        self.assertTrue(os.path.exists(os.path.join(self.repo, "conflict.txt")))


class KeyHandlingTest(LoopTest):
    def test_input_line_and_note_submission(self):
        import curses  # noqa: F401  (the module under test imports it anyway)
        app = self.make_app()
        app.handle_key(ord("a"))
        app.handle_key(ord("b"))
        self.assertEqual(app.input, "ab")
        app.handle_key(127)  # DEL
        self.assertEqual(app.input, "a")
        app.handle_key(27)  # Esc clears
        self.assertEqual(app.input, "")
        app.input = "ship it"
        app.handle_key(10)  # Enter queues the note
        self.assertEqual(app.notes, ["ship it"])
        self.assertEqual(app.input, "")
        app.handle_key(3)  # Ctrl+C
        self.assertTrue(app.stop_requested)

    def test_input_length_cap(self):
        app = self.make_app()
        for _ in range(600):
            app.handle_key(ord("x"))
        self.assertEqual(len(app.input), 500)

    def test_model_input_line_switches_the_model_not_a_note(self):
        app = self.make_app()
        app.input = "/model openrouter/auto"
        app.handle_key(10)
        self.assertEqual(app.model, "openrouter/auto")
        self.assertEqual(app.notes, [])
        app.input = "/model"
        app.handle_key(10)
        self.assertEqual(app.model, "openrouter/auto")
        self.assertEqual(app.notes, [])
        app.input = "/model llama"
        self.assertEqual(app.apply_model_command(app.input), True)

    def test_model_command_must_start_with_model(self):
        app = self.make_app()
        self.assertFalse(app.apply_model_command("/modelling"))
        self.assertFalse(app.apply_model_command("a note about /model"))

    def test_pi_argv_carries_the_model_flag(self):
        app = self.make_app()
        app.model = "llamacpp-auto/auto:high"
        argv = app.pi_argv("do it")
        self.assertEqual(argv, ["pi", "--mode", "json", "--model",
                                "llamacpp-auto/auto:high", "do it"])
        app.model = ""
        self.assertEqual(app.pi_argv("do it"), ["pi", "--mode", "json", "do it"])

    def test_parse_main_args_reads_model_flag(self):
        repo, directive, model = self.loop.parse_main_args(
            ["--model", "openrouter/anthropic/x", self.repo, "focus"])
        self.assertEqual(model, "openrouter/anthropic/x")
        self.assertEqual(repo, self.repo)
        self.assertEqual(directive, "focus")
        _, _, model = self.loop.parse_main_args(["--model=llamacpp/qwen3.8"])
        self.assertEqual(model, "llamacpp/qwen3.8")


class TrustedIssuesTest(LoopTest):
    """The work queue: status Todo, assigned to the user, or the todo label."""

    def make_fake_gh(self, issues, user="octocat", slug="acme/widgets",
                     raw_json=None):
        """A fake gh: user login, repo slug, and a REST issues payload.

        `issues` is dumped as JSON; `raw_json` (when given) is written
        verbatim instead, to test an unparsable response.
        """
        fakebin = os.path.join(self.tmp.name, "fakebin")
        os.makedirs(fakebin, exist_ok=True)
        issues_file = os.path.join(self.tmp.name, "issues.json")
        with open(issues_file, "w") as f:
            if raw_json is not None:
                f.write(raw_json)
            else:
                json.dump(issues, f)
        gh = os.path.join(fakebin, "gh")
        with open(gh, "w") as f:
            f.write(
                "#!/bin/sh\n"
                'case "$1 $2" in\n'
                '  "api user") echo "%s" ;;\n'
                '  "repo view") echo "%s" ;;\n'
                '  "api repos/"*) cat "%s" ;;\n'
                "esac\n"
                "exit 0\n" % (user, slug, issues_file))
        os.chmod(gh, 0o755)
        old_path = os.environ["PATH"]
        os.environ["PATH"] = fakebin + os.pathsep + old_path
        self.addCleanup(self._restore_env, "PATH", old_path)

    @staticmethod
    def issue(number, title="issue", status="Backlog", labels=(),
              assignees=(), author="someone"):
        return {
            "number": number, "title": title, "author": {"login": author},
            "labels": [{"name": name} for name in labels],
            "assignees": [{"login": login} for login in assignees],
            "status": {"name": status} if status else None,
        }

    def test_selects_todo_status_assigned_or_todo_label(self):
        self.make_fake_gh([
            self.issue(1, "Todo by status", status="Todo"),
            self.issue(2, "Assigned to me", assignees=("octocat",)),
            self.issue(3, "Todo label", labels=("todo",)),
            self.issue(4, "Authored by me but untouched"),  # not selected
            self.issue(5, "Already in progress", status="In progress"),
        ])
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        out = self.loop.fetch_trusted_issues()
        self.assertIn("#1 Todo by status", out)
        self.assertIn("#2 Assigned to me", out)
        self.assertIn("#3 Todo label", out)
        self.assertNotIn("#4", out)
        self.assertNotIn("#5", out)

    def test_no_gh_means_no_issue_list(self):
        self.loop.which = lambda name: None
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        self.assertEqual(self.loop.fetch_trusted_issues(), "")

    def test_no_remote_means_no_issue_list(self):
        self.make_fake_gh([])
        self.assertEqual(self.loop.fetch_trusted_issues(), "")

    def test_unparsable_issue_list_is_ignored(self):
        self.make_fake_gh(None, raw_json="not json at all")
        self.git("remote", "add", "origin", "https://example.invalid/r.git")
        self.assertEqual(self.loop.fetch_trusted_issues(), "")


class IssueRefreshTest(LoopTest):
    """The list is re-read before every run; the framing carries the status
    rules that move an issue to In progress and to Done."""

    def chat_text(self, app):
        return "\n".join(text for _kind, _ts, text in app.chat.entries)

    def test_the_list_is_refreshed_before_every_run(self):
        app = self.make_app()
        self.loop.fetch_trusted_issues = lambda: "#1 first"
        sink = []

        def fake_start(prompt, label):
            sink.append((label, prompt))
            if len(sink) == 1:
                # A new issue appears while the first run works.
                self.loop.fetch_trusted_issues = lambda: "#1 first\n#9 second"
                app.state = app.S_PAUSE
                app.pause_until = 0.0
            else:
                app.state = app.S_DONE
        app.start_pi = fake_start
        app.step()  # S_TREE -> S_BUILD
        app.step()  # S_BUILD: run 1
        self.assertIn("#1 first", sink[0][1])
        self.assertNotIn("#9", sink[0][1])
        app.step()  # S_PAUSE -> S_TREE
        app.step()  # S_TREE -> S_BUILD
        app.step()  # S_BUILD: run 2, after the refresh
        self.assertIn("#9 second", sink[1][1])

    def test_refresh_logs_only_when_the_list_changes(self):
        app = self.make_app()
        self.loop.fetch_trusted_issues = lambda: "#1 first"
        app.refresh_issues()
        self.assertIn("issues refreshed", self.chat_text(app))
        before = self.chat_text(app)
        app.refresh_issues()  # the same list: no new log line
        self.assertEqual(before, self.chat_text(app))
        self.loop.fetch_trusted_issues = lambda: ""
        app.refresh_issues()
        self.assertIn("no issue to work on", self.chat_text(app))

    def test_the_framing_carries_the_issue_status_rules(self):
        app = self.make_app()
        self.loop.fetch_trusted_issues = lambda: "#1 Fix the thing"
        sink = []
        self.stub_start_pi(app, sink)
        app.step()  # S_TREE -> S_BUILD
        app.step()  # S_BUILD -> pi
        prompt = sink[0][1]
        self.assertIn("#1 Fix the thing", prompt)
        self.assertIn('-f status="In progress"', prompt)
        self.assertIn('-f status="Done"', prompt)
        self.assertIn("Do not work on any other issue", prompt)


class MainAndLoopBodyTest(LoopTest):
    def test_help_flag_prints_usage_without_running(self):
        import io
        from contextlib import redirect_stdout

        # If the loop body were ever reached, constructing either app must fail
        # the test instead of hanging or spawning pi.
        def boom(*args, **kwargs):
            raise AssertionError("the loop started despite --help")

        old_app, old_plain = self.loop.App, self.loop.PlainApp
        self.loop.App = self.loop.PlainApp = boom
        self.addCleanup(setattr, self.loop, "App", old_app)
        self.addCleanup(setattr, self.loop, "PlainApp", old_plain)

        buf = io.StringIO()
        old_argv = sys.argv
        sys.argv = ["ai-loop", "--help"]
        try:
            with redirect_stdout(buf):
                self.loop.main()
        finally:
            sys.argv = old_argv
        out = buf.getvalue()
        self.assertIn("Usage: ai-loop", out)
        self.assertIn("AI_LOOP_TIMEOUT", out)

    def test_file_log_writes_the_timestamped_line(self):
        import io
        app = self.make_app()
        app.log_file = io.StringIO()
        app._file_log("hello")
        self.assertRegex(app.log_file.getvalue(),
                         r"^\[\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\] hello\n$")

    def test_plain_mode_shares_the_one_loop_body(self):
        # PlainApp must not carry its own copy of run_loop; it only flips the
        # hooks. This guards against the two loop bodies drifting apart again.
        self.assertIs(self.loop.PlainApp.run_loop, self.loop.App.run_loop)
        app = self.loop.PlainApp(None, self.repo, "")
        self.apps.append(app)
        self.assertEqual(app.TICK_SLEEP, 0.2)
        app.prepare()  # no-op, must not touch a screen
        app.tick()     # no-op
        app.render()   # no-op


if __name__ == "__main__":
    unittest.main(verbosity=2)