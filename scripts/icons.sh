#!/usr/bin/env bash
# Rebuild every icon file from assets/icon.svg. Sizes up to 32 px, which the
# tray and window use, come from the simpler assets/icon-small.svg.
# Needs ImageMagick with librsvg, and Python 3.
set -euo pipefail
cd "$(dirname "$0")/.."
out=src-tauri/icons
png() { # size file
  local src=assets/icon.svg
  if (($1 <= 32)); then src=assets/icon-small.svg; fi
  magick -background none "$src" -resize "$1x$1" -strip \
    -define png:exclude-chunks=date,time "PNG32:$2"
}
png 32 "$out/32x32.png"
png 64 "$out/64x64.png"
png 128 "$out/128x128.png"
png 256 "$out/128x128@2x.png"
png 512 "$out/icon.png"
png 128 public/icon.png
png 50 "$out/StoreLogo.png"
for s in 30 44 71 89 107 142 150 284 310; do
  png "$s" "$out/Square${s}x${s}Logo.png"
done

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for s in 16 24 32 48 64 128 256 512; do png "$s" "$tmp/$s.png"; done
python3 - "$tmp" "$out" <<'PY'
import struct, sys
tmp, out = sys.argv[1:]
read = lambda s: open(f"{tmp}/{s}.png", "rb").read()

sizes = [16, 24, 32, 48, 64, 256]
head, body = struct.pack("<3H", 0, 1, len(sizes)), b""
for s in sizes:
    d = read(s)
    head += struct.pack("<4B2H2I", s % 256, s % 256, 0, 0, 1, 32, len(d), 6 + 16 * len(sizes) + len(body))
    body += d
open(f"{out}/icon.ico", "wb").write(head + body)

parts = b""
for kind, s in ((b"ic07", 128), (b"ic08", 256), (b"ic09", 512)):
    d = read(s)
    parts += kind + struct.pack(">I", len(d) + 8) + d
open(f"{out}/icon.icns", "wb").write(b"icns" + struct.pack(">I", len(parts) + 8) + parts)
PY
