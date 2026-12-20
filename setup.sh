#!/usr/bin/env bash
set -euo pipefail

# Bootstrap Ferrix Beats on Linux or macOS without Docker.
for tool in cargo cmake clang; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool (install Rust, CMake, and Clang/libclang first)." >&2
    exit 1
  fi
done

if [ ! -f .env ]; then
  cp .env.example .env
  echo "Created .env from .env.example. Fill in your keys, then re-run ./setup.sh."
  exit 0
fi

# Reuse scripts/fetch-binaries.sh on Linux (prefer /usr/local/bin); macOS uses src/media/binaries.rs at runtime.
if [ "$(uname -s)" = "Linux" ]; then
  chmod +x scripts/fetch-binaries.sh
  BIN_DIR=""
  if [ "$(id -u)" -eq 0 ]; then
    ./scripts/fetch-binaries.sh /usr/local/bin
    BIN_DIR="/usr/local/bin"
  elif command -v sudo >/dev/null 2>&1; then
    sudo ./scripts/fetch-binaries.sh /usr/local/bin
    BIN_DIR="/usr/local/bin"
  else
    ./scripts/fetch-binaries.sh ./bin
  fi
  if [ -n "$BIN_DIR" ]; then
    grep -q '^YTDLP_PATH=.' .env || export YTDLP_PATH="${YTDLP_PATH:-$BIN_DIR/yt-dlp}"
    grep -q '^FFMPEG_PATH=.' .env || export FFMPEG_PATH="${FFMPEG_PATH:-$BIN_DIR/ffmpeg}"
  fi
fi

cargo build --release --locked
./target/release/ferrix-beats --check
exec ./target/release/ferrix-beats
