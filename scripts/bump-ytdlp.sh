#!/usr/bin/env bash
set -euo pipefail

# Pins install.sh to a yt-dlp release: rewrites the version and both SHA-256 values.
# Usage: scripts/bump-ytdlp.sh [version]    (default: the latest release)

cd "$(dirname "$0")/.."
BASE="https://github.com/yt-dlp/yt-dlp/releases"
VERSION="${1:-}"
if [ -z "$VERSION" ]; then
  # The "latest" download URL redirects to .../download/<version>/..., which names the version.
  VERSION="$(curl -sS --proto '=https' -o /dev/null -w '%{redirect_url}' "${BASE}/latest/download/SHA2-256SUMS" \
    | sed -E 's|.*/download/([^/]+)/.*|\1|')"
fi
if ! [[ "$VERSION" =~ ^[0-9]{4}\.[0-9]{2}\.[0-9]{2}(\.[0-9]+)?$ ]]; then
  echo "Unexpected yt-dlp version: '${VERSION}'" >&2
  exit 1
fi

SUMS="$(curl -fsSL --proto '=https' "${BASE}/download/${VERSION}/SHA2-256SUMS")"
hash_of() { printf '%s\n' "$SUMS" | awk -v f="$1" '$2 == f { print $1 }'; }
X86="$(hash_of yt-dlp_linux)"
ARM="$(hash_of yt-dlp_linux_aarch64)"
for h in "$X86" "$ARM"; do
  if ! [[ "$h" =~ ^[0-9a-f]{64}$ ]]; then
    echo "Could not read both SHA-256 values for yt-dlp ${VERSION}" >&2
    exit 1
  fi
done

TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT
sed \
  -e "s|^YTDLP_VERSION=.*|YTDLP_VERSION=\"${VERSION}\"|" \
  -e "/YTDLP_ASSET=\"yt-dlp_linux\"\$/{n;s|YTDLP_SHA256=\"[0-9a-f]*\"|YTDLP_SHA256=\"${X86}\"|;}" \
  -e "/YTDLP_ASSET=\"yt-dlp_linux_aarch64\"\$/{n;s|YTDLP_SHA256=\"[0-9a-f]*\"|YTDLP_SHA256=\"${ARM}\"|;}" \
  install.sh > "$TMP"
cat "$TMP" > install.sh   # keeps the executable bit

grep -q "YTDLP_VERSION=\"${VERSION}\"" install.sh
grep -q "YTDLP_SHA256=\"${X86}\"" install.sh
grep -q "YTDLP_SHA256=\"${ARM}\"" install.sh
echo "install.sh now pins yt-dlp ${VERSION}"
