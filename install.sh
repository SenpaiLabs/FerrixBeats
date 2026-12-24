#!/usr/bin/env bash
set -euo pipefail

# Installs pinned yt-dlp and ffmpeg binaries for Docker and Linux VPS deployments.
# Usage: ./install.sh [target_dir]
#
# yt-dlp is pinned by version AND by SHA-256, so a changed or tampered release is rejected.
# ffmpeg comes from the rolling BtbN "latest" tag, so it has no fixed hash. It is checked against
# the checksums.sha256 file of the same release (catches corrupt downloads only). For production,
# set FFMPEG_SHA256 to the hash you reviewed and the download must match that exact value.

TARGET_DIR="${1:-/usr/local/bin}"
YTDLP_VERSION="2026.12.06"
FFMPEG_TAG="n8.1"

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64)
    YTDLP_ASSET="yt-dlp_linux"
    YTDLP_SHA256="babeaad74de6d6457ea026b3934fff8de57e0d65a353d93895957af07c427046"
    FFMPEG_ASSET="ffmpeg-n8.1-latest-linux64-gpl-8.1.tar.xz"
    ;;
  aarch64|arm64)
    YTDLP_ASSET="yt-dlp_linux_aarch64"
    YTDLP_SHA256="08f4e51c5b8ed97db1a9ee4b0a30d4865472223f8ebb8684dc343f726e2cac31"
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

fetch() { curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --max-time 900 -o "$2" "$1"; }

verify() { echo "$1  $2" | sha256sum -c --status - || { echo "SHA-256 mismatch for $2" >&2; exit 1; }; }

echo "Fetching yt-dlp ${YTDLP_VERSION} (${YTDLP_ASSET})..."
fetch "https://github.com/yt-dlp/yt-dlp/releases/download/${YTDLP_VERSION}/${YTDLP_ASSET}" \
  "${TMP_DIR}/yt-dlp"
verify "${YTDLP_SHA256}" "${TMP_DIR}/yt-dlp"
install -m 0755 "${TMP_DIR}/yt-dlp" "${TARGET_DIR}/yt-dlp"

echo "Fetching ffmpeg ${FFMPEG_TAG} (${FFMPEG_ASSET})..."
FFMPEG_BASE="https://github.com/BtbN/FFmpeg-Builds/releases/download/latest"
fetch "${FFMPEG_BASE}/${FFMPEG_ASSET}" "${TMP_DIR}/ffmpeg.tar.xz"
if [ -n "${FFMPEG_SHA256:-}" ]; then
  FFMPEG_EXPECTED="${FFMPEG_SHA256}"
else
  echo "WARNING: FFMPEG_SHA256 is not set; checking ffmpeg against the release's own checksum file." >&2
  fetch "${FFMPEG_BASE}/checksums.sha256" "${TMP_DIR}/checksums.sha256"
  FFMPEG_EXPECTED="$(awk -v f="${FFMPEG_ASSET}" '$2 == f { print $1 }' "${TMP_DIR}/checksums.sha256")"
  if [ -z "${FFMPEG_EXPECTED}" ]; then
    echo "No checksum listed for ${FFMPEG_ASSET}" >&2
    exit 1
  fi
fi
verify "${FFMPEG_EXPECTED}" "${TMP_DIR}/ffmpeg.tar.xz"
tar -xJf "${TMP_DIR}/ffmpeg.tar.xz" -C "${TMP_DIR}"
FFMPEG_BIN="$(find "${TMP_DIR}" -type f -name ffmpeg | head -n 1)"
if [ -z "${FFMPEG_BIN}" ]; then
  echo "ffmpeg binary not found in archive" >&2
  exit 1
fi
install -m 0755 "${FFMPEG_BIN}" "${TARGET_DIR}/ffmpeg"
echo "Installed yt-dlp and ffmpeg into ${TARGET_DIR}"
