#!/usr/bin/env python3
"""The devbox auto-entry partial (variants/shared/_devbox.sh), pinned.

check_for_devbox is the one copy of devbox auto-entry: the shared profile
sources it, and the termux profile sources the same partial for its cd hook
(a stale termux-only copy drifted from the shared one until the extraction).
Pinned here: the three branches (no devbox.json / entering / recompute on a
different path), the DEVBOX_SETUP default, the installer fallback, and that
no second definition crept back into a profile.

Each test sources the partial in a bash subprocess with a fake `devbox` (and
fake `curl` for the fallback) on PATH, so nothing real is installed or run.
"""
import os
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PARTIAL = os.path.join(REPO, "variants", "shared", "_devbox.sh")

failures = 0


def check(name, cond, detail=""):
    global failures
    if cond:
        print(f"ok   {name}")
    else:
        failures += 1
        print(f"FAIL {name} {detail}")


FAKE_DEVBOX = """#!/usr/bin/env bash
echo "argv:$*" >> "$DEVBOX_LOG"
echo "setup:${DEVBOX_SETUP-unset}" >> "$DEVBOX_LOG"
if [ "$1" = "shellenv" ]; then
  echo 'export FAKE_SHELLENV=recomputed'
fi
"""

FAKE_CURL = """#!/usr/bin/env bash
echo "curl:$*" >> "$CURL_LOG"
"""


def make_bindir(name, body):
    bindir = tempfile.mkdtemp(prefix="devbox-bin")
    path = os.path.join(bindir, name)
    with open(path, "w") as f:
        f.write(body)
    os.chmod(path, 0o755)
    return bindir


def run_fn(cwd, env_extra=None, devbox=True, curl=False, base_path=None):
    """Source the partial and call check_for_devbox; return (rc, out, logs).

    base_path replaces the inherited PATH after the fake bins (the installer
    fallback test needs it: a real devbox elsewhere on PATH would answer
    `which devbox` and skip the fallback, and its own curl calls would pollute
    the log).
    """
    env = os.environ.copy()
    prepend = []
    logs = {}
    if devbox:
        bindir = make_bindir("devbox", FAKE_DEVBOX)
        prepend.append(bindir)
        log = os.path.join(cwd, "devbox.log")
        env["DEVBOX_LOG"] = log
        logs["devbox"] = log
    if curl:
        bindir = make_bindir("curl", FAKE_CURL)
        prepend.append(bindir)
        log = os.path.join(cwd, "curl.log")
        env["CURL_LOG"] = log
        logs["curl"] = log
    for log in logs.values():
        if os.path.exists(log):
            os.remove(log)  # one log per run: tests share the cwd
    env["PATH"] = ":".join(prepend + [base_path or env["PATH"]])
    if env_extra:
        env.update(env_extra)
    script = (
        f"source '{PARTIAL}'\n"
        "check_for_devbox\n"
        'echo "RC=$?"\n'
        'echo "WD=${DEVBOX_WORKING_DIR-unset}"\n'
        'echo "FAKE=${FAKE_SHELLENV-unset}"\n'
    )
    p = subprocess.run(["bash", "-c", script], cwd=cwd, env=env,
                       capture_output=True, text=True)
    out = p.stdout + p.stderr
    log_contents = {}
    for key, path in logs.items():
        log_contents[key] = open(path).read() if os.path.exists(path) else ""
    return p.returncode, out, log_contents


def main():
    # 1. No devbox.json: nothing happens.
    tmp = tempfile.mkdtemp(prefix="devbox-test")
    rc, out, logs = run_fn(tmp)
    check("no devbox.json is a no-op",
          rc == 0 and out.strip() == "RC=0\nWD=unset\nFAKE=unset"
          and logs["devbox"] == "", f"rc={rc} out={out!r} log={logs['devbox']!r}")

    # 2. devbox.json + empty DEVBOX_WORKING_DIR: enter the shell.
    tmp = tempfile.mkdtemp(prefix="devbox-test")
    with open(os.path.join(tmp, "devbox.json"), "w") as f:
        f.write("{}\n")
    rc, out, logs = run_fn(tmp)
    check("entering announces and leaves",
          "Found devbox.json. Entering devbox shell..." in out
          and "Left the devbox shell." in out, f"out={out!r}")
    check("entering runs devbox shell with DEVBOX_SETUP defaulting to 0",
          "argv:shell" in logs["devbox"] and "setup:0" in logs["devbox"],
          f"log={logs['devbox']!r}")
    check("entering exports DEVBOX_WORKING_DIR to the cwd",
          f"WD={tmp}" in out, f"out={out!r}")

    # 3. DEVBOX_SETUP=1 passes through.
    rc, out, logs = run_fn(tmp, env_extra={"DEVBOX_SETUP": "1"})
    check("DEVBOX_SETUP=1 passes through",
          "setup:1" in logs["devbox"], f"log={logs['devbox']!r}")

    # 4. Already inside a devbox shell for a different path: recompute.
    rc, out, logs = run_fn(tmp, env_extra={"DEVBOX_WORKING_DIR": "/elsewhere"})
    check("different path recomputes the shell env",
          f"Updating devbox shell to ({tmp})..." in out
          and "argv:shellenv --recompute" in logs["devbox"]
          and "FAKE=recomputed" in out and f"WD={tmp}" in out,
          f"out={out!r} log={logs['devbox']!r}")

    # 5. Already inside a devbox shell for this path: no-op.
    rc, out, logs = run_fn(tmp, env_extra={"DEVBOX_WORKING_DIR": tmp})
    check("same path is a no-op",
          out.strip() == f"RC=0\nWD={tmp}\nFAKE=unset" and logs["devbox"] == "",
          f"out={out!r} log={logs['devbox']!r}")

    # 6. devbox missing: the installer fallback fires. PATH is cut to the
    # fake bin + /usr/bin:/bin so a devbox installed under /usr/local/bin (or
    # anywhere else on the inherited PATH) cannot answer `which devbox`.
    tmp = tempfile.mkdtemp(prefix="devbox-test")
    with open(os.path.join(tmp, "devbox.json"), "w") as f:
        f.write("{}\n")
    rc, out, logs = run_fn(tmp, devbox=False, curl=True, base_path="/usr/bin:/bin")
    check("missing devbox falls back to the installer",
          logs["curl"].startswith("curl:")
          and "https://get.jetify.com/devbox" in logs["curl"].splitlines()[0],
          f"log={logs['curl']!r}")

    # 7. Regression guard: exactly one definition, in the partial, and both
    # profiles source it. A copy creeping back into a profile is the drift
    # this extraction exists to prevent.
    defs = []
    for root, _dirs, files in os.walk(os.path.join(REPO, "variants")):
        for name in files:
            if not name.endswith((".sh", ".zsh")):
                continue
            path = os.path.join(root, name)
            with open(path) as f:
                if "check_for_devbox() {" in f.read():
                    defs.append(os.path.relpath(path, REPO))
    check("one definition, in the partial",
          defs == [os.path.relpath(PARTIAL, REPO)], f"defs={defs}")
    for profile in ("variants/shared/profile.sh", "variants/termux/profile.sh"):
        with open(os.path.join(REPO, profile)) as f:
            check(f"{profile} sources the partial",
                  "_devbox.sh" in f.read())

    print(f"\n{'PASS' if failures == 0 else 'FAIL'}: "
          f"{failures} failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())