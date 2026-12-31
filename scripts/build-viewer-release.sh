#!/usr/bin/env bash
# Build a Tier-1 desensitized Windows bom-viewer.exe using --profile viewer-release.
set -euo pipefail

SRC_DIR="${1:?usage: build-viewer-release.sh <src_dir> <out_exe> <commit_sha> [toolchain_dir]}"
OUT_EXE="${2:?usage: build-viewer-release.sh <src_dir> <out_exe> <commit_sha> [toolchain_dir]}"
COMMIT_SHA="${3:?usage: build-viewer-release.sh <src_dir> <out_exe> <commit_sha> [toolchain_dir]}"
TOOLCHAIN_DIR="${4:-/data/disk2/sop-bom-ui-7e9e15ae/toolchain}"
RUST_TOOLCHAIN="${RUST_TOOLCHAIN:-1.100.1}"

realpath_py() {
  python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"
}

SRC_DIR="$(realpath_py "$SRC_DIR")"
OUT_EXE="$(realpath_py "$OUT_EXE")"
TOOLCHAIN_DIR="$(realpath_py "$TOOLCHAIN_DIR")"
HOME_REAL="$(realpath_py "$HOME")"
CARGO_HOME_REAL="$(realpath_py "${CARGO_HOME:-$HOME/.cargo}")"
CARGO_TARGET_DIR="$(realpath_py "${CARGO_TARGET_DIR:-$SRC_DIR/target-win}")"

export PATH="$TOOLCHAIN_DIR/usr/bin:$PATH"
export BOM_VIEWER_SOURCE_COMMIT="$COMMIT_SHA"
export CARGO_TARGET_DIR
export CC_x86_64_pc_windows_gnu="$TOOLCHAIN_DIR/usr/bin/x86_64-w64-mingw32-gcc-posix"
export CXX_x86_64_pc_windows_gnu="$TOOLCHAIN_DIR/usr/bin/x86_64-w64-mingw32-g++-posix"
export AR_x86_64_pc_windows_gnu="$TOOLCHAIN_DIR/usr/bin/x86_64-w64-mingw32-ar"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$TOOLCHAIN_DIR/usr/bin/x86_64-w64-mingw32-gcc-posix"
export CFLAGS_x86_64_pc_windows_gnu="-D_WIN32_WINNT=0x0A00 -DWINVER=0x0A00 -DERROR_COMMITMENT_MINIMUM=635"

CARGO_ENCODED_RUSTFLAGS="$(python3 "$SRC_DIR/scripts/viewer-desensitize-flags.py" \
  --src-dir "$SRC_DIR" \
  --cargo-home "$CARGO_HOME_REAL" \
  --home "$HOME_REAL" \
  --target-dir "$CARGO_TARGET_DIR" \
  --encoded)"
export CARGO_ENCODED_RUSTFLAGS

cd "$SRC_DIR"
cargo "+$RUST_TOOLCHAIN" build --locked \
  --target x86_64-pc-windows-gnu \
  --profile viewer-release \
  -p bom-viewer --bin bom-viewer

RAW_EXE="$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/viewer-release/bom-viewer.exe"
mkdir -p "$(dirname "$OUT_EXE")"
cp -f "$RAW_EXE" "$OUT_EXE"
"$TOOLCHAIN_DIR/usr/bin/x86_64-w64-mingw32-strip" --strip-all "$OUT_EXE"

python3 - "$OUT_EXE" "$SRC_DIR" "$HOME_REAL" "$CARGO_TARGET_DIR" <<'PY'
import re, sys
exe, src_dir, home_dir, target_dir = sys.argv[1:5]
data = open(exe, "rb").read()
checks = {
    "src_dir": re.escape(src_dir).encode(),
    "target_dir": re.escape(target_dir).encode(),
    "home_dir": re.escape(home_dir).encode(),
    "bom_viewer_src": rb"apps[/\\]bom-viewer[/\\]src[/\\]",
    "sop_studio": rb"sop[-_]studio",
    "sop_ingest": rb"sop[-_]ingest",
    "crates_rs": rb"(?<![`(:])crates[/\\](?!cadmpeg-codec-)[a-zA-Z0-9_-]+[/\\]src[/\\][^\x00\r\n\"'\s]{1,60}\.rs",
    "obf_app_id": b"BomDesktop",
    "obf_viewbooks": b"viewbooks",
    "obf_sap_label": "SAP新物料编码".encode("utf-8"),
    "plugins_jit": rb"wasmtime|cranelift|craft_plugin_wasm",
}
failed = []
for name, pat in checks.items():
    hits = re.findall(pat, data, re.I if name in ("sop_studio", "sop_ingest", "plugins_jit") else 0)
    print(f"AUDIT {name}: {len(hits)}")
    if hits:
        failed.append((name, len(hits), hits[:3]))
if failed:
    print("DESENSITIZE_AUDIT_FAILED:", failed, file=sys.stderr)
    sys.exit(1)
print("DESENSITIZE_AUDIT_OK")
PY
sha256sum "$OUT_EXE"
