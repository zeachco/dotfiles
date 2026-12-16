#!/usr/bin/env python3
"""The seed_file helper (utils.sh), pinned.

seed_file is the one copy of the "seed a git-ignored machine-local file from
its tracked template, only when absent" rule. Eight inline copies lived in
variants/shared/setup.sh and variants/rpi3/setup.sh (pi models.json, pi
models-store.json, opencode.json, herdr config.toml -- each twice, with
drifted echo messages) until the extraction. Pinned here: the copy happens
with the message, an existing target is never overwritten, the destination's
directory is created (the herdr target lives in a subdirectory a fresh clone
may not have), the message defaults to the target's basename, no raw seed
copy crept back into a variant setup, and the helper is defined exactly once.

Each functional test sources utils.sh in a bash subprocess with HOME pointed
at a temp dir (utils.sh touches the shell rc file at source time), so nothing
real is seeded or modified.
"""
import os
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
UTILS = os.path.join(REPO, "utils.sh")

failures = 0


def check(name, cond, detail=""):
    global failures
    if cond:
        print(f"ok   {name}")
    else:
        failures += 1
        print(f"FAIL {name} {detail}")


def run_seed(src, dst, msg=None, home=None):
    """Source utils.sh and call seed_file; return (rc, stdout)."""
    args = ["bash", "-c", f'source "{UTILS}"; seed_file "$@"', "seed_file"]
    args += [src, dst] + ([msg] if msg is not None else [])
    env = dict(os.environ)
    if home:
        env["HOME"] = home
    proc = subprocess.run(args, capture_output=True, text=True, env=env)
    return proc.returncode, proc.stdout


def make_tree(files):
    """Create a temp dir with the given relpath->content files; return root."""
    root = tempfile.mkdtemp(prefix="seed-file")
    for rel, content in files.items():
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(content)
    return root


def main():
    home = tempfile.mkdtemp(prefix="seed-file-home")

    # 1. Absent target: the seed is copied and the message is printed.
    root = make_tree({"pkg/agent/models.seed.json": '{"providers": {}}\n'})
    src = os.path.join(root, "pkg/agent/models.seed.json")
    dst = os.path.join(root, "pkg/agent/models.json")
    rc, out = run_seed(src, dst, "pi models.json (run 'llamacpp-sync' to fill it in)", home)
    copied = os.path.exists(dst) and open(dst).read() == '{"providers": {}}\n'
    check("absent target: seed copied", rc == 0 and copied, f"rc={rc} out={out!r}")
    check("absent target: message printed",
          "seeded" in out and "pi models.json (run 'llamacpp-sync' to fill it in)" in out,
          f"out={out!r}")

    # 2. Existing target: never overwritten, nothing printed.
    with open(dst, "w") as f:
        f.write("MACHINE STATE\n")
    rc, out = run_seed(src, dst, "pi models.json", home)
    check("existing target: content preserved",
          rc == 0 and open(dst).read() == "MACHINE STATE\n", f"rc={rc}")
    check("existing target: no message", "seeded" not in out, f"out={out!r}")

    # 3. Missing destination directory is created (the herdr shape: the seed
    #    sits at the package root, the live file deeper down).
    root = make_tree({"herdr/config.seed.toml": "[keys]\n"})
    src = os.path.join(root, "herdr/config.seed.toml")
    dst = os.path.join(root, "herdr/.config/herdr/config.toml")
    rc, out = run_seed(src, dst, "herdr config.toml", home)
    check("missing destination directory created",
          rc == 0 and os.path.isfile(dst), f"rc={rc} out={out!r}")

    # 4. No message argument: the target's basename is the default.
    root = make_tree({"pkg/opencode.seed.json": "{}\n"})
    src = os.path.join(root, "pkg/opencode.seed.json")
    dst = os.path.join(root, "pkg/opencode.json")
    rc, out = run_seed(src, dst, None, home)
    check("message defaults to the basename",
          rc == 0 and "seeded" in out and "opencode.json" in out, f"rc={rc} out={out!r}")

    # 5. Regression guard: no variant setup copies a seed file raw again.
    offenders = []
    for name in sorted(os.listdir(os.path.join(REPO, "variants"))):
        path = os.path.join(REPO, "variants", name, "setup.sh")
        if not os.path.isfile(path):
            continue
        with open(path) as f:
            for lineno, line in enumerate(f, 1):
                if ".seed." in line and line.lstrip().startswith("cp "):
                    offenders.append(f"{name}/setup.sh:{lineno}")
    check("no raw seed copies in variants/", offenders == [], f"offenders={offenders}")

    # 6. The helper is defined exactly once, in utils.sh.
    defs = []
    for dirpath, dirnames, filenames in os.walk(REPO):
        dirnames[:] = [d for d in dirnames if d != ".git"]
        for name in filenames:
            if not name.endswith(".sh"):
                continue
            path = os.path.join(dirpath, name)
            try:
                with open(path, encoding="utf-8", errors="ignore") as f:
                    text = f.read()
            except OSError:
                continue
            if "function seed_file" in text or "\nseed_file() {" in text:
                defs.append(os.path.relpath(path, REPO))
    check("one definition, in utils.sh", defs == ["utils.sh"], f"defs={defs}")

    print(f"\n{'PASS' if failures == 0 else 'FAIL'}: {failures} failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())