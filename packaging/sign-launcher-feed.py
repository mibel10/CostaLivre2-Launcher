"""Sign one launcher release asset locally with an offline Ed25519 private key."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

FEEDS = {
    "CostaLivre2-Launcher-Linux-x64.AppImage": "launcher-linux-x64.json",
    "CostaLivre2-Launcher-Setup-x64.exe": "launcher-windows-x64.json",
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("version", help="Exact numeric version, e.g. 0.2.1 (tag v0.2.1)")
    parser.add_argument("package", type=Path)
    parser.add_argument("key", type=Path, help="Offline OpenSSL Ed25519 private PEM")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}", args.version):
        parser.error("use uma versão numérica X.Y.Z")
    feed = FEEDS.get(args.package.name)
    if not feed:
        parser.error("nome do arquivo não reconhecido")
    size = args.package.stat().st_size
    if not 4096 <= size <= 128 * 1024 * 1024:
        parser.error("tamanho inválido")
    sha = hashlib.sha256()
    with args.package.open("rb") as asset:
        for block in iter(lambda: asset.read(1024 * 1024), b""):
            sha.update(block)
    data = json.dumps(dict(version=args.version, file=args.package.name, size=size, sha256=sha.hexdigest()),
                      separators=(",", ":")).encode()
    args.output.mkdir(parents=True, exist_ok=True)
    manifest = args.output / feed
    manifest.write_bytes(data)
    signature = subprocess.check_output(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey",
                                         str(args.key), "-in", str(manifest)])
    if len(signature) != 64:
        parser.error("esperava uma assinatura Ed25519 de 64 bytes")
    (args.output / f"{feed}.sig").write_text(signature.hex() + "\n", encoding="utf-8")
    print(f"Publique {args.package.name}, {feed} e {feed}.sig juntos na release v{args.version}.")


if __name__ == "__main__":
    main()
