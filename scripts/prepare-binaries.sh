#!/usr/bin/env bash
set -euo pipefail

# Download, verify SHA-256, and trim portable macOS binaries
# (rife-ncnn-vulkan + rife-v4.25 + static ffmpeg/ffprobe) into src-tauri/resources/.
ARCH="${1:-$(uname -m)}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
APP_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN_DIR="$APP_ROOT/src-tauri/resources/bin"
MODEL_DIR="$APP_ROOT/src-tauri/resources/models/rife-v4.25"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

EXPECTED_FLOWNET_BIN_SHA256="10de487a095e61cb2971c39e3b5e17005a70fba6201c77fb96e063f4423b583f"
EXPECTED_FLOWNET_PARAM_SHA256="6ba231fb00e4ae82b120f938d9b2df91db32fbf322bd110f29450efaf61848d6"

mkdir -p "$BIN_DIR" "$MODEL_DIR"

verify_sha256() {
  local file="$1"
  local expected="$2"
  local actual
  actual="$(shasum -a 256 "$file" | awk '{print $1}')"
  if [[ "$actual" != "$expected" ]]; then
    echo "SHA-256 mismatch for $file: expected $expected, got $actual" >&2
    exit 1
  fi
}

RIFE_URL="${RIFE_MACOS_URL:-https://github.com/TNTwise/rife-ncnn-vulkan/releases/download/20250112/macos.zip}"
if [[ "$ARCH" == "x86_64" || "$ARCH" == "amd64" ]]; then
  FFMPEG_URL="https://ffmpeg.martin-riedl.de/download/macos/amd64/1795212433_9.1/ffmpeg.zip"
  FFPROBE_URL="https://ffmpeg.martin-riedl.de/download/macos/amd64/1795212433_9.1/ffprobe.zip"
else
  FFMPEG_URL="https://ffmpeg.martin-riedl.de/download/macos/arm64/1795207104_9.1/ffmpeg.zip"
  FFPROBE_URL="https://ffmpeg.martin-riedl.de/download/macos/arm64/1795207104_9.1/ffprobe.zip"
fi

echo "[1/3] Downloading rife-ncnn-vulkan (macOS universal) + rife-v4.25..."
curl -fL --retry 3 -o "$TMP_DIR/rife.zip" "$RIFE_URL"
unzip -o -j "$TMP_DIR/rife.zip" "macos/rife-ncnn-vulkan" -d "$BIN_DIR"
unzip -o -j "$TMP_DIR/rife.zip" "macos/rife-v4.25/flownet.bin" "macos/rife-v4.25/flownet.param" -d "$MODEL_DIR"
verify_sha256 "$MODEL_DIR/flownet.bin" "$EXPECTED_FLOWNET_BIN_SHA256"
verify_sha256 "$MODEL_DIR/flownet.param" "$EXPECTED_FLOWNET_PARAM_SHA256"
chmod +x "$BIN_DIR/rife-ncnn-vulkan"
# Apple Silicon requires a valid ad-hoc signature on stripped Mach-O executables.
codesign --force --sign - "$BIN_DIR/rife-ncnn-vulkan"

echo "[2/3] Downloading static signed ffmpeg ($ARCH)..."
curl -fL --retry 3 -o "$TMP_DIR/ffmpeg.zip" "$FFMPEG_URL"
curl -fL --retry 3 -o "$TMP_DIR/ffmpeg.zip.sha256" "${FFMPEG_URL}.sha256"
verify_sha256 "$TMP_DIR/ffmpeg.zip" "$(awk '{print $1}' "$TMP_DIR/ffmpeg.zip.sha256")"
unzip -o -j "$TMP_DIR/ffmpeg.zip" "ffmpeg" -d "$BIN_DIR"
chmod +x "$BIN_DIR/ffmpeg"

echo "[3/3] Downloading static signed ffprobe ($ARCH)..."
curl -fL --retry 3 -o "$TMP_DIR/ffprobe.zip" "$FFPROBE_URL"
curl -fL --retry 3 -o "$TMP_DIR/ffprobe.zip.sha256" "${FFPROBE_URL}.sha256"
verify_sha256 "$TMP_DIR/ffprobe.zip" "$(awk '{print $1}' "$TMP_DIR/ffprobe.zip.sha256")"
unzip -o -j "$TMP_DIR/ffprobe.zip" "ffprobe" -d "$BIN_DIR"
chmod +x "$BIN_DIR/ffprobe"

ls -lh "$BIN_DIR" "$MODEL_DIR"
