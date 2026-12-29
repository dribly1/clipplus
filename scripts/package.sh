#!/bin/bash
# Makes the release download: dist/ClipPlus-<version>.zip, with license texts, and the FFmpeg source.
# Needs CLIPPLUS_FFMPEG from build-ffmpeg.sh, and $1 = a checkout of the same FFmpeg version.
set -e
FF=$(realpath "$1"); cd "$(dirname "$0")/.."
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# Keep the builder's folder names out of the program.
export RUSTFLAGS="-C target-feature=+crt-static --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}/registry/src=deps --remap-path-prefix=$PWD=clipplus"
export CFLAGS="-ffile-prefix-map=$PWD=clipplus"
export CARGO_TARGET_DIR=$PWD/target/dist
cargo build --release --locked
P=dist/ClipPlus; rm -rf dist; mkdir -p $P/licenses
cp target/dist/x86_64-pc-windows-gnu/release/clipplus.exe $P/
sed 's/$/\r/' README.md > $P/README.txt
sed 's/$/\r/' LICENSE > $P/LICENSE.txt
cp "$FF/COPYING.LGPLv2.1" $P/licenses/FFmpeg-LGPL-2.1.txt
cp "$FF/LICENSE.md" $P/licenses/FFmpeg-LICENSE.txt
cat > $P/licenses/README.txt <<T
Clip+ uses FFmpeg 8.1.4 (https://ffmpeg.org), unmodified, under the GNU LGPL 2.1 or later.
FFmpeg's source is next to this download, on the download branch of
https://github.com/dribly1/clipplus. The build options are in
scripts/build-ffmpeg.sh in the Clip+ source, which you can use to relink Clip+ with a changed FFmpeg.

Rust libraries and fonts keep their own licenses, collected in rust-libraries.txt.
T
# The encoder headers carry their MIT notices in the first comment block.
{ sed '/\*\//q' "$CLIPPLUS_FFMPEG/include/ffnvcodec/nvEncodeAPI.h"; echo; sed '/^#ifndef/,$d' "$CLIPPLUS_FFMPEG/include/AMF/core/Platform.h"; } > $P/licenses/encoder-headers.txt
python3 - "$P/licenses/rust-libraries.txt" <<'PY'
import json, pathlib, subprocess, sys
m = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-gnu"]))
used = {n["id"] for n in m["resolve"]["nodes"]}
seen, none = {}, []
with open(sys.argv[1], "w", encoding="utf-8") as out:
    for p in sorted(m["packages"], key=lambda p: p["name"]):
        if p["id"] not in used or p["name"] == "clipplus":
            continue
        d = pathlib.Path(p["manifest_path"]).parent
        out.write(f'{"=" * 78}\n{p["name"]} {p["version"]}  ({p["license"]})  {p["repository"] or ""}\n')
        names = ("licen", "copying", "notice", "ofl", "ufl", "unlicense")
        files = sorted(f for f in d.rglob("*") if f.is_file() and f.name.lower().startswith(names) and f.suffix.lower() in ("", ".txt", ".md") or (f.is_file() and f.suffix == ".txt" and f.parent.name == "fonts"))
        if not files:
            none.append(p["name"])
            out.write("\nShips no license file. Where Apache-2.0 is offered it is used under that; the text is in this file.\n")
        for f in files:
            t = f.read_text("utf-8", "replace").strip()
            if t in seen:
                out.write(f"\nSame text as {seen[t]}.\n")
            else:
                seen[t] = f'{p["name"]}/{f.name}'
                out.write(f"\n--- {seen[t]}\n{t}\n")
print("no license file shipped by:", none)
PY
(cd dist && python3 -m zipfile -c "ClipPlus-$V.zip" ClipPlus)
git -C "$FF" archive --prefix=ffmpeg-8.1.4/ HEAD | xz -T0 -3 > dist/ffmpeg-8.1.4-source.tar.xz
ls -la dist
