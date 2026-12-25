#!/usr/bin/env python3
"""Test suite for bin/ai-say: the gate and the system-TTS fallback, the daemon client,
the in-process fallback, and the ducking state machine. Everything runs against fake `pactl` and `pw-play` on PATH
and a fake Kokoro daemon on a Unix socket, so no sound card and no model are needed.

Run:  python3 -B tests/say/test_say.py        (or unittest discover -s tests/say)

The ducking tests cover what the bash original could only be checked by hand:
owner election, overlap of two says, stale-snapshot repair after a killed owner, the
churn sweep, the pw-play never-ducked rule, and SIGTERM cleanup.
"""
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SAY = os.path.join(REPO, "bin", "ai-say")

PCM = bytes(range(256)) * 4  # any bytes will do: pw-play is fake

# Real-shape `pactl list sink-inputs` output: Spotify at 80%, a pw-play stream at 30%.
LIST_SPOTIFY_PWPLAY = """\
Sink Input #5
\tDriver: PipeWire
\tClient: 4
\tSink: 62
\tSample Specification: float32le 2ch 48000Hz
\tVolume: front-left: 40960 / 80% / -6.02 dB,   front-right: 40960 / 80% / -6.02 dB
\t        balance 0.00
\tProperties:
\t\tmedia.class = "Stream/Output/Audio"
\t\tapplication.name = "Spotify"
\t\tclient.id = "160"

Sink Input #99
\tDriver: PipeWire
\tClient: 50
\tSink: 62
\tVolume: front-left: 15360 / 30% / -18.06 dB,   front-right: 15360 / 30% / -18.06 dB
\tProperties:
\t\tapplication.name = "pw-play"
"""

FAKE_PACTL = """\
#!/usr/bin/env python3
import os, sys
args = sys.argv[1:]
if args[:2] == ["list", "sink-inputs"]:
    src = os.environ.get("FAKE_PACTL_LIST_FILE")
    if src:
        with open(src) as f:
            sys.stdout.write(f.read())
elif args[:1] == ["set-sink-input-volume"] and os.environ.get("FAKE_PACTL_LOG"):
    with open(os.environ["FAKE_PACTL_LOG"], "a") as f:
        f.write(" ".join(args[1:]) + "\\n")
"""

FAKE_PW_PLAY = """\
#!/usr/bin/env python3
import os, sys
data = sys.stdin.buffer.read()
log = os.environ.get("FAKE_PWPLAY_LOG")
if log:
    with open(log, "ab") as f:
        f.write(data)
rc = int(os.environ.get("FAKE_PWPLAY_RC", "0"))
# FAKE_PWPLAY_FAIL_ONCE: a marker file that fails THIS run and is then removed, so a
# later pw-play in the same test (the in-process fallback) succeeds.
once = os.environ.get("FAKE_PWPLAY_FAIL_ONCE")
if rc and once:
    if os.path.exists(once):
        os.unlink(once)
    else:
        rc = 0
sys.exit(rc)
"""

# Stands in for the system TTS (espeak-ng on Linux, `say` on macOS -- the two
# candidates ai-say detects, in that order): records the text it was fed, optionally
# slow so tests can observe a duck mid-speech, and exit-code controllable. `say` takes
# its text as an argument and speaks it itself, so it appends instead of reading stdin.
FAKE_SYSTEM_TTS = """\
#!/usr/bin/env python3
import os, sys, time
log = os.environ.get("FAKE_ESPEAK_LOG")
name = os.path.basename(sys.argv[0])
if name == "say":
    data = (" ".join(sys.argv[1:]) + "\\n").encode()
else:
    data = sys.stdin.buffer.read()
if log:
    with open(log, "ab") as f:
        f.write(data)
time.sleep(float(os.environ.get("FAKE_ESPEAK_DELAY", "0")))
sys.exit(int(os.environ.get("FAKE_ESPEAK_RC", "0")))
"""

# Stands in for the venv interpreter + bin/kokoro-speak.py: records how the text
# arrived (KOKORO_TEXT or stdin) and emits fake PCM.
FAKE_KOKORO_PYTHON = """\
#!/usr/bin/env python3
import os, sys
text = os.environ.get("KOKORO_TEXT")
log = os.environ["FAKE_SPEAK_LOG"]
if text is not None:
    with open(log, "w") as f:
        f.write("KOKORO_TEXT:" + text)
else:
    stdin = sys.stdin.read()
    with open(log, "w") as f:
        f.write("STDIN:" + stdin)
sys.stdout.buffer.write(b"INPROCESSPCM")
"""


def write_script(path, body):
    with open(path, "w") as f:
        f.write(body)
    os.chmod(path, 0o755)


class FakeDaemon:
    """A Kokoro-protocol daemon on a Unix socket: status replies, and speak replies
    that are either refusal JSON or PCM, with an optional delay so tests can observe
    say mid-speech."""

    def __init__(self, path, loaded=True, refuse=None, speak_delay=0.0, speak_prefix=b""):
        self.path = path
        self.loaded = loaded
        self.refuse = refuse          # error string, or None to speak
        self.speak_delay = speak_delay
        self.speak_prefix = speak_prefix  # prepended to the PCM reply
        self.requests = []
        self._stop = threading.Event()
        self._server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._server.bind(path)
        self._server.listen(8)
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def __enter__(self):
        self._thread.start()
        return self

    def __exit__(self, *exc):
        self._stop.set()
        try:
            self._server.close()
        except OSError:
            pass
        self._thread.join(timeout=5)

    def _serve(self):
        # A short accept timeout so __exit__ does not wait on a blocked accept().
        self._server.settimeout(0.2)
        while not self._stop.is_set():
            try:
                conn, _ = self._server.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            threading.Thread(target=self._handle, args=(conn,), daemon=True).start()

    def _handle(self, conn):
        try:
            data = b""
            while not data.endswith(b"\n"):
                chunk = conn.recv(4096)
                if not chunk:
                    return
                data += chunk
            request = json.loads(data.decode())
            self.requests.append(request)
            if request.get("op") == "status":
                conn.sendall((json.dumps({"loaded": self.loaded}) + "\n").encode())
            elif request.get("op") == "speak":
                if self.speak_delay:
                    time.sleep(self.speak_delay)
                if self.refuse is not None:
                    conn.sendall((json.dumps({"ok": False, "error": self.refuse}) + "\n").encode())
                else:
                    conn.sendall(self.speak_prefix + PCM)
        except OSError:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass


class SayTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="say-test.")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.fakebin = os.path.join(self.tmp, "bin")
        os.mkdir(self.fakebin)
        write_script(os.path.join(self.fakebin, "pactl"), FAKE_PACTL)
        write_script(os.path.join(self.fakebin, "pw-play"), FAKE_PW_PLAY)
        write_script(os.path.join(self.fakebin, "espeak-ng"), FAKE_SYSTEM_TTS)
        # macOS has `say` and no espeak-ng; ai-say detects `say` first, so the stub
        # has to be there too or the real /usr/bin/say speaks and nothing is logged.
        write_script(os.path.join(self.fakebin, "say"), FAKE_SYSTEM_TTS)
        self.list_file = os.path.join(self.tmp, "sink-inputs.txt")
        with open(self.list_file, "w") as f:
            f.write(LIST_SPOTIFY_PWPLAY)
        self.vol_log = os.path.join(self.tmp, "volumes.log")
        self.play_log = os.path.join(self.tmp, "played.bin")
        self.espeak_log = os.path.join(self.tmp, "espeak.bin")
        open(self.vol_log, "w").close()
        self.state_dir = os.path.join(self.tmp, "say-duck.d")
        self.socket_path = os.path.join(self.tmp, "kokoro.sock")

    # -- helpers -----------------------------------------------------------------
    def env(self, **extra):
        env = dict(os.environ)
        env["PATH"] = self.fakebin + os.pathsep + env["PATH"]
        env["KOKORO_SOCKET"] = self.socket_path
        env["SAY_DUCK_STATE_DIR"] = self.state_dir
        env["SAY_DUCK_FADE_DOWN"] = "0.1"
        env["SAY_DUCK_FADE_UP"] = "0.1"
        env["FAKE_PACTL_LIST_FILE"] = self.list_file
        env["FAKE_PACTL_LOG"] = self.vol_log
        env["FAKE_PWPLAY_LOG"] = self.play_log
        env["FAKE_ESPEAK_LOG"] = self.espeak_log
        env.pop("KOKORO_ALLOW_LOAD", None)
        env.pop("SAY_TTS", None)
        env.update({k: str(v) for k, v in extra.items()})
        return env

    def espeak_text(self):
        if not os.path.exists(self.espeak_log):
            return None
        with open(self.espeak_log, "rb") as f:
            return f.read()

    def run_say(self, args=None, stdin=b"", env=None, timeout=30):
        return subprocess.run([SAY] + (args or []), input=stdin, capture_output=True,
                              env=env or self.env(), timeout=timeout)

    def start_say(self, args, env=None):
        return subprocess.Popen([SAY] + list(args),
                                stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                env=env or self.env())

    def volume_sets(self, stream_id=None):
        """[(stream, "80%"), ...] in call order."""
        entries = []
        with open(self.vol_log) as f:
            for line in f:
                parts = line.split()
                if len(parts) == 2:
                    entries.append(tuple(parts))
        if stream_id is None:
            return entries
        return [e for e in entries if e[0] == str(stream_id)]

    def wait_for(self, predicate, timeout=5.0, what="condition"):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if predicate():
                return True
            time.sleep(0.05)
        self.fail("timed out waiting for " + what)

    def state_files(self):
        if not os.path.isdir(self.state_dir):
            return []
        return sorted(os.listdir(self.state_dir))

    def dead_pid(self):
        try:
            with open("/proc/sys/kernel/pid_max") as f:
                return int(f.read()) + 1
        except OSError:
            return 4194305


# ---- the gate and the system-TTS fallback ----------------------------------------------------------------------
class TestGate(SayTest):
    def test_not_loaded_falls_back_to_system_tts(self):
        # No daemon socket at all: the fallback speaks, and nothing went through pw-play.
        proc = self.run_say(["hello"], env=self.env(SAY_DUCK=0))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertIn("speaking with", proc.stderr.decode())
        self.assertEqual(self.espeak_text(), b"hello\n")
        self.assertFalse(os.path.exists(self.play_log))

    def test_daemon_down_falls_back(self):
        # The socket path exists but nothing answers: state "none", same fallback.
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.bind(self.socket_path)  # bound, never accepting
        self.addCleanup(sock.close)
        proc = self.run_say(["hello"], env=self.env(SAY_DUCK=0))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertIn("(none)", proc.stderr.decode())
        self.assertEqual(self.espeak_text(), b"hello\n")

    def test_no_system_tts_exits_3(self):
        # SAY_TTS="" means "no fallback": the old exit-3 contract, gate message intact.
        proc = self.run_say(["hello"], env=self.env(SAY_TTS="", SAY_DUCK=0))
        self.assertEqual(proc.returncode, 3)
        self.assertIn("not loaded", proc.stderr.decode())
        self.assertIn("KOKORO_ALLOW_LOAD=1", proc.stderr.decode())
        self.assertIsNone(self.espeak_text())
        self.assertEqual(self.state_files(), [])

    def test_allow_load_never_uses_fallback(self):
        # KOKORO_ALLOW_LOAD=1 is the explicit opt-in to load the model: the gate is
        # open, so the fallback must not preempt the in-process path.
        speak_log = os.path.join(self.tmp, "speak.log")
        fake_python = os.path.join(self.fakebin, "venv-python")
        write_script(fake_python, FAKE_KOKORO_PYTHON)
        proc = self.run_say(["hello"], env=self.env(
            SAY_DUCK=0, KOKORO_ALLOW_LOAD=1, KOKORO_PYTHON=fake_python,
            FAKE_SPEAK_LOG=speak_log))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertIsNone(self.espeak_text())

    def test_usage_empty_text_exits_2(self):
        proc = self.run_say([""])
        self.assertEqual(proc.returncode, 2)
        self.assertIn("Usage", proc.stderr.decode())

    def test_usage_empty_stdin_exits_2(self):
        proc = self.run_say(stdin=b"\n  \n")
        self.assertEqual(proc.returncode, 2)
        self.assertIn("Usage", proc.stderr.decode())


# ---- the daemon path ----------------------------------------------------------------
class TestDaemonPath(SayTest):
    def test_speak_streams_pcm(self):
        with FakeDaemon(self.socket_path) as daemon:
            proc = self.run_say(["hello", "world"], env=self.env(SAY_DUCK=0))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        with open(self.play_log, "rb") as f:
            self.assertEqual(f.read(), PCM)
        speaks = [r for r in daemon.requests if r["op"] == "speak"]  # status probe too
        self.assertEqual(len(speaks), 1)
        self.assertEqual(speaks[0]["text"], "hello world")
        self.assertFalse(speaks[0]["allow_load"])  # never ask the daemon to load

    def test_stdin_is_one_speak_per_line(self):
        with FakeDaemon(self.socket_path) as daemon:
            proc = self.run_say(stdin=b"one\n\n  two  \n", env=self.env(SAY_DUCK=0))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        texts = [r["text"] for r in daemon.requests if r["op"] == "speak"]
        self.assertEqual(texts, ["one", "two"])

    def test_refusal_falls_back(self):
        # A refusal is a JSON reply, not audio: parse it, report it, and speak with
        # the system TTS instead (the gate applies again).
        with FakeDaemon(self.socket_path, refuse="model not loaded"):
            proc = self.run_say(["hello"], env=self.env(SAY_DUCK=0))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertIn("model not loaded", proc.stderr.decode())
        self.assertEqual(self.espeak_text(), b"hello\n")
        # pw-play ran (say starts it before the first speak) but received no audio.
        with open(self.play_log, "rb") as f:
            self.assertEqual(f.read(), b"")

    def test_audio_starting_with_brace_is_audio(self):
        # The refusal check parses the first line as JSON; PCM that happens to start
        # with b"{" must fall through as audio (the old byte-match trap).
        with FakeDaemon(self.socket_path, speak_prefix=b"{not json"):
            proc = self.run_say(["hello"], env=self.env(SAY_DUCK=0))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        with open(self.play_log, "rb") as f:
            self.assertEqual(f.read(), b"{not json" + PCM)

    def test_refusal_falls_back_to_system_tts(self):
        # A refusal means "the model is gone / do not load". The gate applies again:
        # system TTS speaks instead. Even with KOKORO_ALLOW_LOAD=1, say must not
        # retry in-process -- that would load the model the daemon just refused.
        speak_log = os.path.join(self.tmp, "speak.log")
        fake_python = os.path.join(self.fakebin, "venv-python")
        write_script(fake_python, FAKE_KOKORO_PYTHON)
        with FakeDaemon(self.socket_path, refuse="model not loaded"):
            proc = self.run_say(["hello"], env=self.env(
                SAY_DUCK=0, KOKORO_ALLOW_LOAD=1, KOKORO_PYTHON=fake_python,
                FAKE_SPEAK_LOG=speak_log))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertIn("model not loaded", proc.stderr.decode())
        self.assertIn("speaking with", proc.stderr.decode())
        self.assertEqual(self.espeak_text(), b"hello\n")
        self.assertFalse(os.path.exists(speak_log))  # the venv was never run

    def test_playback_failure_without_allow_load_gives_up(self):
        # The daemon spoke fine but pw-play failed: the in-process fallback would
        # load the model, so say gives up instead.
        with FakeDaemon(self.socket_path):
            proc = self.run_say(["hello"], env=self.env(SAY_DUCK=0, FAKE_PWPLAY_RC=1))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("giving up", proc.stderr.decode())

    def test_playback_failure_with_allow_load_falls_back(self):
        # pw-play failed and KOKORO_ALLOW_LOAD=1: warn, then speak in-process.
        speak_log = os.path.join(self.tmp, "speak.log")
        fake_python = os.path.join(self.fakebin, "venv-python")
        write_script(fake_python, FAKE_KOKORO_PYTHON)
        fail_once = os.path.join(self.tmp, "fail-once")
        open(fail_once, "w").close()
        with FakeDaemon(self.socket_path):
            proc = self.run_say(["hello"], env=self.env(
                SAY_DUCK=0, KOKORO_ALLOW_LOAD=1, FAKE_PWPLAY_RC=1,
                FAKE_PWPLAY_FAIL_ONCE=fail_once,
                KOKORO_PYTHON=fake_python, FAKE_SPEAK_LOG=speak_log))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertIn("falling back", proc.stderr.decode())
        with open(self.play_log, "rb") as f:
            # First pw-play logged the daemon's PCM, the fallback one the in-process PCM.
            self.assertTrue(f.read().endswith(b"INPROCESSPCM"))
        with open(speak_log) as f:
            self.assertEqual(f.read(), "KOKORO_TEXT:hello")


# ---- the in-process path -------------------------------------------------------------
class TestInProcess(SayTest):
    def test_argv_mode(self):
        speak_log = os.path.join(self.tmp, "speak.log")
        fake_python = os.path.join(self.fakebin, "venv-python")
        write_script(fake_python, FAKE_KOKORO_PYTHON)
        proc = self.run_say(["hello", "there"], env=self.env(
            SAY_DUCK=0, KOKORO_ALLOW_LOAD=1, KOKORO_PYTHON=fake_python, FAKE_SPEAK_LOG=speak_log))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        with open(self.play_log, "rb") as f:
            self.assertEqual(f.read(), b"INPROCESSPCM")
        with open(speak_log) as f:
            self.assertEqual(f.read(), "KOKORO_TEXT:hello there")

    def test_stdin_mode(self):
        speak_log = os.path.join(self.tmp, "speak.log")
        fake_python = os.path.join(self.fakebin, "venv-python")
        write_script(fake_python, FAKE_KOKORO_PYTHON)
        proc = self.run_say(stdin=b"one\ntwo\n", env=self.env(
            SAY_DUCK=0, KOKORO_ALLOW_LOAD=1, KOKORO_PYTHON=fake_python, FAKE_SPEAK_LOG=speak_log))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        with open(speak_log) as f:
            self.assertEqual(f.read(), "STDIN:one\ntwo\n")

    def test_missing_venv_exits_1(self):
        proc = self.run_say(["hello"], env=self.env(
            SAY_DUCK=0, KOKORO_ALLOW_LOAD=1, KOKORO_PYTHON=os.path.join(self.tmp, "nope")))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("not installed", proc.stderr.decode())


# ---- ducking --------------------------------------------------------------------------
class TestDucking(SayTest):
    def test_owner_roundtrip(self):
        # One say, two streams: Spotify ducked 80 -> 40 -> 80, pw-play never ducked
        # but raised to the own level. State dir clean afterwards.
        with FakeDaemon(self.socket_path, speak_delay=0.3):
            proc = self.run_say(["hello"], env=self.env())
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        spotify = self.volume_sets(5)
        self.assertIn(("5", "40%"), spotify)          # ducked
        self.assertEqual(spotify[-1], ("5", "80%"))   # landed exactly on the saved value
        self.assertIn(("99", "100%"), self.volume_sets(99))  # speech at full level
        ducked_pw = [e for e in self.volume_sets(99) if e[1] != "100%"]
        self.assertEqual(ducked_pw, [])               # pw-play is never ducked
        self.assertEqual(self.state_files(), ["lock"])

    def test_overlap_shares_one_duck(self):
        # A ducks and speaks slowly; B starts mid-speech, registers only, and must
        # not snapshot the ducked levels. The ducked value is set exactly once, and
        # the restore happens after the LAST say ends.
        with FakeDaemon(self.socket_path, speak_delay=1.2):
            proc_a = self.start_say(["A"])
            self.wait_for(lambda: os.path.exists(os.path.join(self.state_dir, "snapshot")),
                         what="A's snapshot")
            proc_b = self.start_say(["B"])
            self.wait_for(lambda: len(self.state_files()) >= 3,  # lock + 2 instances + snapshot
                         what="B's registration")
            # While both speak, B has ducked nothing: only A's fade-down ran.
            time.sleep(0.3)
            self.assertEqual(len(self.volume_sets(5)), 2, "only the owner fades down")
            rc_a, rc_b = proc_a.wait(timeout=20), proc_b.wait(timeout=20)
        self.assertEqual(rc_a, 0)
        self.assertEqual(rc_b, 0)
        spotify = self.volume_sets(5)
        self.assertEqual([e for e in spotify if e[1] == "40%"], [("5", "40%")])
        self.assertEqual(spotify[-1], ("5", "80%"))
        self.assertEqual(self.state_files(), ["lock"])

    def test_stale_owner_repaired(self):
        # A say killed hard left its snapshot and a ducked stream behind. The next say
        # repairs the stream BEFORE taking its own duck.
        os.makedirs(self.state_dir)
        dead = self.dead_pid()
        with open(os.path.join(self.state_dir, "instance.%d.7" % dead), "w") as f:
            f.write("")
        with open(os.path.join(self.state_dir, "snapshot"), "w") as f:
            f.write("5 80 40 Spotify\n")
        with open(self.list_file, "w") as f:
            f.write(LIST_SPOTIFY_PWPLAY.replace("80%", "40%"))  # left ducked
        with FakeDaemon(self.socket_path, speak_delay=0.2):
            proc = self.run_say(["hello"], env=self.env())
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        spotify = self.volume_sets(5)
        self.assertEqual(spotify[0], ("5", "80%"))  # stale repair ran first
        self.assertEqual(self.state_files(), ["lock"])

    def test_churn_sweep(self):
        # Spotify's stream reconnects mid-speech under a new id at the ducked level.
        # After the fade-up, the sweep matches by app name and raises it back.
        with FakeDaemon(self.socket_path, speak_delay=0.8):
            proc = self.start_say(["hello"])
            self.wait_for(lambda: os.path.exists(os.path.join(self.state_dir, "snapshot")),
                         what="the snapshot")
            time.sleep(0.2)
            churned = LIST_SPOTIFY_PWPLAY.replace(
                "Sink Input #5", "Sink Input #9").replace("/ 80% /", "/ 40% /")
            churned = churned.replace("front-left: 40960", "front-left: 20480").replace(
                "front-right: 40960", "front-right: 20480")
            with open(self.list_file, "w") as f:
                f.write(churned)
            rc = proc.wait(timeout=20)
        self.assertEqual(rc, 0)
        self.assertIn(("9", "80%"), self.volume_sets(9))  # churned stream repaired
        self.assertEqual(self.state_files(), ["lock"])

    def test_sigterm_restores(self):
        # say.ts aborts with SIGTERM: the volumes come back and the state dir is
        # cleaned even though the speech never finished. Wait for the duck to land
        # (the snapshot marker appears BEFORE the first volume set, so killing on the
        # marker raced the duck and lost on a loaded box: nothing was ducked yet,
        # nothing to restore, and the 40% assertion failed).
        with FakeDaemon(self.socket_path, speak_delay=2.0):
            proc = self.start_say(["hello"])
            self.wait_for(lambda: ("5", "40%") in self.volume_sets(5),
                         what="the ducked volume")
            proc.send_signal(15)  # SIGTERM
            rc = proc.wait(timeout=20)
        self.assertEqual(rc, 143)
        spotify = self.volume_sets(5)
        self.assertIn(("5", "40%"), spotify)
        self.assertEqual(spotify[-1], ("5", "80%"))
        self.assertEqual(self.state_files(), ["lock"])

    def test_fallback_speech_is_not_ducked(self):
        # The gate is closed: ai-say falls back to espeak-ng. Spotify is ducked and
        # restored as usual; the espeak-ng stream (speech) is never ducked.
        with open(self.list_file, "w") as f:
            f.write(LIST_SPOTIFY_PWPLAY + """
Sink Input #42
\tDriver: PipeWire
\tClient: 51
\tVolume: front-left: 33554 / 65% / -14.00 dB
\tProperties:
\t\tapplication.name = "espeak-ng"
""")
        proc = self.run_say(["hello"], env=self.env(FAKE_ESPEAK_DELAY="0.3"))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertEqual(self.espeak_text(), b"hello\n")
        spotify = self.volume_sets(5)
        self.assertIn(("5", "40%"), spotify)          # ducked
        self.assertEqual(spotify[-1], ("5", "80%"))   # restored
        self.assertEqual(self.volume_sets(42), [])    # speech: never touched
        self.assertEqual(self.state_files(), ["lock"])

    def test_duck_off_is_neutral(self):
        with FakeDaemon(self.socket_path, speak_delay=0.2):
            proc = self.run_say(["hello"], env=self.env(SAY_DUCK=0))
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        self.assertEqual(self.volume_sets(), [])
        self.assertEqual(self.state_files(), [])


# ---- the stream parser -----------------------------------------------------------------
class TestParser(SayTest):
    def load_say_module(self):
        # bin/ai-say has no .py suffix; load it explicitly, without writing bytecode
        # next to it. fakebin first so any PATH lookup finds the fakes, not the host's
        # real binaries (CI runners have no PipeWire).
        sys.dont_write_bytecode = True
        saved_path = os.environ.get("PATH")
        os.environ["PATH"] = self.fakebin + os.pathsep + (saved_path or "")
        try:
            import importlib.machinery
            import importlib.util
            loader = importlib.machinery.SourceFileLoader("say_under_test", SAY)
            spec = importlib.util.spec_from_loader("say_under_test", loader)
            module = importlib.util.module_from_spec(spec)
            loader.exec_module(module)
            return module
        finally:
            if saved_path is None:
                os.environ.pop("PATH", None)
            else:
                os.environ["PATH"] = saved_path

    def with_fake_pactl_env(self, module):
        """Run module.list_streams() against the fake pactl, restoring os.environ."""
        saved = {k: os.environ.get(k) for k in ("PATH", "FAKE_PACTL_LIST_FILE")}
        os.environ["PATH"] = self.fakebin + os.pathsep + (saved["PATH"] or "")
        os.environ["FAKE_PACTL_LIST_FILE"] = self.list_file
        try:
            return module.list_streams()
        finally:
            for key, value in saved.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value

    def test_parses_real_shape(self):
        module = self.load_say_module()
        self.assertEqual(self.with_fake_pactl_env(module),
                         [("5", "80", "Spotify"), ("99", "30", "pw-play")])

    def test_app_name_with_spaces_and_volumeless_stream(self):
        with open(self.list_file, "w") as f:
            f.write(
                "Sink Input #7\n"
                "\tVolume: front-left: 32768 / 64% / -12.04 dB\n"
                "\tProperties:\n"
                '\t\tapplication.name = "Firefox Nightly"\n'
                "\n"
                "Sink Input #8\n"  # no Volume: line -> not reported
                "\tProperties:\n"
                '\t\tapplication.name = "muted-app"\n'
            )
        module = self.load_say_module()
        self.assertEqual(self.with_fake_pactl_env(module), [("7", "64", "Firefox Nightly")])


# ---- the socket path rule -----------------------------------------------------------------
class TestSocketPathRule(SayTest):
    """bin/ai-say must compute the daemon socket exactly the way bin/kokoro-serve binds
    it: KOKORO_SOCKET wins; else $XDG_RUNTIME_DIR/kokoro-tts.sock; else
    /tmp/kokoro-tts-<uid>.sock. The uid suffix is load-bearing: the daemon binds it
    whenever XDG_RUNTIME_DIR is unset, while the client mirrors used to look for
    /tmp/kokoro-tts.sock -- on any box without a systemd user session the clients could
    never find the daemon (and the unsuffixed name is guessable in world-writable /tmp).
    """

    def socket_for(self, **env):
        """Import bin/ai-say with `env` patched into os.environ (a None value removes
        the key) and return the KOKORO_SOCKET it computed at import time."""
        sys.dont_write_bytecode = True
        import importlib.machinery
        import importlib.util
        keys = ("KOKORO_SOCKET", "XDG_RUNTIME_DIR", "PATH")
        saved = {k: os.environ.get(k) for k in keys}
        os.environ["PATH"] = self.fakebin + os.pathsep + (saved["PATH"] or "")
        for k, v in env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        try:
            loader = importlib.machinery.SourceFileLoader("say_socket_probe", SAY)
            spec = importlib.util.spec_from_loader("say_socket_probe", loader)
            module = importlib.util.module_from_spec(spec)
            loader.exec_module(module)
            return module.KOKORO_SOCKET
        finally:
            for k, v in saved.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

    def test_kokoro_socket_wins(self):
        self.assertEqual(
            self.socket_for(KOKORO_SOCKET="/custom/k.sock", XDG_RUNTIME_DIR="/xdg"),
            "/custom/k.sock")

    def test_xdg_used_when_no_override(self):
        self.assertEqual(
            self.socket_for(KOKORO_SOCKET=None, XDG_RUNTIME_DIR="/some/xdg"),
            os.path.join("/some/xdg", "kokoro-tts.sock"))

    def test_tmp_fallback_has_uid_suffix(self):
        self.assertEqual(
            self.socket_for(KOKORO_SOCKET=None, XDG_RUNTIME_DIR=None),
            "/tmp/kokoro-tts-%d.sock" % os.getuid())

    def test_empty_xdg_falls_back_to_uid_suffix(self):
        self.assertEqual(
            self.socket_for(KOKORO_SOCKET=None, XDG_RUNTIME_DIR=""),
            "/tmp/kokoro-tts-%d.sock" % os.getuid())

    def test_fallback_end_to_end(self):
        """With no XDG_RUNTIME_DIR, ai-say must reach a daemon bound at the
        uid-suffixed /tmp path -- the exact divergence this rule fixes."""
        path = "/tmp/kokoro-tts-%d.sock" % os.getuid()
        if os.path.exists(path):
            self.skipTest("a daemon already holds %s" % path)
        self.addCleanup(lambda: os.path.exists(path) and os.unlink(path))
        with FakeDaemon(path) as daemon:
            env = self.env(SAY_DUCK=0)
            env.pop("KOKORO_SOCKET")
            env.pop("XDG_RUNTIME_DIR", None)
            proc = self.run_say(["hello"], env=env)
        self.assertEqual(proc.returncode, 0, proc.stderr.decode())
        speaks = [r for r in daemon.requests if r["op"] == "speak"]
        self.assertEqual(len(speaks), 1)
        self.assertEqual(speaks[0]["text"], "hello")



if __name__ == "__main__":
    unittest.main(verbosity=2)