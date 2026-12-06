#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
bin="${1:-target/release/costa-livre-launcher}"
out="${2:-CostaLivre2-Launcher-Linux-x64.AppImage}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
tool=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
runtime=https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64
curl --fail --silent --show-error --location --retry 3 "$tool" -o "$work/appimagetool"
curl --fail --silent --show-error --location --retry 3 "$runtime" -o "$work/runtime"
printf '%s  %s\n' ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 "$work/appimagetool" 617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46 "$work/runtime" | sha256sum --check --strict
chmod 755 "$work/appimagetool"
app="$work/CostaLivre2.AppDir"
install -Dm755 "$bin" "$app/usr/bin/costa-livre-2-launcher"
install -m755 packaging/AppRun "$app/AppRun"
install -m644 packaging/costalivre2-launcher.desktop "$app/costalivre2-launcher.desktop"
if command -v rsvg-convert >/dev/null; then
  rsvg-convert -w 256 -h 256 assets/coast-badge.svg -o "$app/costalivre2-launcher.png"
else
  inkscape assets/coast-badge.svg --export-width=256 --export-height=256 --export-filename="$app/costalivre2-launcher.png"
fi
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$work/appimagetool" --runtime-file "$work/runtime" "$app" "$out"
