#!/usr/bin/env python3
"""Test suite for the listen stack: the pieces the two providers share
(listen_common.py) and the mock provider end to end.

Everything runs on the system python3 with temp files and fake HOME /
XDG_RUNTIME_DIR: no microphone, no whisper model, no sound card, no daemon.
The whisper provider itself needs its venv and a model, so it is not run
here; its shared logic is, and the mock provider pins the output contract
(`[HH:MM:SS #N] text`) that the voice extension parses.

bin/listen_common.py carries no package structure, so it is imported by
path (importlib), with every state path the module computes at import time
patched to a temp directory -- a test run never touches the real daemon's
files.

Run:  python3 -B tests/listen/test_listen.py
"""

import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from importlib.machinery import SourceFileLoader
from unittest import mock

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BIN = os.path.join(REPO, "bin")
LISTEN = os.path.join(BIN, "listen")


def load_by_path(name, path):
    """Import a bin/ script by path (they are not a package, and some carry
    no .py suffix, so the loader must be named explicitly)."""
    loader = SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class TestListenCommon(unittest.TestCase):
    """The pieces both providers share: the line counter, the correction
    parsing, and the correction engine."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="listen-common-test-")
        cls.counter = os.path.join(cls.tmp, "counter")
        # listen_common pins LISTEN_COUNTER_FILE at import time.
        os.environ["LISTEN_COUNTER_FILE"] = cls.counter
        cls.lc = load_by_path("listen_common_under_test", os.path.join(BIN, "listen_common.py"))

    @classmethod
    def tearDownClass(cls):
        os.environ.pop("LISTEN_COUNTER_FILE", None)
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def setUp(self):
        try:
            os.remove(self.counter)
        except OSError:
            pass

    # -- the line counter --------------------------------------------------

    def test_counter_increments_and_persists(self):
        self.assertEqual(self.lc.next_line_id(), 1)
        self.assertEqual(self.lc.next_line_id(), 2)
        with open(self.counter) as f:
            self.assertEqual(f.read(), "2")

    def test_counter_survives_a_restart(self):
        # The counter file outlives the provider (mic switches respawn
        # listen), so a fresh process keeps counting up.
        self.lc.next_line_id()
        self.lc.next_line_id()
        again = load_by_path("listen_common_restart", os.path.join(BIN, "listen_common.py"))
        self.assertEqual(again.next_line_id(), 3)

    def test_counter_corrupt_or_missing_starts_over(self):
        with open(self.counter, "w") as f:
            f.write("not-a-number")
        self.assertEqual(self.lc.next_line_id(), 1)
        os.remove(self.counter)
        self.assertEqual(self.lc.next_line_id(), 1)

    # -- the correction parsing ---------------------------------------------

    def test_parse_pair(self):
        pp = self.lc.parse_pair
        self.assertEqual(pp("a=b"), ("a", "b"))
        self.assertEqual(pp("  a = b  "), ("a", "b"))
        self.assertIsNone(pp("a="))
        self.assertIsNone(pp("=b"))
        self.assertIsNone(pp("just text"))
        self.assertIsNone(pp(""))

    def test_load_pairs_env_and_file_longest_first(self):
        words = os.path.join(self.tmp, "words.txt")
        with open(words, "w") as f:
            f.write("# a comment\nlog file=log book\n\nbroken line\nlug=log\n")
        with mock.patch.dict(os.environ, {
            "LISTEN_WORD_REPLACEMENTS": "hey=hi;;=bad;log=login",
            "LISTEN_WORDS_FILE": words,
        }):
            pairs = self.lc.load_pairs()
        # Malformed entries drop; the result sorts longest phrase first so
        # `log file` wins over `log` at the same position.
        self.assertEqual(
            pairs,
            [("log file", "log book"), ("hey", "hi"), ("log", "login"), ("lug", "log")],
        )

    def test_load_pairs_missing_file_is_no_error(self):
        with mock.patch.dict(os.environ, {
            "LISTEN_WORD_REPLACEMENTS": "hey=hi",
            "LISTEN_WORDS_FILE": os.path.join(self.tmp, "nope.txt"),
        }):
            self.assertEqual(self.lc.load_pairs(), [("hey", "hi")])

    # -- the correction engine ----------------------------------------------

    def test_replacements_whole_word(self):
        apply = self.lc.replacement_patterns([("log", "login")])
        self.assertEqual(self.lc.apply_replacements("the log here", apply), "the login here")
        # The \b anchors keep `log` from matching inside `logger`.
        self.assertEqual(self.lc.apply_replacements("the logger here", apply), "the logger here")

    def test_replacements_carry_the_case_over(self):
        apply = self.lc.replacement_patterns([("log", "login")])
        self.assertEqual(self.lc.apply_replacements("log", apply), "login")
        self.assertEqual(self.lc.apply_replacements("LOG", apply), "LOGIN")
        self.assertEqual(self.lc.apply_replacements("Log", apply), "Login")

    def test_replacements_longest_phrase_wins(self):
        apply = self.lc.replacement_patterns([("log file", "log book"), ("log", "login")])
        self.assertEqual(self.lc.apply_replacements("the log file", apply), "the log book")
        self.assertEqual(self.lc.apply_replacements("the log", apply), "the login")

    def test_replacements_are_one_pass(self):
        # Regression: the pairs used to be applied one after another over
        # the whole text, so a correction whose result contains another
        # heard word was rewritten twice ("log book" -> "login book").
        apply = self.lc.replacement_patterns([("log file", "log book"), ("log", "login")])
        self.assertEqual(
            self.lc.apply_replacements("the log file is here, and the log too", apply),
            "the log book is here, and the login too",
        )

    def test_replacements_without_pairs_are_the_identity(self):
        self.assertIsNone(self.lc.replacement_patterns([]))
        self.assertEqual(self.lc.apply_replacements("unchanged", None), "unchanged")

    # -- the broken-pipe exit -------------------------------------------------

    def test_broken_pipe_exits_quietly(self):
        # A downstream reader exited early: no BrokenPipeError traceback.
        code = (
            "import sys; sys.path.insert(0, %r); "
            "import listen_common; listen_common.exit_quietly_on_broken_pipe()" % BIN
        )
        r = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0)
        self.assertNotIn("Traceback", r.stderr)


class TestMockProvider(unittest.TestCase):
    """bin/listen with LISTEN_PROVIDER=mock: the output contract the
    voice extension parses (`[HH:MM:SS #N] text`), and the line counter
    that survives restarts. The whisper provider needs a venv and a model,
    so the contract is pinned here instead."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="listen-mock-test-")
        self.counter = os.path.join(self.tmp, "counter")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_mock(self, extra=None):
        env = dict(os.environ)
        env.update({
            "LISTEN_PROVIDER": "mock",
            "LISTEN_MAX_WORDS": "8",
            "LISTEN_CHUNK": "4",
            "LISTEN_DELAY": "0",
            "LISTEN_COUNTER_FILE": self.counter,
            "LISTEN_WORDS_FILE": os.path.join(self.tmp, "no-words.txt"),
        })
        env.update(extra or {})
        return subprocess.run([LISTEN], env=env, capture_output=True, text=True, timeout=60)

    def test_stream_contract(self):
        r = self.run_mock()
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.splitlines()
        self.assertEqual(len(lines), 2)  # 8 words, 4 per line; one id per line
        for i, line in enumerate(lines):
            self.assertRegex(line, rf"^\[\d{{2}}:\d{{2}}:\d{{2}} #{i + 1}\] \S+( \S+)*$")
        with open(self.counter) as f:
            self.assertEqual(f.read(), "2")

    def test_counter_survives_a_restart(self):
        with open(self.counter, "w") as f:
            f.write("10")
        r = self.run_mock()
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.splitlines()  # the id is per line, not per word
        self.assertRegex(lines[0], r"^\[\d{2}:\d{2}:\d{2} #11\]")
        self.assertRegex(lines[1], r"^\[\d{2}:\d{2}:\d{2} #12\]")
        with open(self.counter) as f:
            self.assertEqual(f.read(), "12")

    def test_unknown_provider_fails_loudly(self):
        env = dict(os.environ)
        env["LISTEN_PROVIDER"] = "bogus"
        r = subprocess.run([LISTEN], env=env, capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 1)
        self.assertIn("unknown LISTEN_PROVIDER", r.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)