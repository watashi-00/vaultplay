#!/usr/bin/env python3
"""Integration tests for the sandbox manager. Run on the target machine:
    python3 tests/test_sandbox.py
Uses a throwaway profile and removes it afterwards. Never runs untrusted code.
"""
import os
import tempfile
import subprocess
import sys
import time
from pathlib import Path

SANDBOX = Path(__file__).resolve().parent.parent / "sandbox"
PROFILE = "test-sandbox-manager"


def run(*args, **kw):
    return subprocess.run([sys.executable, str(SANDBOX), *args],
                          capture_output=True, text=True, timeout=60, **kw)


def inside(script, *extra):
    return run("run", "--name", PROFILE, *extra, "--", "/bin/sh", "-c", script)


def check(name, cond, detail=""):
    print(f"{'PASS' if cond else 'FAIL'}  {name}  {detail}")
    return bool(cond)


def main():
    results = []
    run("rm", PROFILE, "--yes")

    r = inside("echo $HOME; echo $SANDBOX_PROFILE; pwd")
    results.append(check("isolated HOME/profile/work",
                         "/home/sandbox" in r.stdout and PROFILE in r.stdout
                         and "/work" in r.stdout, r.stdout.replace("\n", " ")))

    real_home = str(Path.home())
    r = inside("ls /home; ls ~; test ! -e ~/.ssh && echo no-ssh; "
               f"test ! -e {real_home} && echo no-real-home")
    results.append(check("real home and credentials invisible",
                         "no-ssh" in r.stdout and "no-real-home" in r.stdout,
                         r.stdout.replace("\n", " ")))

    r = inside("touch /usr/sandbox-write-test 2>/dev/null && echo writable || echo readonly; "
               "touch /etc/sandbox-write-test 2>/dev/null && echo etc-writable || echo etc-readonly")
    results.append(check("system dirs read-only",
                         "readonly" in r.stdout and "etc-readonly" in r.stdout,
                         r.stdout.replace("\n", " ")))

    r = inside("python3 -c \"import socket; s=socket.socket(); s.settimeout(3); "
               "print(s.connect_ex(('1.1.1.1',53)))\"")
    results.append(check("network off by default",
                         r.stdout.strip() not in ("", "0"), r.stdout.strip()))

    r = inside("echo persisted > /work/marker.txt; echo ok")
    r2 = inside("cat /work/marker.txt")
    results.append(check("profile work persists across runs",
                         "persisted" in r2.stdout, r2.stdout.strip()))

    # cgroup limits: hold a scope open and inspect it from outside
    proc = subprocess.Popen(
        [sys.executable, str(SANDBOX), "run", "--name", PROFILE,
         "--cpu", "50%", "--mem", "256M", "--pids", "64",
         "--", "/bin/sleep", "10"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        unit = ""
        for _ in range(50):
            out = subprocess.run(
                ["systemctl", "--user", "list-units", "--no-legend",
                 f"sandbox-{PROFILE}-*.scope"],
                capture_output=True, text=True).stdout
            if out.strip():
                unit = out.split()[0]
                break
            time.sleep(0.1)
        props = ""
        if unit:
            props = subprocess.run(
                ["systemctl", "--user", "show", unit,
                 "-p", "CPUQuotaPerSecUSec", "-p", "MemoryMax",
                 "-p", "TasksMax", "-p", "ControlGroup"],
                capture_output=True, text=True).stdout
        results.append(check("cgroup scope with CPU/mem/pids limits",
                             "CPUQuotaPerSecUSec=500ms" in props
                             and "MemoryMax=268435456" in props
                             and "TasksMax=64" in props,
                             (unit + " " + props.replace("\n", " ")).strip()))
    finally:
        proc.terminate()
        proc.wait(timeout=10)

    r = run("list")
    results.append(check("list shows profile", PROFILE in r.stdout))

    # --proton: fake Proton build records how it was invoked inside
    with tempfile.TemporaryDirectory() as td:
        fake = Path(td) / "FakeProton"
        fake.mkdir()
        (fake / "proton").write_text(
            "#!/bin/sh\n"
            "echo proton-args:$@\n"
            "echo compat:$STEAM_COMPAT_DATA_PATH prefix:$WINEPREFIX\n"
            "echo home:$HOME; ls /home; ls /dev/input 2>/dev/null; "
            "test -w /proton && echo proton-writable || echo proton-readonly\n"
            "python3 -c \"import socket; s=socket.socket(); s.settimeout(3); "
            "print('net', s.connect_ex(('1.1.1.1',53)))\"\n")
        (fake / "proton").chmod(0o755)
        r = run("run", "--name", PROFILE, "--proton", "--proton-dir", str(fake),
                "--", "/work/game/Game.exe", "-windowed")
        results.append(check(
            "proton wraps exe, prefix in profile, readonly, net off, no real home",
            "proton-args:run /work/game/Game.exe -windowed" in r.stdout
            and "compat:/home/sandbox/proton-compat" in r.stdout
            and "prefix:/home/sandbox/proton-compat/pfx" in r.stdout
            and "proton-readonly" in r.stdout
            and str(Path.home()) not in r.stdout
            and "net 0" not in r.stdout,
            (r.stdout + r.stderr).replace("\n", " ")[:300]))
        r = run("run", "--name", PROFILE, "--proton", "--proton-dir", str(fake),
                "--print-cmd", "--", "/work/game/Game.exe")
        results.append(check(
            "proton print-cmd: cgroup caps, unshare-net, gpu/audio/input devices",
            "CPUQuota=400%" in r.stdout and "MemoryMax=8G" in r.stdout
            and "--unshare-net" in r.stdout and "/dev/dri" in r.stdout
            and "pipewire-0" in r.stdout,
            r.stdout[:300]))

    run("rm", PROFILE, "--yes")
    r = run("list")
    results.append(check("rm removes profile", PROFILE not in r.stdout))

    print(f"\n{sum(results)}/{len(results)} passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
