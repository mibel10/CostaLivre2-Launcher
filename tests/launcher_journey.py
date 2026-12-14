"""Drive the Rust desktop test executable through four fresh processes.

Python 3.10+, Cargo and the native launcher build dependencies only. Default:
small generated, non-executable ZIPs. --packages accepts two already downloaded,
pinned, public Windows game archives. Neither mode starts a game or a runtime.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from zipfile import ZIP_STORED, ZipFile

PINNED = [
    ("v0.3.6", 871535101, "2026-12-12T19:47:04Z", 106227261,
     "12f1ea76adb949b0423ae7f75af461f6896c49ec280fb21303aa314a69de43ec"),
    ("build-2026-12-13", 876311582, "2026-12-13T20:40:10Z", 111577591,
     "cb6ab5ae2faee75df983959dc2dd6bb0be2a97611b3eb42dddeba874a77098e7"),
]
BLOCK = 640 * 1024
TEST = "desktop_journey_tests::desktop_journey"


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def packages(directory, published):
    """Trust source pins, not a digest generated alongside a supplied ZIP."""
    items, paths = [], []
    for i, (tag, asset, published_at, size, digest) in enumerate(PINNED):
        if published:
            archive = published / (tag + "-CostaLivre2Windows.zip")
            if archive.stat().st_size != size or sha256(archive) != digest:
                raise ValueError("The release archive does not match its pinned SHA-256: " + tag)
        else:
            tag, asset = "test-{}".format(i + 1), i + 1
            archive = directory / (tag + ".zip")
            with ZipFile(archive, "x", ZIP_STORED) as z:
                z.writestr("CostaLivre2.exe", b"not an executable")
                z.writestr("UnityPlayer.dll", b"fixture")
                z.writestr("CostaLivre2_Data/globalgamemanagers", tag.encode())
                z.writestr("CostaLivre2_Data/fixture.assets", bytes([42 + i]) * 2**21)
            size, digest = archive.stat().st_size, sha256(archive)
        paths.append(archive)
        items.append(dict(tag=tag, id=asset, size=size, sha256=digest, published=published_at))
        print("PIN" if published else "SYNTHETIC", tag, size, digest, flush=True)
    return paths, items


class Replay(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        match = re.fullmatch(r"/([01])\.zip", self.path)
        if not match:
            self.send_error(404)
            return
        index = int(match[1])
        path = self.server.paths[index]
        total = path.stat().st_size
        validator = '"pinned-{}"'.format(index)
        requested = self.headers.get("Range")
        start, stop, kind = 0, total, "initial"
        if requested:
            interval = re.fullmatch(r"bytes=(\d+)-(\d*)", requested)
            if not interval:
                self.send_error(416)
                return
            start = int(interval[1])
            if interval[2]:
                kind = "estimate"
                stop = int(interval[2]) + 1
            elif self.headers.get("If-Range") == validator:
                kind = "resume"
            else:
                self.send_error(412, "Missing or stale resume validator")
                return
            if not 0 <= start < stop <= total:
                self.send_error(416)
                return
        status = 206 if requested else 200
        self.server.requests.append((index, kind, start))
        print("HTTP", status, index, kind, start, stop - 1, flush=True)
        self.send_response(status)
        self.send_header("Content-Length", str(stop - start))
        self.send_header("ETag", validator)
        self.send_header("Accept-Ranges", "bytes")
        if requested:
            self.send_header("Content-Range", f"bytes {start}-{stop-1}/{total}")
        self.send_header("Connection", "close")
        self.end_headers()
        self.connection.settimeout(45)
        with path.open("rb") as file:
            file.seek(start)
            if kind == "initial":
                # Keep the connection open until the UI actually pauses it.
                self.wfile.write(file.read(BLOCK))
                self.wfile.flush()
                try:
                    self.connection.recv(1)
                except (ConnectionResetError, BrokenPipeError):
                    pass
            elif kind == "estimate":
                self.wfile.write(file.read(stop - start))
            else:
                shutil.copyfileobj(file, self.wfile, 128 * 1024)


def binary():
    build = subprocess.run(
        ["cargo", "test", "--bin", "costa-livre-launcher", "--locked",
         "--no-run", "--message-format=json"],
        cwd=Path(__file__).resolve().parents[1], text=True, stdout=subprocess.PIPE)
    output = [json.loads(line) for line in build.stdout.splitlines()]
    for event in output:
        if event.get("message", {}).get("level") == "error":
            print(event["message"]["rendered"])
    build.check_returncode()
    return Path(next(item["executable"] for item in output
                     if item.get("executable") and item["profile"]["test"]))


def run(exe, directory, published, captures):
    paths, assets = packages(directory, published)
    for name in ("bin", "data", "home", "temp"):
        (directory / name).mkdir()
    if captures:
        captures.mkdir(parents=True, exist_ok=False)
    data = directory / "data"
    library = data / ("CostaLivre2Launcher" if os.name == "nt" else "costa-livre-2-launcher")
    child_env = {
        "CL2_TEST_JOURNEY": str(directory), "HOME": str(directory / "home"),
        "XDG_DATA_HOME": str(data), "LOCALAPPDATA": str(data),
        "APPDATA": str(directory / "home"), "USERPROFILE": str(directory / "home"),
        "TMPDIR": str(directory / "temp"), "TMP": str(directory / "temp"),
        "TEMP": str(directory / "temp"), "LANG": "C.UTF-8",
        "RUST_MIN_STACK": str(8 * 1024 * 1024), "PATH": str(directory / "bin"),
    }
    if os.name == "nt":
        child_env["SystemRoot"] = os.environ["SystemRoot"]
    if captures:
        child_env["CL2_UI_PREVIEW_DIR"] = str(captures)
    with ThreadingHTTPServer(("127.0.0.1", 0), Replay) as server:
        server.paths, server.requests = paths, []
        errors = []
        server.handle_error = lambda _request, address: errors.append(address)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        partials = []
        try:
            for phase in range(1, 5):
                plan = dict(port=server.server_port, phase=phase, assets=assets)
                (directory / "replay.json").write_text(json.dumps(plan), encoding="utf-8")
                subprocess.run([exe, "--ignored", "--exact", TEST, "--nocapture"],
                               env=child_env, cwd=directory, timeout=420, check=True)
                if phase <= 2:
                    prefix = library / "downloads" / "package.partial"
                    size = prefix.stat().st_size
                    if not 0 < size <= BLOCK:
                        raise AssertionError("Pause did not preserve a partial download")
                    with paths[phase - 1].open("rb") as original:
                        if prefix.read_bytes() != original.read(size):
                            raise AssertionError("The stored prefix differs from the ZIP")
                    partials.append(size)
                    print("PAUSE", phase, "correct bytes on disk", size, flush=True)
                elif phase == 3:
                    if sha256(library / "downloads" / "package.partial") != assets[1]["sha256"]:
                        raise AssertionError("Update cache does not equal the trusted archive")
        finally:
            server.shutdown()
            thread.join()
        expected = [(0, "initial", 0), (0, "resume", partials[0]),
                    (1, "initial", 0), (1, "resume", partials[1])]
        actual = [r for r in server.requests if r[1] != "estimate"]
        if actual != expected or errors:
            raise AssertionError((actual, expected, errors))
        print("PASS: beta opt-in, install, pause/resume twice with matching Range + If-Range, "
              "auto-update, rollback across four launcher processes; no game frame asserted.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--packages", type=Path, help="directory with both pinned ZIPs, never executed")
    parser.add_argument("--captures", type=Path, help="new directory for rendered Slint PPMs")
    parser.add_argument("--test-binary", type=Path, help="already built cargo test binary")
    args = parser.parse_args()
    exe = args.test_binary or binary()
    with tempfile.TemporaryDirectory(prefix="cl2-journey-") as root:
        directory = Path(root).resolve()
        reserve = (1024 if args.packages else 160) * 1024 * 1024
        if shutil.disk_usage(directory).free < reserve:
            raise OSError("Not enough space in the temporary test volume")
        run(exe.resolve(), directory, args.packages, args.captures.resolve() if args.captures else None)


if __name__ == "__main__":
    main()
