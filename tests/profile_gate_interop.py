"""Opt-in integration test against an ALREADY BUILT player (no build/install).

Pass --bridge-root for that player's LauncherRoot()/social parent and an exact
command after --, e.g. wine /absolute/path/CostaLivre2.exe. Set WINEPREFIX in
the environment to a dedicated TEST prefix; it must already be initialized.
The helper is the same player build and runtime/prefix as the game; no global
port is used. No account/saves are read by its --cl2-profile-lease-v2 bootstrap.
"""
import argparse
import pathlib
import subprocess
import time
import uuid

def attempt(command, folder, expected, hold=False):
    nonce = uuid.uuid4().hex
    request = folder / ("lease-" + nonce + ".req")
    response = folder / ("lease-" + nonce + ".result")
    temporary = folder / ("lease-" + nonce + ".tmp")
    child = None
    owns_request = False
    try:
        assert not response.exists() and not temporary.exists(), "Nonce collision; existing files preserved"
        with request.open("xb"):
            pass
        owns_request = True
        child = subprocess.Popen(command + ["-batchmode", "-nographics", "-logFile", "-",
                                          "--cl2-profile-lease-v2", nonce],
                                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL)
        deadline = time.monotonic() + 30
        while not response.exists():
            if time.monotonic() >= deadline:
                raise AssertionError("No nonce proof from the player; old build/wrong bridge/runtime failure")
            time.sleep(0.025)
        with response.open("rb") as proof:
            assert proof.read(65) == (nonce + ":" + expected).encode("ascii"), "Unexpected gate ownership"
        if hold:
            owns_request = False  # ownership of nonce files transfers to caller
            return nonce, request, response, child
        request.unlink()
        child.wait(timeout=30)
        # Exit code/PID of wine/umu is intentionally NOT the ownership proof.
    finally:
        if owns_request:
            request.unlink(missing_ok=True)
        if child is not None and child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=5)
        if owns_request:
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
    # Reverse directions exercise the same kernel namespace with two different
    # runtimes; neither a mock nor the lifetime of the wrapper substitutes it.
    first = attempt(command, folder, "held", hold=True)
    try:
        attempt(command, folder, "busy")
    finally:
        first[1].unlink(missing_ok=True)
        first[3].wait(timeout=30)
        first[2].unlink(missing_ok=True)
    attempt(command, folder, "held")
    print("PASS: same Wine/Proton player lock rejects a second profile lease")


if __name__ == "__main__":
    main()
