#!/usr/bin/env python3
"""Test suite for the listen stack: the pieces the two providers share
(listen_common.py), micd's wake gate -- the logic that decides what noise
reaches the buffer -- and the mock provider end to end.

Everything runs on the system python3 with temp files and fake HOME /
XDG_RUNTIME_DIR: no microphone, no whisper model, no sound card, no daemon.
The whisper provider itself needs its venv and a model, so it is not run
here; its shared logic is, and the mock provider pins the output contract
(`[HH:MM:SS #N] text`) that micd and the voice extension parse.

bin/micd and bin/listen_common.py carry no package structure, so they are
imported by path (importlib), with every state path the module computes at
import time patched to a temp directory -- a test run never touches the real
daemon's files.

Run:  python3 -B tests/listen/test_listen.py
"""

import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from importlib.machinery import SourceFileLoader
from unittest import mock

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BIN = os.path.join(REPO, "bin")
LISTEN = os.path.join(BIN, "listen")
MICD = os.path.join(BIN, "micd")


def load_by_path(name, path):
    """Import a bin/ script by path (they are not a package, and some carry
    no .py suffix, so the loader must be named explicitly)."""
    loader = SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def load_micd(tmp):
    """Import bin/micd with every state path pointed at a temp directory.

    The module computes its paths from the environment at import time, so
    XDG_RUNTIME_DIR must be set before the import; the HOME-derived ones are
    patched after. Nothing a test writes can reach the real daemon.
    """
    xdg = os.path.join(tmp, "xdg")
    os.makedirs(xdg, exist_ok=True)
    os.environ["XDG_RUNTIME_DIR"] = xdg
    mod = load_by_path("micd_under_test", MICD)
    mod.CONFIG_DIR = os.path.join(tmp, "config")
    mod.CONFIG_FILE = os.path.join(tmp, "config", "config.json")
    mod.STATE_DIR = os.path.join(tmp, "state")
    os.makedirs(mod.STATE_DIR, exist_ok=True)
    mod.BUFFER_FILE = os.path.join(tmp, "state", "transcript.log")
    mod.STATE_FILE = os.path.join(xdg, "micd.state")
    mod.STATS_FILE = os.path.join(xdg, "micd.stats")
    mod.WAKE_FILE = os.path.join(xdg, "audio-mode.wake.txt")
    mod.CMD_FILE = os.path.join(xdg, "micd.cmd")
    mod.ACK_FILE = os.path.join(xdg, "micd.ack")
    mod.SPOKE_FILE = os.path.join(xdg, "audio-mode.spoke")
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


class TestMicdWakeGate(unittest.TestCase):
    """micd's gate: the wake-phrase match, the conversation windows, the
    config merge, and what _handle_line writes where."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="micd-gate-test-")
        cls.micd = load_micd(cls.tmp)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def setUp(self):
        m = self.micd
        # A known-clean slate: no config, no buffer, no wake file, no spoke.
        for path in (m.CONFIG_FILE, m.BUFFER_FILE, m.WAKE_FILE, m.SPOKE_FILE):
            try:
                os.remove(path)
            except OSError:
                pass
        open(m.BUFFER_FILE, "w").close()
        open(m.WAKE_FILE, "w").close()
        self.d = m.MicDaemon()
        self.events = []
        # The ring is feedback, never what is under test: capture, do not run.
        self.d._overlay = self.events.append

    def read(self, path):
        with open(path) as f:
            return f.read()

    # -- the wake-phrase match ------------------------------------------------

    def test_wake_match(self):
        d = self.d
        self.assertTrue(d._wake_match("hey jarvis turn on the lights"))
        self.assertTrue(d._wake_match("JARVIS do it"))  # case-insensitive
        self.assertTrue(d._wake_match("[12:34:56 #7] jarvis wake up"))  # stamp stripped
        self.assertTrue(d._wake_match("okay jarvis do it"))  # not only at the start
        self.assertTrue(d._wake_match("please tell me the time"))  # multi-word phrase

    def test_wake_match_respects_word_boundaries(self):
        self.assertFalse(self.d._wake_match("jarvison called me"))

    def test_wake_match_scans_only_the_window(self):
        # The phrase must appear within the first wake_window words (5).
        d = self.d
        self.assertFalse(d._wake_match("one two three four five jarvis works"))
        self.assertTrue(d._wake_match("one two three four jarvis works"))

    def test_wake_match_empty_line(self):
        self.assertFalse(self.d._wake_match(""))
        self.assertFalse(self.d._wake_match("   "))

    # -- the line stamp -------------------------------------------------------

    def test_line_start_without_a_stamp(self):
        self.assertIsNone(self.d._line_start("just words"))

    def test_line_start_reads_the_stamp(self):
        now = time.time()
        stamp = time.strftime("[%H:%M:%S", time.localtime(now))
        ts = self.d._line_start(f"{stamp} hello there")
        self.assertAlmostEqual(ts, now, delta=5)

    def test_line_start_rolls_over_midnight(self):
        # A line stamped more than a minute in the future (23:59:58 read at
        # 00:00:03) started yesterday, not tomorrow.
        now = time.time()
        future = time.strftime("%H:%M:%S", time.localtime(now + 600))
        ts = self.d._line_start(f"[{future}] hello there")
        self.assertLess(ts, now)
        self.assertGreater(ts, now - 86400)

    # -- the pass gate ----------------------------------------------------------

    def test_passes_a_wake_line(self):
        self.assertTrue(self.d._passes("hey jarvis do it"))

    def test_passes_drops_short_noise(self):
        # One word is never enough (MIN_WORDS), wake phrase or not.
        self.assertFalse(self.d._passes("uh"))

    def test_passes_drops_cold_noise(self):
        # No wake phrase, no recent pass, no recent speech: dropped.
        self.assertFalse(self.d._passes("some kitchen noise here"))

    def test_passes_the_follow_on_window(self):
        # Whisper splits one sentence at a pause: a real-word line right
        # behind a passing line also passes.
        self.d.last_pass_ts = time.time()
        self.assertTrue(self.d._passes("and then the rest of the sentence"))

    def test_passes_the_reply_window(self):
        m = self.micd
        now = time.time()
        with open(m.SPOKE_FILE, "w") as f:
            f.write("done")
        # The stamp carries whole seconds, so the answer starts at floor(now)
        # at the earliest: the agent must have spoken a second before.
        os.utime(m.SPOKE_FILE, (now - 1, now - 1))
        # Speech that starts soon after the agent spoke is an answer.
        stamp = time.strftime("[%H:%M:%S", time.localtime(now))
        self.assertTrue(self.d._passes(f"{stamp} yes that is right"))
        # A line stamped long before the agent spoke is not.
        old = time.strftime("[%H:%M:%S", time.localtime(now - 120))
        self.assertFalse(self.d._passes(f"{old} some old noise here"))

    # -- the config merge --------------------------------------------------------

    def test_load_config_defaults_without_a_file(self):
        self.assertEqual(
            self.micd.load_config()["wake_phrases"],
            self.micd.DEFAULT_CONFIG["wake_phrases"],
        )

    def test_load_config_merges_the_user_file(self):
        m = self.micd
        os.makedirs(m.CONFIG_DIR, exist_ok=True)
        with open(m.CONFIG_FILE, "w") as f:
            json.dump({"wake_phrases": [" Jarvis ", "", "KOKORO"],
                       "wake_window": 3, "record": False,
                       "silence_ms": 0, "ring": "yes"}, f)
        cfg = m.load_config()
        self.assertEqual(cfg["wake_phrases"], ["jarvis", "kokoro"])
        self.assertEqual(cfg["wake_window"], 3)
        self.assertFalse(cfg["record"])
        self.assertEqual(cfg["silence_ms"], 2500)  # 0 is not a valid pause
        self.assertTrue(cfg["ring"])  # a non-bool leaves the default

    def test_load_config_survives_broken_json(self):
        m = self.micd
        os.makedirs(m.CONFIG_DIR, exist_ok=True)
        with open(m.CONFIG_FILE, "w") as f:
            f.write("{not json")
        self.assertEqual(m.load_config()["wake_window"], m.DEFAULT_CONFIG["wake_window"])

    # -- what a line becomes ------------------------------------------------------

    def test_handle_line_buffers_a_wake_line(self):
        d = self.d
        d._handle_line("[12:00:00 #1] jarvis turn on the lights")
        self.assertEqual(d.buffered_count, 1)
        self.assertEqual(d.dropped_count, 0)
        self.assertTrue(d.utter_passed)
        self.assertEqual(self.read(self.micd.BUFFER_FILE), "[12:00:00 #1] jarvis turn on the lights\n")
        self.assertEqual(self.read(self.micd.WAKE_FILE), "[12:00:00 #1] jarvis turn on the lights\n")

    def test_handle_line_drops_noise(self):
        d = self.d
        d._handle_line("[12:00:00 #2] some kitchen noise here")
        self.assertEqual(d.buffered_count, 0)
        self.assertEqual(d.dropped_count, 1)
        self.assertEqual(self.read(self.micd.BUFFER_FILE), "")
        self.assertFalse(d.utter_passed)

    def test_handle_line_stamps_an_unstamped_line(self):
        self.d._handle_line("jarvis do it")
        self.assertRegex(self.read(self.micd.BUFFER_FILE).strip(),
                         r"^\[\d{2}:\d{2}:\d{2}\] jarvis do it$")

    def test_handle_line_while_not_recording(self):
        self.d.recording = False
        self.d._handle_line("[12:00:00 #1] jarvis do it")
        self.assertEqual((self.d.buffered_count, self.d.dropped_count), (0, 0))
        self.assertEqual(self.read(self.micd.BUFFER_FILE), "")

    def test_handle_line_evt_frames_the_utterance(self):
        d = self.d
        d._handle_line("[EVT] listening")
        self.assertEqual(self.events, ["listening"])
        self.assertEqual((d.buffered_count, d.dropped_count), (0, 0))
        d._handle_line("[12:00:00 #3] jarvis do it")
        d._handle_line("[EVT] done")
        # One passing line turns the whole utterance green.
        self.assertEqual(self.events, ["listening", "pass"])
        self.assertFalse(d.utter_passed)

    def test_handle_line_evt_drop_verdict(self):
        d = self.d
        d._handle_line("[EVT] listening")
        d._handle_line("[EVT] done")  # an utterance with no passing line
        self.assertEqual(self.events, ["listening", "drop"])

    # -- the control channel --------------------------------------------------------

    def test_run_op_status_and_unknown(self):
        res = self.d.run_op("status", "")
        self.assertTrue(res["ok"])
        self.assertIn("buffered", res)
        self.assertIn("muted", res)
        res = self.d.run_op("bogus", "")
        self.assertFalse(res["ok"])
        self.assertIn("unknown op", res["error"])

    def test_run_op_record_off_persists_and_releases_the_ring(self):
        res = self.d.run_op("record", "off")
        self.assertTrue(res["ok"])
        self.assertFalse(self.d.recording)
        # A stopped mic must not leave the ring stuck in the listening state.
        self.assertEqual(self.events, ["clear"])
        with open(self.micd.CONFIG_FILE) as f:
            self.assertFalse(json.load(f)["record"])

    def test_run_op_clear_resets_everything(self):
        d = self.d
        d._handle_line("[12:00:00 #1] jarvis do it")
        res = d.run_op("clear", "")
        self.assertTrue(res["ok"])
        self.assertEqual((d.buffered_count, d.dropped_count), (0, 0))
        self.assertEqual(self.read(self.micd.BUFFER_FILE), "")
        self.assertEqual(self.read(self.micd.WAKE_FILE), "")

    # -- the CPU meter ---------------------------------------------------------------

    @unittest.skipUnless(os.path.isdir("/proc"), "CpuMeter reads /proc")
    def test_cpu_meter_first_sample_is_zero(self):
        meter = self.micd.CpuMeter([os.getpid()])
        self.assertEqual(meter.sample(), 0.0)  # no previous sample yet
        self.assertGreaterEqual(meter.sample(), 0.0)


class TestMockProvider(unittest.TestCase):
    """bin/listen with LISTEN_PROVIDER=mock: the output contract micd and
    the voice extension parse (`[HH:MM:SS #N] text`), and the line counter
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


class TestMicdCli(unittest.TestCase):
    """`micd query` / `micd status` against a fake HOME and runtime dir:
    never the real daemon's files."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="micd-cli-test-")
        os.makedirs(os.path.join(self.tmp, "xdg"), exist_ok=True)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_micd(self, args):
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": self.tmp,
            "XDG_RUNTIME_DIR": os.path.join(self.tmp, "xdg"),
        }
        # The test's own interpreter, not a PATH lookup: a shell shim on PATH
        # (mise and friends) can fail under a fake HOME.
        return subprocess.run([sys.executable, MICD] + args, env=env,
                              capture_output=True, text=True, timeout=30)

    def test_status_without_a_daemon(self):
        r = self.run_micd(["status"])
        self.assertEqual(r.returncode, 1)
        self.assertIn("not running", r.stdout)

    def test_query_without_a_buffer(self):
        r = self.run_micd(["query"])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("buffer empty", r.stdout)

    def test_query_prints_the_last_n_lines(self):
        state = os.path.join(self.tmp, ".local", "state", "micd")
        os.makedirs(state, exist_ok=True)
        with open(os.path.join(state, "transcript.log"), "w") as f:
            f.write("[01:02:03 #1] jarvis one\n[01:02:04 #2] jarvis two\n[01:02:05 #3] jarvis three\n")
        r = self.run_micd(["query", "-n", "2"])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.splitlines(),
                         ["[01:02:04 #2] jarvis two", "[01:02:05 #3] jarvis three"])

    def test_query_bad_n_falls_back_to_the_default(self):
        r = self.run_micd(["query", "-n", "abc"])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("buffer empty", r.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)