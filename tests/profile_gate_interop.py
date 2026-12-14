"""Opt-in integration test against an ALREADY BUILT player (no build/install).

Pass --bridge-root for that player's LauncherRoot()/social parent and an exact
command after --, e.g. wine /absolute/path/CostaLivre2.exe. Set WINEPREFIX in
the environment to a dedicated TEST prefix; it must already be initialized.
The helper is the same player build and runtime/prefix as the game; no global
port is used. No account/saves are read by its --cl2-profile-lease-v2 bootstrap.
"""
import argparse
from contextlib import contextmanager
import os
import stat
import threading
import pathlib
import subprocess
import time
import uuid

@contextmanager
def attempt(command, folder, expected):
    """Keep the first helper and its 4 s request lease alive during contention."""
    nonce = uuid.uuid4().hex
    request, response, temporary, alive = (
        folder / f"lease-{nonce}.{suffix}" for suffix in ("req", "result", "tmp", "alive")
    )
    for path in (response, temporary, alive):
        if os.path.lexists(path):
            raise AssertionError("Nonce collision; existing files preserved")
    stop = threading.Event()
    errors = []
    child = None
    handle = request.open("xb")

    def heartbeat():
        while not stop.wait(0.25):
            try:
                # Update only our open inode. Never follow a replacement link.
                os.utime(handle.fileno(), None)
            except (ValueError, OSError) as exc:
                errors.append(exc)
                return

    def verify():
        if errors:
            raise RuntimeError("Request heartbeat failed") from errors[0]
        proof = (nonce + ":" + expected).encode("ascii")
        meta = response.lstat()
        if not stat.S_ISREG(meta.st_mode) or meta.st_size != len(proof) or response.read_bytes() != proof:
            raise AssertionError("Unexpected gate ownership")
        if expected == "held":
            current = alive.lstat()
            if not stat.S_ISREG(current.st_mode) or current.st_size != 1 or not -2 <= time.time() - current.st_mtime <= 4:
                raise AssertionError("Profile helper stopped acknowledging this lease")
        elif os.path.lexists(alive):
            raise AssertionError("Busy helper must not publish a holder heartbeat")

    pulse = threading.Thread(target=heartbeat, daemon=True)
    pulse.start()
    try:
        child = subprocess.Popen(command + ["-batchmode", "-nographics", "-logFile", "-",
                                          "--cl2-profile-lease-v2", nonce],
                                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL)
        deadline = time.monotonic() + 30
        while not os.path.lexists(response):
            if errors:
                raise RuntimeError("Request heartbeat failed") from errors[0]
            if time.monotonic() >= deadline:
                raise AssertionError("No nonce proof from the player; old build/wrong bridge/runtime failure")
            time.sleep(0.025)
        verify()
        yield
        verify()
    finally:
        stop.set()
        pulse.join()
        handle.close()
        request.unlink(missing_ok=True)
        try:
            if child is not None:
                # Exit code/PID of wine/umu is not the ownership proof.
                try:
                    child.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)
                    raise
            deadline = time.monotonic() + 5
            while os.path.lexists(alive):
                if time.monotonic() >= deadline:
                    raise AssertionError("Helper did not release its profile lease")
                time.sleep(0.025)
        finally:
            response.unlink(missing_ok=True)
            temporary.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bridge-root", required=True, type=pathlib.Path)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    assert command, "Supply the already built player command after --"
    assert args.bridge_root.is_absolute() and args.bridge_root.is_dir(), "Use an existing dedicated test profile"
    folder = args.bridge_root / "social"
    folder.mkdir(exist_ok=True)
    assert not folder.is_symlink(), "Refuse redirected IPC"
    # The first context must outlive both the second launch and its proof.
    # A separate fresh holder then demonstrates release, not just contention.
    with attempt(command, folder, "held"):
        with attempt(command, folder, "busy"):
            pass
    with attempt(command, folder, "held"):
        pass
    print("PASS: profile lock held -> busy -> held; first helper stayed alive")


if __name__ == "__main__":
    main()
