"""Sign the official Linux update with the existing launcher manifest format."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib

NAME = "CostaLivre2-Launcher-Linux-x64"
LIMIT = 128 * 1024 * 1024
SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")
VERSION = re.compile(r"(0|[1-9][0-9]{0,8})(\.(0|[1-9][0-9]{0,8})){2}")


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def openssl(*args):
    # Never log stderr or pass the key through argv.
    result = subprocess.run(["openssl", *map(str, args)], check=False,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    require(result.returncode == 0, "OpenSSL recusou a operação de assinatura/verificação.")
    return result.stdout


def main():
    source = Path(os.environ["CL2_SIGN_INPUT"])
    version = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    require(VERSION.fullmatch(version) and tuple(map(int, version.split("."))) > (0, 5, 1),
            "Versão de Cargo.toml inválida ou anterior à migração.")
    pub_hex = os.environ["CL2_LAUNCHER_UPDATE_PUBLIC_KEY"]
    require(re.fullmatch("[0-9a-f]{64}", pub_hex), "A variável da chave pública é inválida.")
    binary = source / NAME
    require(binary.is_file() and not binary.is_symlink()
            and 4096 <= binary.stat().st_size <= LIMIT, "Executável Linux inválido.")
    payload = binary.read_bytes()
    require(payload[:6] == b"\x7fELF\x02\x01" and int.from_bytes(payload[18:20], "little") == 62,
            "O artefato não é um ELF Linux x64.")
    require(pub_hex.encode() in payload, "O binário não foi compilado com a chave pública configurada.")
    manifest = {
        "schema": "costalivre2-launcher-update-v1",
        "release": "v" + version,
        "filename": NAME,
        "target": "linux-x86_64",
        "bytes": len(payload),
        "sha256": hashlib.sha256(payload).hexdigest(),
    }
    with tempfile.TemporaryDirectory(prefix="cl2-sign-", dir=os.environ.get("RUNNER_TEMP")) as tmp:
        folder = Path(tmp)
        key = folder / "private.pem"
        public = folder / "public.pem"
        data = folder / "manifest.json"
        sig = folder / "manifest.bin"
        secret = os.environ.pop("CL2_LAUNCHER_SIGNING_PEM", "")
        require(secret.startswith("-----BEGIN PRIVATE KEY-----"), "Segredo de assinatura ausente ou inválido.")
        fd = os.open(key, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, "w", encoding="ascii") as f:
            f.write(secret.rstrip() + "\n")
        del secret
        expected = SPKI_PREFIX + bytes.fromhex(pub_hex)
        require(openssl("pkey", "-in", key, "-pubout", "-outform", "DER") == expected,
                "A chave privada não corresponde à chave do launcher.")
        public.write_bytes(openssl("pkey", "-in", key, "-pubout"))
        raw = (json.dumps(manifest, sort_keys=True, separators=(",", ":")) + "\n").encode()
        data.write_bytes(raw)
        signature = openssl("pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", data)
        require(len(signature) == 64, "Tamanho de assinatura incompatível.")
        sig.write_bytes(signature)
        openssl("pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", public,
                "-in", data, "-sigfile", sig)
        with (source / (NAME + ".manifest.json")).open("xb") as f:
            f.write(raw)
        with (source / (NAME + ".manifest.sig")).open("x", encoding="ascii") as f:
            f.write(signature.hex() + "\n")
    print("Manifesto e assinatura verificados para", manifest["release"], manifest["target"])


if __name__ == "__main__":
    main()
