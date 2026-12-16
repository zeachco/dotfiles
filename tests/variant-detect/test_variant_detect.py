#!/usr/bin/env python3
"""OS detection: one shared `dotfiles_variant`, pinned.

`dotfiles_variant` (utils.sh) is the one place that maps this machine to a
variant. setup.sh, herdr_fan_out and bin/dotfiles-job all call it; the test
suite below pins the contract so a second copy of the rules cannot creep
back into setup.sh:

1. The termux override wins (env vars, no fake uname needed).
2. A fake `uname` reporting Darwin resolves to osx.
3. On the real host the result is always a known variant or empty (a Linux
   with no OS-specific profile).
4. setup.sh no longer carries its own detection: it calls dotfiles_variant
   and contains none of the distro markers.
"""
import os
import stat
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
UTILS = os.path.join(REPO, "utils.sh")
SETUP = os.path.join(REPO, "setup.sh")

KNOWN_VARIANTS = {"", "osx", "nixos", "archlinux", "rpi3", "termux"}

failures = 0


def check(name, cond, detail=""):
    global failures
    if cond:
        print(f"ok   {name}")
    else:
        failures += 1
        print(f"FAIL {name} {detail}")


def variant(env_extra=None, fake_uname=None):
    """Run dotfiles_variant in a bash subshell; returns its stdout."""
    env = dict(os.environ)
    env.pop("TERMUX_VERSION", None)
    env.pop("PREFIX", None)
    if env_extra:
        env.update(env_extra)
    if fake_uname:
        bin_dir = tempfile.mkdtemp(prefix="variant-detect-bin")
        uname = os.path.join(bin_dir, "uname")
        with open(uname, "w") as f:
            f.write("#!/bin/sh\necho %s\n" % fake_uname)
        os.chmod(uname, stat.S_IRWXU)
        env["PATH"] = bin_dir + os.pathsep + env["PATH"]
    proc = subprocess.run(
        ["bash", "-c", f'. "{UTILS}" && dotfiles_variant'],
        capture_output=True, text=True, env=env, stdin=subprocess.DEVNULL,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"dotfiles_variant failed: {proc.stderr}")
    return proc.stdout.strip()


# 1. Termux override: the env vars win over whatever uname reports.
check("termux override", variant(env_extra={"TERMUX_VERSION": "0.118"}) == "termux")

# 2. Darwin resolves to osx (fake uname; no /etc files consulted).
check("darwin -> osx", variant(fake_uname="Darwin") == "osx")

# 3. On this host the result is always a known variant (empty on a Linux with
#    no OS-specific profile, e.g. Ubuntu in CI).
host = variant()
check("host variant is known", host in KNOWN_VARIANTS, f"got {host!r}")

# 4. setup.sh delegates: it calls dotfiles_variant and carries no copy of the
#    detection rules (the distro markers and the termux env vars).
setup_src = open(SETUP, encoding="utf-8").read()
check("setup.sh calls dotfiles_variant", "dotfiles_variant" in setup_src)
for marker in ("/etc/arch-release", "/etc/NixOS", "com.termux", "device-tree/model"):
    check(f"setup.sh has no {marker}", marker not in setup_src)

# 5. The rpi3 marker lives in exactly one place: utils.sh.
utils_src = open(UTILS, encoding="utf-8").read()
check("utils.sh has the rpi3 marker", utils_src.count("raspberry pi 3") == 1)

# 6. install_profile keeps its variables local. setup.sh stores the detected
#    variant in a global named `variant`; when install_profile wrote the same
#    global, `install_profile shared` changed it and the OS profile was never
#    installed (shared ran twice). Run under bash and zsh: setup runs in $SHELL.
PROBE = r"""
. "$1"
DOT_DIR="$2"
variant=osx
install_profile shared >/dev/null
install_profile "$variant" >/dev/null
echo "variant=$variant installed=${INSTALLED_PROFILES[*]}"
"""
for shell in ("bash", "zsh"):
    with tempfile.TemporaryDirectory() as tmp:
        for name in ("shared", "osx"):
            vdir = os.path.join(tmp, "dot", "variants", name)
            os.makedirs(vdir)
            for fname in ("setup.sh", "profile.sh"):
                with open(os.path.join(vdir, fname), "w") as fh:
                    fh.write("true\n")
        home = os.path.join(tmp, "home")
        os.makedirs(home)
        out = subprocess.run(
            [shell, "-c", PROBE, shell, UTILS, os.path.join(tmp, "dot")],
            capture_output=True, text=True,
            env=dict(os.environ, HOME=home, SHELL=shell),
        ).stdout.strip().splitlines()
        last = out[-1] if out else ""
        check(f"install_profile keeps the caller's variant ({shell})",
              last == "variant=osx installed=shared osx", f"got {last!r}")
        check(f"install_profile writes the osx profile ({shell})",
              os.path.isfile(os.path.join(home, ".dotfiles_osx")))

if failures:
    print(f"variant-detect: {failures} failure(s)")
    sys.exit(1)
print("variant-detect: green")