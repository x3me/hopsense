#!/usr/bin/env python3
"""Native integration smoke: a detached updater survives its agent's bootout.

Uses only a disposable launchd label and temporary files, never the real
agent, bundle, plist or identity. Run on macOS in a logged-in GUI session.
"""
import os
from pathlib import Path
import plistlib
import signal
import subprocess
import sys
import tempfile
import time
import uuid


def wait_for(predicate, description):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.05)
    raise RuntimeError("timed out: " + description)


def job(directory):
    child = os.fork()
    if child == 0:
        # Matches Rust CommandExt::process_group(0) in tray/update.rs.
        os.setpgid(0, 0)
        (directory / "child.pid").write_text(str(os.getpid()))
        while True:
            (directory / "heartbeat").write_text(str(time.monotonic_ns()))
            time.sleep(0.05)
    (directory / "agent.pid").write_text(str(os.getpid()))
    while True:
        signal.pause()


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--job":
        job(Path(sys.argv[2]))
        return
    if sys.platform != "darwin":
        raise RuntimeError("this smoke requires macOS")
    label = "io.hopsense.updater-smoke." + uuid.uuid4().hex
    domain = "gui/" + str(os.getuid())
    service = domain + "/" + label
    with tempfile.TemporaryDirectory(prefix="hopsense-launchd-smoke-") as temporary:
        directory = Path(temporary)
        plist = directory / "job.plist"
        plist.write_bytes(plistlib.dumps({
            "Label": label,
            "ProgramArguments": [sys.executable, str(Path(__file__).resolve()), "--job", temporary],
            "RunAtLoad": True,
            "KeepAlive": True,
        }))
        try:
            subprocess.run(["/bin/launchctl", "bootstrap", domain, str(plist)], check=True, timeout=15)
            wait_for(lambda: (directory / "child.pid").is_file() and (directory / "heartbeat").is_file(), "fixture startup")
            child = int((directory / "child.pid").read_text())
            subprocess.run(["/bin/launchctl", "bootout", service], check=True, timeout=15)
            os.kill(child, 0)
            heartbeat = (directory / "heartbeat").read_text()
            wait_for(lambda: (directory / "heartbeat").read_text() != heartbeat, "updater continues after bootout")
            result = subprocess.run(["/bin/launchctl", "print", service], capture_output=True, timeout=15)
            assert result.returncode != 0, "agent job remained loaded"
            print("PASS: detached updater remains active after KeepAlive agent bootout")
        finally:
            subprocess.run(["/bin/launchctl", "bootout", service], capture_output=True, timeout=15)
            if (directory / "child.pid").is_file():
                try:
                    os.kill(int((directory / "child.pid").read_text()), signal.SIGTERM)
                except ProcessLookupError:
                    pass


if __name__ == "__main__":
    main()
