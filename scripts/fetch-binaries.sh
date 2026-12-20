#!/usr/bin/env bash
set -euo pipefail

# Installs pinned yt-dlp and ffmpeg binaries for Docker and Linux VPS deployments.
# Usage: ./scripts/fetch-binaries.sh [target_dir]

TARGET_DIR="${1:-/usr/local/bin}"
YTDLP_VERSION="2026.12.06"
FFMPEG_TAG="n8.1"

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64)
    YTDLP_ASSET="yt-dlp_linux"
    FFMPEG_ASSET="ffmpeg-n8.1-latest-linux64-gpl-8.1.tar.xz"
    ;;
  aarch64|arm64)
    YTDLP_ASSET="yt-dlp_linux_aarch64"
    FFMPEG_ASSET="ffmpeg-n8.1-latest-linuxarm64-gpl-8.1.tar.xz"
    ;;
  *)
    echo "Unsupported architecture: $ARCH" >&2
    exit 1
    ;;
esac

mkdir -p "$TARGET_DIR"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Fetching yt-dlp ${YTDLP_VERSION} (${YTDLP_ASSET})..."
curl -fsSL -o "${TARGET_DIR}/yt-dlp" \
  "https://github.com/yt-dlp/yt-dlp/releases/download/${YTDLP_VERSION}/${YTDLP_ASSET}"
chmod 0755 "${TARGET_DIR}/yt-dlp"

echo "Fetching ffmpeg ${FFMPEG_TAG} (${FFMPEG_ASSET})..."
curl -fsSL -o "${TMP_DIR}/ffmpeg.tar.xz" \
  "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/${FFMPEG_ASSET}"
tar -xJf "${TMP_DIR}/ffmpeg.tar.xz" -C "${TMP_DIR}"
FFMPEG_BIN="$(find "${TMP_DIR}" -type f -name ffmpeg | head -n 1)"
if [ -z "${FFMPEG_BIN}" ]; then
  echo "ffmpeg binary not found in archive" >&2
  exit 1
fi
cp "${FFMPEG_BIN}" "${TARGET_DIR}/ffmpeg"
chmod 0755 "${TARGET_DIR}/ffmpeg"
echo "Installed yt-dlp and ffmpeg into ${TARGET_DIR}"
