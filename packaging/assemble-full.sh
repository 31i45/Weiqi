#!/usr/bin/env bash
# Assemble a `weiqi-full-cpu` package around an official KataGo release.
#
# Verifies the KataGo release zip and model with SHA-256, trims everything but
# the engine binary, copies the Rust `weiqi` and `weiqi-gui` binaries, the model
# and the default config, adds LICENSES/ and generates engines/manifest.json
# plus README.md.
# No CUDA / cuDNN runtime is bundled. Nothing is downloaded silently: pass
# either --katago-zip or --katago-url and either --model or --model-url.
#
# Example:
#   ./packaging/assemble-full.sh \
#     --katago-url https://github.com/lightvector/KataGo/releases/download/v1.15.3/katago-v1.15.3-eigen-linux-x64.zip \
#     --katago-sha256 <hex> --model-url https://.../model.bin.gz --model-sha256 <hex> \
#     --output dist/weiqi-full-cpu
set -euo pipefail

KATAGO_ZIP=""
KATAGO_URL=""
KATAGO_SHA256=""
MODEL=""
MODEL_URL=""
MODEL_SHA256=""
OUTPUT=""
CONFIG=""
WEIQI_BINARY=""
GUI_BINARY=""
SOURCE="https://github.com/lightvector/KataGo/releases"
SKIP_WEIQI=0

usage() {
    sed -n '2,20p' "$0"
    exit 1
}

while [ $# -gt 0 ]; do
    case "$1" in
        --katago-zip) KATAGO_ZIP="${2:-}"; shift 2 ;;
        --katago-url) KATAGO_URL="${2:-}"; shift 2 ;;
        --katago-sha256) KATAGO_SHA256="${2:-}"; shift 2 ;;
        --model) MODEL="${2:-}"; shift 2 ;;
        --model-url) MODEL_URL="${2:-}"; shift 2 ;;
        --model-sha256) MODEL_SHA256="${2:-}"; shift 2 ;;
        --output) OUTPUT="${2:-}"; shift 2 ;;
        --config) CONFIG="${2:-}"; shift 2 ;;
        --weiqi) WEIQI_BINARY="${2:-}"; shift 2 ;;
        --gui) GUI_BINARY="${2:-}"; shift 2 ;;
        --source) SOURCE="${2:-}"; shift 2 ;;
        --skip-weiqi) SKIP_WEIQI=1; shift ;;
        -h|--help) usage ;;
        *) echo "unknown argument: $1" >&2; usage ;;
    esac
done

[ -n "$KATAGO_SHA256" ] || { echo "--katago-sha256 is required" >&2; exit 1; }
[ -n "$MODEL_SHA256" ] || { echo "--model-sha256 is required" >&2; exit 1; }
[ -n "$OUTPUT" ] || { echo "--output is required" >&2; exit 1; }
if [ -n "$KATAGO_ZIP" ] && [ -n "$KATAGO_URL" ]; then
    echo "pass only one of --katago-zip / --katago-url" >&2
    exit 1
fi
if [ -z "$KATAGO_ZIP" ] && [ -z "$KATAGO_URL" ]; then
    echo "pass one of --katago-zip / --katago-url" >&2
    exit 1
fi
if [ -n "$MODEL" ] && [ -n "$MODEL_URL" ]; then
    echo "pass only one of --model / --model-url" >&2
    exit 1
fi
if [ -z "$MODEL" ] && [ -z "$MODEL_URL" ]; then
    echo "pass one of --model / --model-url" >&2
    exit 1
fi

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print tolower($1)}'
    else
        shasum -a 256 "$1" | awk '{print tolower($1)}'
    fi
}

check_sha() {
    local file="$1" expected="$2" what="$3" actual
    actual="$(sha256_of "$file")"
    expected="$(printf '%s' "$expected" | tr 'A-F' 'a-f')"
    if [ "$actual" != "$expected" ]; then
        echo "SHA-256 mismatch for $what: expected $expected, got $actual" >&2
        exit 1
    fi
    printf '%s' "$actual"
}

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
if [ -z "$CONFIG" ]; then
    CONFIG="$repo_root/packaging/katago-default.cfg"
fi
if [ -z "$WEIQI_BINARY" ] && [ "$SKIP_WEIQI" -eq 0 ]; then
    WEIQI_BINARY="$repo_root/target/release/weiqi"
fi
# GUI 是可选组件：显式 --gui 优先，否则在已构建时自动带上 target/release/weiqi-gui(.exe)。
if [ -z "$GUI_BINARY" ] && [ -f "$repo_root/target/release/weiqi-gui" ]; then
    GUI_BINARY="$repo_root/target/release/weiqi-gui"
fi
if [ -z "$GUI_BINARY" ] && [ -f "$repo_root/target/release/weiqi-gui.exe" ]; then
    GUI_BINARY="$repo_root/target/release/weiqi-gui.exe"
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/weiqi-full.XXXXXX")"
cleanup() { rm -rf "$work"; }
trap cleanup EXIT

if [ -n "$KATAGO_ZIP" ]; then
    zip_file="$KATAGO_ZIP"
else
    zip_file="$work/katago.zip"
    echo "downloading KataGo release: $KATAGO_URL"
    curl -fsSL "$KATAGO_URL" -o "$zip_file"
fi
zip_hash="$(check_sha "$zip_file" "$KATAGO_SHA256" "KataGo release zip")"

if [ -n "$MODEL" ]; then
    model_file="$MODEL"
else
    model_file="$work/model.bin.gz"
    echo "downloading model: $MODEL_URL"
    curl -fsSL "$MODEL_URL" -o "$model_file"
fi
model_hash="$(check_sha "$model_file" "$MODEL_SHA256" "KataGo model")"

mkdir -p "$work/extract"
if command -v unzip >/dev/null 2>&1; then
    unzip -q "$zip_file" -d "$work/extract"
elif command -v 7z >/dev/null 2>&1; then
    7z x -y -o"$work/extract" "$zip_file" >/dev/null
elif command -v python3 >/dev/null 2>&1; then
    python3 -m zipfile -e "$zip_file" "$work/extract"
else
    echo "cannot extract the KataGo release: install unzip, 7z or python3" >&2
    exit 1
fi
binary="$(find "$work/extract" -type f \( -name katago -o -name katago.exe \) -print -quit)"
if [ -z "$binary" ]; then
    echo "no katago / katago.exe found in $zip_file" >&2
    exit 1
fi
[ -f "$CONFIG" ] || { echo "config template not found: $CONFIG" >&2; exit 1; }
if [ "$SKIP_WEIQI" -eq 0 ] && [ ! -f "$WEIQI_BINARY" ]; then
    echo "weiqi binary not found: $WEIQI_BINARY (build with: cargo build --release -p weiqi-client)" >&2
    exit 1
fi
if [ -n "$GUI_BINARY" ] && [ ! -f "$GUI_BINARY" ]; then
    echo "GUI binary not found: $GUI_BINARY (build with: cargo build --release -p weiqi-gui)" >&2
    exit 1
fi

mkdir -p "$OUTPUT/engines/katago" "$OUTPUT/engines/models" "$OUTPUT/LICENSES"
binary_name="$(basename "$binary")"
model_name="$(basename "$model_file")"
rel_binary="engines/katago/$binary_name"
rel_model="engines/models/$model_name"
rel_config="engines/katago/default.cfg"

cp "$binary" "$OUTPUT/$rel_binary"
# Copy runtime companions (Windows DLLs / Linux shared objects / cacert.pem).
runtime_files=()
while IFS= read -r -d '' companion; do
    name="$(basename "$companion")"
    cp "$companion" "$OUTPUT/engines/katago/$name"
    runtime_files+=("engines/katago/$name")
done < <(find "$(dirname "$binary")" -maxdepth 1 -type f \
    \( -name '*.dll' -o -name '*.so' -o -name '*.so.*' -o -name '*.dylib' -o -name 'cacert.pem' \) -print0)
cp "$model_file" "$OUTPUT/$rel_model"
cp "$CONFIG" "$OUTPUT/$rel_config"
if [ "$SKIP_WEIQI" -eq 0 ]; then
    cp "$WEIQI_BINARY" "$OUTPUT/$(basename "$WEIQI_BINARY")"
fi
if [ -n "$GUI_BINARY" ]; then
    cp "$GUI_BINARY" "$OUTPUT/$(basename "$GUI_BINARY")"
fi
find "$work/extract" -type f \( -name 'LICENSE*' -o -name 'COPYING*' -o -name 'NOTICE*' \) \
    -exec cp {} "$OUTPUT/LICENSES/" \;

cat > "$OUTPUT/LICENSES/README.txt" <<'EOF'
weiqi-full-cpu third-party notices
==================================

KataGo engine code: MIT License
    https://github.com/lightvector/KataGo/blob/master/LICENSE

KataGo neural-network weights: KataGo Neural Network License
    https://katagotraining.org/network_license/

Bundled runtime libraries (unmodified, from the official KataGo zip):
- OpenSSL 3: Apache License 2.0
- zlib: zlib License
- libzip: BSD 3-Clause
- Microsoft Visual C++ runtime (Windows builds): Microsoft redistributable license

This package bundles only the KataGo executable, its runtime libraries, one
model, a CPU config and this notice directory. It does NOT bundle CUDA, cuDNN
or any GPU runtime.
EOF

binary_sha="$(sha256_of "$OUTPUT/$rel_binary")"
model_sha="$(sha256_of "$OUTPUT/$rel_model")"
config_sha="$(sha256_of "$OUTPUT/$rel_config")"
extra_sha=""
for rel in "${runtime_files[@]}"; do
    extra_sha+=",
    \"$rel\": \"$(sha256_of "$OUTPUT/$rel")\""
done

cat > "$OUTPUT/engines/manifest.json" <<EOF
{
  "schema": 1,
  "name": "katago-cpu",
  "command": ["$rel_binary", "gtp", "-model", "$rel_model", "-config", "$rel_config"],
  "model": "$rel_model",
  "sha256": {
    "$rel_binary": "$binary_sha",
    "$rel_model": "$model_sha",
    "$rel_config": "$config_sha"$extra_sha
  },
  "license": "MIT + KataGo Neural Network License",
  "source": "$SOURCE"
}
EOF

if [ -n "$GUI_BINARY" ]; then
    gui_note="- $(basename "$GUI_BINARY") (native desktop GUI; double-click to play)"
else
    gui_note="- (weiqi-gui not included: build it with cargo build --release -p weiqi-gui)"
fi

cat > "$OUTPUT/README.md" <<EOF
weiqi-full-cpu
==============

This package contains:

- weiqi (lite client)
$gui_note
- engines/manifest.json (SHA-256 verified at startup)
- $rel_binary
- KataGo runtime libraries (DLLs / shared objects when present)
- $rel_model
- $rel_config
- LICENSES/

Run weiqi from this directory; the client auto-discovers engines/manifest.json.
If the manifest or any hash is invalid the engine is ignored with a warning and
the pure-Rust fallback stays available.

KataGo release SHA-256: $zip_hash
Model SHA-256:          $model_hash
Source:                 $SOURCE

Licensing: KataGo code is MIT; network weights use the KataGo Neural Network
License. See LICENSES/. CUDA/cuDNN runtimes are deliberately not bundled.

Reproducibility: rebuild this package with packaging/assemble-full.ps1 or
packaging/assemble-full.sh and the same verified inputs.
EOF

echo "assembled $OUTPUT"
echo "  manifest: $OUTPUT/engines/manifest.json"
echo "  zip sha256: $zip_hash"
echo "  model sha256: $model_hash"
