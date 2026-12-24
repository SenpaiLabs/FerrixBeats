# Ferrix Beats

Fast, low-memory Telegram voice chat music bot written in Rust. Streams audio and video into group voice chats via `ntgcalls` (`v3.0.7`) and `grammers`, caches media in a private Telegram storage channel indexed by MongoDB, and runs without binding an HTTP port.

[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org/)
[![Edition](https://img.shields.io/badge/edition-2021-blue.svg)](Cargo.toml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

## Features

- **Audio & Video Streaming:** `/play` and `/vplay` support search queries, public `http`/`https` URLs (via `yt-dlp`), and replied Telegram audio/video documents (up to 100 MiB).
- **Live `/play` Progress & Controls:** Sends a localized `Searching...` status message, edits it in place to `Downloading...`, handles deleted status messages gracefully, and renders a compact 5-symbol Now Playing button row (`II`, `▷`, `↺`, `‣‣I`, `▢`) without a `Close` row.
- **Queue & Playback Controls:** Per-chat bounded FIFO queue, pause, resume, replay (`↺`, resets to `0s` while preserving paused state), skip, forward/backward seek, stop, and loop count.
- **Saved Playlists:** Per-user playlists (`/playlist save|list|play|delete`) capped by `playlist_limit` (default `20`). Starts track #1 synchronously and loads the remaining tracks in the background with safe cancellation on stop/replace.
- **Autoplay & Lifecycle Management:** Optional related-track autoplay when the queue empties, assistant auto-join (via `@username`, invite link, or dialog fallback), idle `auto_leave`, and two-check `auto_end` on empty voice chats.
- **Song Cache:** Caches downloaded audio/video files in a private Telegram channel (`STORAGE_ID`) indexed in MongoDB (`ferrix_beats_songs.song_cache`) to skip redundant `yt-dlp` downloads.
- **Inline Search:** Type `@<bot_username> <query>` in any chat for shareable search results with `Open Link` and `Search Again` buttons.
- **Localization:** JSON locale bundles in `locales/` (`en`, `es`, `hi`) with automatic fallback to `default_lang` and English.
- **Permissions & Moderation:** Tiered role gate (`Everyone`, `AdminOrAuth`, `ChatAdmin`, `Sudo`, `Owner`), per-chat authorised users, user/chat blacklist, active call listing, throttled `/broadcast` with `FLOOD_WAIT` retry and dead-target pruning, read-only `/eval` (disabled by default), and in-place `/restart`.
- **Operational Safety:** Secret redaction in `Debug` output and user-facing errors, `0o600` permissions on `cookies.txt` and cached `bot.session`, discrete-argv subprocess execution with timeouts and `kill_on_drop`, bounded `yt-dlp` concurrency semaphore, and partial-download cleanup.

## Screenshots

No screenshots are currently included in this repository. Add captured screenshots under a `docs/` folder (or attach them to this section) once available:

- `_Placeholder: /start welcome card_`
- `_Placeholder: Now Playing card with [II] [▷] [↺] [‣‣I] [▢] controls_`
- `_Placeholder: /queue paginated view_`

## Architecture Overview

- **Telegram MTProto:** `grammers-client`, `grammers-mtsender`, `grammers-session`, and `grammers-tl-types` handle the bot client and `1..=3` assistant user accounts (`SESSION_1`..`SESSION_3`). The bot caches its session in `bot.session` (`0o600`), bound to `API_ID` + `BOT_TOKEN` via a deterministic FNV-1a tag.
- **Voice Call Engine:** `ntgcalls` (`v3.0.7`) C++ static library bridged through `cpp/wrapper.h`, `cpp/wrapper.cpp`, and `bindgen`-generated bindings in `src/ffi/bindings.rs`.
- **Media Pipeline:** `yt-dlp` probes and downloads media into `downloads_dir`; `ffmpeg` decodes audio to raw 48 kHz stereo 16-bit PCM (10 ms frames) and video to 1280×720 YUV420p frames streamed to `ntgcalls`.
- **Persistence:** Two MongoDB databases managed in `src/db/`:
  - `ferrix_beats`: `chats`, `auth_users`, `sudo_users`, `blacklist`, `playlists`, `known_targets`
  - `ferrix_beats_songs`: `song_cache`
- **External API Note:** There is **no HTTP/REST API** or web server. All interaction happens over Telegram MTProto.

## Project Structure

```text
.
├── .env.sample                    # Environment variable template
├── .github/
│   └── workflows/release.yml      # Tag-triggered Docker (GHCR) & binary releases
├── .gitmodules                    # Submodule config for cpp/ntgcalls
├── Cargo.lock
├── Cargo.toml                     # Crate manifest, deps, MIT metadata, lints
├── Dockerfile                     # Multi-stage Linux build & slim runtime image
├── LICENSE                        # MIT License
├── README.md
├── build.rs                       # Resolves/builds ntgcalls v3.0.7 & generates FFI bindings
├── config.toml                    # Non-secret runtime defaults & [ui] settings
├── cpp/
│   ├── ntgcalls/                  # Git submodule (https://github.com/pytgcalls/ntgcalls)
│   ├── wrapper.cpp                # C++ wrapper + glibc < 2.34 resolver shims
│   └── wrapper.h                  # C ABI header exposed to bindgen
├── docker-compose.yml             # Single-service Compose setup
├── install.sh                     # Linux x86_64/aarch64 pinned yt-dlp & ffmpeg installer
├── locales/
│   ├── en.json
│   ├── es.json
│   └── hi.json
├── rustfmt.toml                   # Stable formatting rules (max_width = 100)
└── src/
    ├── bot/
    │   ├── callbacks.rs           # Inline keyboard callback routing (incl. replay)
    │   ├── client.rs              # Bot & assistant MTProto clients, PeerRef & admin caches
    │   ├── commands/
    │   │   ├── admin.rs           # auth, sudo, blacklist, activevc, broadcast, eval, restart
    │   │   ├── controls.rs        # pause, resume, skip, stop, queue, seek, loop, autoplay
    │   │   ├── info.rs            # start, help, ping, language, status
    │   │   ├── mod.rs             # CommandArgs & command dispatcher
    │   │   ├── play.rs            # play, vplay, progress edits, Now Playing card
    │   │   └── playlist.rs        # playlist CRUD & background loader
    │   ├── inline_query.rs        # Inline search (@bot <query>) handler
    │   ├── mod.rs
    │   ├── permissions.rs         # Blacklist & tiered role checks
    │   ├── replied_media.rs       # Replied audio/video inspection & deferred download
    │   ├── reply.rs               # Localized replies, image fallbacks, queue rendering
    │   ├── responder.rs           # Telegram ChatResponder implementation
    │   ├── router.rs              # Slash command parser & update loop
    │   └── session.rs             # JSON, base64 JSON, Telethon v1, Pyrogram v1/v2 parsing
    ├── config/
    │   ├── env.rs                 # .env parsing & validation
    │   ├── mod.rs                 # Config types, redacted Debug, loaders
    │   ├── ui.rs                  # [ui] + legacy top-level key resolution
    │   └── validate.rs            # config.toml schema & limit checks
    ├── db/
    │   ├── client.rs              # MongoDB connections & index setup
    │   ├── mod.rs
    │   └── repo.rs                # MongoRepo implementation of BotRepo
    ├── ffi/
    │   ├── auto_join.rs           # Assistant join helpers & dialog fallback
    │   ├── bindings.rs            # bindgen output include
    │   ├── call_backend.rs        # TelegramNtgBackend (CallBackend impl)
    │   ├── mod.rs
    │   └── ntgcalls.rs            # Safe RAII wrapper around fb_ntg_handle_t
    ├── media/
    │   ├── binaries.rs            # yt-dlp / ffmpeg lookup & runtime auto-download
    │   ├── cache.rs               # Song cache lookup/upload flow
    │   ├── cookies.rs             # COOKIE_URL fetch, Netscape check, timeout runner
    │   ├── ffmpeg.rs              # PCM & YUV420p decoder process wrapper
    │   ├── files.rs               # Unique temp paths, guards, 0o600 writes, helpers
    │   ├── mod.rs
    │   ├── thumbnail.rs           # Thumbnail fetching & 1280x720 PNG rendering
    │   └── ytdlp.rs               # Query normalization, probe, search, download
    ├── check.rs                   # Startup self-check diagnostics
    ├── cli.rs                     # CLI modes, --gen-session, --check, downloads cleanup
    ├── contracts.rs               # Core traits (BotRepo, CallBackend, ChatResponder, StorageChannel)
    ├── error.rs                   # AppError enum & redacted user_message()
    ├── i18n.rs                    # Locale loader & single-pass template substitution
    ├── lib.rs                     # Library module exports
    ├── main.rs                    # Process entry point, tracing, restart & signal handling
    ├── models.rs                  # Shared MongoDB document structs
    ├── monitor.rs                 # Stream finish handler, auto_end, auto_leave loop
    ├── player/
    │   ├── advance.rs             # Skip & natural-end track advancement
    │   ├── controls.rs            # Play/enqueue, pause, resume, seek, stop
    │   ├── mod.rs                 # Player controller & playlist load guard
    │   ├── pipeline.rs            # Paced 10 ms audio / video streaming loops
    │   └── state.rs               # Session, bounded ChatQueue, FileRefCounter
    ├── state.rs                   # Shared AppState & uptime helper
    └── ui.rs                      # InlineBtn, UiAction, and keyboard builders
```

_Note: `src/tests/` is gitignored and `#[cfg(test)] mod tests;` is not wired in `src/lib.rs` on this branch._

## Requirements

- **Docker deployment:** Docker Engine with Docker Compose v2.
- **Source build:**
  - Rust toolchain `>= 1.88` (`Cargo.toml` specifies `edition = "2021"`, `rust-version = "1.88"`; `Dockerfile` builds with `rust:1.100-bookworm`).
  - C/C++ build tools: `cmake`, `clang` / `libclang-dev`, `pkg-config`, `build-essential` (Linux) or LLVM + CMake (macOS/Windows).
  - `curl`, `xz-utils` (Linux `install.sh`).
- **Supported `build.rs` prebuilt `ntgcalls v3.0.7` targets:** `linux-x86_64`, `linux-aarch64`, `muslinux-x86_64`, `muslinux-arm64`, `macos-arm64`, `windows-x86_64`.
- **External services:**
  - Telegram API credentials (`API_ID`, `API_HASH`) and bot token (`BOT_TOKEN`).
  - 1 to 3 Telegram user session strings for assistant voice chat accounts.
  - Two MongoDB URIs (`MONGO_URL` and `SONG_MONGO_URL`; can point to different databases on the same cluster or separate clusters).
  - A Telegram log chat (`LOGGER_ID`) and a private storage channel (`STORAGE_ID`, bot promoted as admin).
- **Runtime media binaries:** `yt-dlp` and `ffmpeg` (installed into `/usr/local/bin` via `install.sh` on Linux/Docker, or downloaded into `./bin` automatically by `src/media/binaries.rs` when `YTDLP_PATH` / `FFMPEG_PATH` are empty).

## Installation

### Option 1: Docker Compose (Recommended)

```sh
git clone https://github.com/SenpaiLabs/FerrixBeats.git
cd FerrixBeats
cp .env.sample .env
# Edit .env with your credentials
docker compose run --rm -it ferrix-beats ferrix-beats --gen-session   # creates SESSION_1
docker compose up -d --build
```

The image installs pinned binaries via `install.sh` (yt-dlp pinned by version and SHA-256, `ffmpeg n8.1`), sets `YTDLP_PATH=/usr/local/bin/yt-dlp` and `FFMPEG_PATH=/usr/local/bin/ffmpeg`, runs as non-root user `ferrix`, and starts `ferrix-beats`.

### Option 2: Build From Source (Linux, macOS, Windows)

On Ubuntu/Debian:

```sh
sudo apt-get update && sudo apt-get install -y \
  build-essential clang libclang-dev cmake pkg-config curl xz-utils unzip ca-certificates
```

Then clone, configure, generate a session (if needed), check, and run:

```sh
git clone https://github.com/SenpaiLabs/FerrixBeats.git
cd FerrixBeats
cp .env.sample .env
# Edit .env with your credentials

# Optional on Linux: install pinned yt-dlp & ffmpeg to /usr/local/bin
sudo ./install.sh /usr/local/bin
# Then set YTDLP_PATH=/usr/local/bin/yt-dlp and FFMPEG_PATH=/usr/local/bin/ffmpeg in .env

cargo run --release --locked -- --gen-session
cargo run --release --locked -- --check
cargo run --release --locked
```

If `YTDLP_PATH` and `FFMPEG_PATH` are left empty, `ferrix-beats` automatically downloads `yt-dlp` (checked against the release's `SHA2-256SUMS`) and `ffmpeg` (not checked; it logs a warning) into `./bin` on first run. For production, use `install.sh` and set both paths.

## Configuration

### Environment Variables (`.env`)

All runtime variables are loaded via `dotenvy` in `src/cli.rs` and `src/config/mod.rs`, and validated in `src/config/env.rs` and `src/config/ui.rs`. Never commit `.env`.

#### Required Runtime Variables

| Variable | Validation | Used In | Description |
|----------|------------|---------|-------------|
| `API_ID` | `i32 > 0` | `src/config/env.rs`, `src/cli.rs` (`--gen-session`) | Telegram API integer ID from <https://my.telegram.org>. |
| `API_HASH` | Non-empty string | `src/config/env.rs`, `src/cli.rs` (`--gen-session`) | Telegram API hash from <https://my.telegram.org>. |
| `BOT_TOKEN` | Must contain `:` | `src/config/env.rs`, `src/bot/client.rs` | Bot token from `@BotFather`. Used with `API_ID` to bind cached `bot.session`. |
| `SESSION_1` | At least one of `SESSION_1`..`SESSION_3` required | `src/config/env.rs`, `src/bot/session.rs` | Primary assistant user session string (supports `--gen-session`, JSON, base64 JSON, Telethon v1, or Pyrogram v1/v2). |
| `MONGO_URL` | Starts with `mongodb://` or `mongodb+srv://` | `src/config/env.rs`, `src/db/client.rs` | MongoDB URI for the `ferrix_beats` database (`chats`, `auth_users`, `sudo_users`, `blacklist`, `playlists`, `known_targets`). |
| `SONG_MONGO_URL` | Starts with `mongodb://` or `mongodb+srv://` | `src/config/env.rs`, `src/db/client.rs` | MongoDB URI for the `ferrix_beats_songs` database (`song_cache`). |
| `LOGGER_ID` | `i64 != 0` | `src/config/env.rs`, `src/main.rs`, `src/cli.rs` | Telegram group/channel ID for startup and fatal-error notices (verified by `--check`). |
| `STORAGE_ID` | `i64 != 0` | `src/config/env.rs`, `src/media/cache.rs` | Private Telegram channel ID (`-100...`) storing cached media; bot must be an admin. |
| `OWNER_ID` | `i64 > 0` | `src/config/env.rs`, `src/bot/permissions.rs` | Numeric Telegram user ID granted `Owner` permissions. |

#### Optional Runtime Variables

| Variable | Default / Rule | Used In | Description |
|----------|----------------|---------|-------------|
| `SESSION_2`, `SESSION_3` | Optional | `src/config/env.rs`, `src/ffi/call_backend.rs` | Additional assistant user sessions for distributing voice chats across accounts. |
| `COOKIE_URL` | Optional (`http://` or `https://`) | `src/config/env.rs`, `src/media/cookies.rs`, `src/bot/commands/admin.rs` | Raw Netscape `cookies.txt` URL (also rewrites Batbin/Pastebin viewer links). Saved to `cookies.txt` with mode `0o600` and refreshed on `/restart`. |
| `YTDLP_PATH` | Empty → `./bin/yt-dlp` (`.exe`) | `src/config/env.rs`, `src/media/binaries.rs` | Explicit path to `yt-dlp`. Recommended on Linux VPS: `/usr/local/bin/yt-dlp`. Errors if set to a missing file. |
| `FFMPEG_PATH` | Empty → `./bin/ffmpeg` (`.exe`) | `src/config/env.rs`, `src/media/binaries.rs` | Explicit path to `ffmpeg`. Recommended on Linux VPS: `/usr/local/bin/ffmpeg`. Errors if set to a missing file. |
| `YTDLP_CONCURRENCY` | `6` (`1..=32`) | `src/config/env.rs`, `src/state.rs` | Maximum concurrent `yt-dlp` probe/download subprocesses. |
| `SUPPORT_CHANNEL` | Falls back to `config.toml` `[ui].support_channel` | `src/config/ui.rs` | `@username` or `http(s)://` link for the support channel button. |
| `SUPPORT_CHAT` | Falls back to `config.toml` `[ui].support_chat` | `src/config/ui.rs` | `@username` or `http(s)://` link for the support chat button. |
| `START_IMG_URL` | Falls back to `[ui].start_image` → `[ui].default_thumb` | `src/config/ui.rs` | Local path or `http(s)://` image URL for `/start`. |
| `PING_IMG_URL` | Falls back to `[ui].ping_image` → text-only | `src/config/ui.rs` | Local path or `http(s)://` image URL for `/ping`. |
| `DEFAULT_THUMB_URL` | Falls back to `[ui].default_thumb` → gradient PNG | `src/config/ui.rs` | Local path or `http(s)://` fallback thumbnail image. |
| `RUST_LOG` | `info` | `src/main.rs`, `Dockerfile` | `tracing_subscriber` log filter (e.g. `info`, `debug`, `ferrix_beats=debug`). |

#### Build-Time Variables (`build.rs`)

| Variable | Description |
|----------|-------------|
| `NTGCALLS_LIB_DIR`, `NTGCALLS_INCLUDE_DIR` | When both are set, link against a local prebuilt `ntgcalls` static library and headers instead of downloading. |
| `BUILD_NTGCALLS_FROM_SOURCE` | Set to `1` (with `cpp/ntgcalls/CMakeLists.txt` present) to build `ntgcalls-native` statically with CMake instead of downloading the prebuilt `v3.0.7` archive. |

### `config.toml`

`config.toml` uses `#[serde(default, deny_unknown_fields)]`. Unknown keys fail startup validation.

| Key | Default | Meaning |
|-----|---------|---------|
| `duration_limit_secs` | `3600` | Maximum allowed track duration in seconds (`>= 1`). |
| `queue_limit` | `50` | Maximum waiting tracks per chat (`>= 1`). |
| `playlist_limit` | `20` | Maximum tracks per saved playlist (`>= 1`). |
| `user_cooldown_secs` | `3` | Seconds a user must wait between `/play`, `/vplay` and `/playlist` commands (`0` turns it off). |
| `max_download_mb` | `300` | Largest single download in MB, passed to yt-dlp as `--max-filesize` (`>= 1`). |
| `min_free_disk_mb` | `1024` | New downloads are refused while the disk has less free space than this (`0` turns the check off). |
| `auto_leave` | `true` | Have the assistant account leave idle chats. |
| `auto_leave_after_secs` | `3600` | Idle seconds before `auto_leave` triggers (`>= 1` when `auto_leave = true`). |
| `auto_end` | `true` | Stop playback after two consecutive empty voice chat checks. |
| `video_play` | `true` | Enable or disable `/vplay`. |
| `thumbnail_gen` | `true` | Generate 1280×720 PNG Now Playing thumbnails. |
| `default_lang` | `"en"` | Default locale code (must exist in `locales/`). |
| `downloads_dir` | `"downloads"` | Temporary media directory (created and cleaned at startup). |
| `enable_eval` | `false` | Enable owner-only read-only `/eval` probes. |
| `[ui].support_channel` | `"https://t.me/FerrixBeats"` | Support channel button link (leave empty to hide). |
| `[ui].support_chat` | `"https://t.me/FerrixBeatsSupport"` | Support group button link (leave empty to hide). |
| `[ui].source_code` | `""` | Optional `http(s)://` Source Code button URL (`config.toml` only — no env override). |
| `[ui].start_image` | `"https://ibb.co/xSqBcxqJ"` | `/start` image path or URL. |
| `[ui].ping_image` | `"https://ibb.co/YF65SKf4"` | `/ping` image path or URL. |
| `[ui].default_thumb` | `"https://te.legra.ph/file/3e40a408286d4eda24191.jpg"` | Fallback thumbnail path or URL. |

_Note: Replace the preconfigured support links and image URLs in `config.toml` (or override via `.env`) if deploying your own branded instance. Deprecated top-level `support_channel`, `support_chat`, `default_thumb`, and `start_image` keys are still parsed with startup deprecation warnings._

## Usage

### CLI Flags

Parsed in `src/cli.rs` and `src/main.rs`:

```sh
ferrix-beats                # Start the bot (runs preflight self-checks first)
ferrix-beats --check        # Validate env, config.toml, binaries, MongoDB, Telegram, STORAGE_ID
ferrix-beats --gen-session  # Interactive Telegram login wizard; outputs SESSION_1=...
```

### Group Setup

1. Add the bot to your group and promote it to **Admin** with permissions to **manage voice chats**, **delete messages**, and **invite users via link** (used for assistant auto-join; if invite links are disabled, add the assistant account manually).
2. Start a group voice chat.
3. Run `/play <song or link>` (or reply to an audio/video file with `/play` or `/vplay`).

## Commands & Callbacks

Verified directly against `src/bot/commands/mod.rs` and `src/bot/callbacks.rs`:

| Command | Permission | Description |
|---------|------------|-------------|
| `/start` | Everyone | Welcome card with configured `[ui]` links/image. |
| `/help` | Everyone | Command overview with `[ui]` links and `Close` button. |
| `/ping` | Everyone | Latency, uptime, and optional `ping_image`. |
| `/play <query\|url>` or reply | Everyone | Stream audio (or reply to audio/video document). Shows live `Searching...` → `Downloading...` updates. |
| `/vplay <query\|url>` or reply | Everyone | Stream video (when `video_play = true`). |
| `/queue [page]` | Everyone | Paginated current track and waiting queue (`Prev`/`Next`/`Close`). |
| `/playlist [list]` | Everyone | List personal saved playlists. |
| `/playlist save <name> [query\|url]` | Everyone | Save current track (non-`tg_`) or probed track (up to `playlist_limit`). |
| `/playlist play <name>` | Everyone | Play track #1 immediately and queue remaining tracks in the background. |
| `/playlist delete\|del <name>` | Everyone | Delete a saved playlist. |
| `/pause` | AdminOrAuth | Pause active playback. |
| `/resume` | AdminOrAuth | Resume paused playback. |
| `/skip` | AdminOrAuth | Skip to next track or stop if queue is empty. |
| `/stop` | AdminOrAuth | Stop playback, clear queue, and leave the voice chat. |
| `/seek <seconds>` | AdminOrAuth | Seek forward by `seconds`. |
| `/seekback <seconds>` | AdminOrAuth | Seek backward by `seconds`. |
| `/loop <count\|off>` | AdminOrAuth | Repeat the active track `count` times (`0`/`off` disables). |
| `/autoplay [on\|off]` | AdminOrAuth | Toggle or set related-track autoplay when the queue empties. |
| `/language` | ChatAdmin | Open 2-column locale selector (`en`, `es`, `hi`). |
| `/auth <user_id>` / `/unauth <user_id>` / `/authusers` | ChatAdmin | Manage per-chat authorised non-admin users. |
| `/status` | Sudo | Report RAM, CPU, free disk (`downloads_dir`), active chats, and uptime. |
| `/activevc` | Sudo | List all chats currently streaming. |
| `/blacklist [user\|chat] <id>` / `/unblacklist [user\|chat] <id>` | Sudo | Block or unblock a user or chat ID (infers `chat` for negative IDs). |
| `/broadcast [both\|groups\|users] <message>` | Sudo | Send a throttled (50 ms delay) message with `FLOOD_WAIT` retry and dead-target removal. |
| `/restart` | Sudo | Stop streams, refresh `cookies.txt`, and re-exec the process. |
| `/addsudo <user_id>` / `/delsudo <user_id>` / `/sudolist` | Owner | Manage global sudo users. |
| `/eval <probe>` | Owner | Read-only inspector (`players`, `call`, `uptime`, `config`); disabled unless `enable_eval = true`. |

### Inline Controls & Search

- **Now Playing row (`player_controls`):** `II` (`player:pause`), `▷` (`player:resume`), `↺` (`player:replay` — seeks to `0s`, preserves paused state), `‣‣I` (`player:skip`), `▢` (`player:stop`). All require `AdminOrAuth`.
- **Queue / Help / Language callbacks:** `queue:page:<n>` (`Everyone`), `ui:close` (`Everyone`), `lang:<code>` (`ChatAdmin`).
- **Inline search:** Type `@<bot_username> <query>` in any Telegram chat (`src/bot/inline_query.rs`).

## Dependencies

### Direct Rust Dependencies (`Cargo.toml`)

- **Runtime:** `tokio` (`1.54`), `tokio-util` (`0.7`), `futures-util` (`0.3`), `grammers-client` / `grammers-session` / `grammers-mtsender` / `grammers-tl-types` (`0.12`), `mongodb` (`3.10`), `serde` (`1.0`), `serde_json` (`1.0`), `tracing` (`0.1`), `tracing-subscriber` (`0.3`), `thiserror` (`2.0`), `anyhow` (`1.0`), `dotenvy` (`0.15`), `toml` (`1.2`), `url` (`2.5`), `base64` (`0.22`), `sysinfo` (`0.40`), `image` (`0.25`, `png`/`jpeg`/`webp`), `reqwest` (`0.13`, `rustls`), `ffmpeg-sidecar` (`2.7`), `sha2` (`0.11`).
- **Build:** `bindgen` (`0.73`), `cc` (`1.13`), `cmake` (`0.1`), `sha2` (`0.11`), `ureq` (`3.6`), `zip` (`9.9`, `deflate`). Versions are caret ranges; `Cargo.lock` holds the exact versions, so builds stay reproducible and `cargo update` can pick up security fixes.
- **Dev:** `tokio` (`test-util`).

### External / Native Dependencies

- [`ntgcalls`](https://github.com/pytgcalls/ntgcalls) `v3.0.7` (static C++ library; submodule under `cpp/ntgcalls/`). When `build.rs` downloads the prebuilt archive, it checks the SHA-256 listed in `build.rs` before extracting it.
- [`yt-dlp`](https://github.com/yt-dlp/yt-dlp) (pinned to a version and a SHA-256 in `install.sh`; `scripts/bump-ytdlp.sh` updates both).
- [`ffmpeg`](https://github.com/BtbN/FFmpeg-Builds) (`n8.1` in `install.sh`). The BtbN `latest` tag is rolling, so `install.sh` checks the download against the release's own `checksums.sha256`. For production, review the archive once and pass its hash: `FFMPEG_SHA256=<hash> ./install.sh` (Docker: `--build-arg FFMPEG_SHA256=<hash>`).
- MongoDB (Atlas or self-hosted).

## Deployment

### Docker Compose

`docker-compose.yml` builds the multi-stage `Dockerfile` (caps parallel Cargo jobs at 6 to limit peak build RAM), loads `.env`, mounts `./downloads:/app/downloads` and `./config.toml:/app/config.toml:ro`, and sets `restart: on-failure`.

```sh
docker compose up -d --build
docker compose logs -f
```

### Linux VPS (`systemd`)

No unit file is committed in this repository; below is a minimal example matching `README` paths and `src/main.rs`:

```sh
cargo build --release --locked
sudo ./install.sh /usr/local/bin
sudo mkdir -p /opt/ferrix-beats
sudo cp target/release/ferrix-beats config.toml .env /opt/ferrix-beats/
sudo cp -r locales /opt/ferrix-beats/
# Ensure .env contains:
#   YTDLP_PATH=/usr/local/bin/yt-dlp
#   FFMPEG_PATH=/usr/local/bin/ffmpeg
```

Example `/etc/systemd/system/ferrix-beats.service`:

```ini
[Unit]
Description=Ferrix Beats Telegram Voice Chat Bot
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
WorkingDirectory=/opt/ferrix-beats
EnvironmentFile=/opt/ferrix-beats/.env
ExecStart=/opt/ferrix-beats/ferrix-beats
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now ferrix-beats
```

### GitHub Releases & GHCR

`.github/workflows/release.yml` runs on pushed `v*` tags or manual `workflow_dispatch`:
- Publishes Docker image `ghcr.io/${{ github.repository }}` (checks out submodules recursively).
- Builds and attaches release archives for `linux-x86_64`, `macos-arm64`, and `windows-x86_64` containing the binary, `config.toml`, `.env.sample`, `LICENSE`, `README.md`, and `locales/`.

### Container PaaS (Railway, Render, Fly.io, Koyeb, Heroku)

Deploy `Dockerfile` as a **Worker / Background Service** (not a web service — no `$PORT` is bound) and configure all variables from `.env.sample` in the platform dashboard.

## Troubleshooting

- **Run self-check first:** Execute `ferrix-beats --check` to inspect every env key, `config.toml`, binary, MongoDB ping/indexes, Telegram login, and `STORAGE_ID` access without printing secrets.
- **Startup `FLOOD_WAIT`:** `src/main.rs` automatically waits `wait_secs + 2` seconds and retries startup when Telegram returns a `FLOOD_WAIT` during connection; `bot.session` is cached on disk (`0o600`) to minimize repeated logins.
- **Assistant cannot join voice chat:** Promote the bot as admin with **Invite Users via Link** permission, or add the assistant account (`SESSION_1`..`SESSION_3`) to the group manually.
- **`configured yt-dlp/ffmpeg path does not exist`:** Verify `YTDLP_PATH` / `FFMPEG_PATH` point to valid executable files, or leave both empty to auto-download into `./bin`.
- **`yt-dlp` bot-check / sign-in errors:** Supply a raw Netscape `cookies.txt` URL via `COOKIE_URL` (must be Netscape cookie text, not an HTML page); use `/restart` to refresh `cookies.txt`.
- **Build fails with `unsupported target platform for ntgcalls` or missing `libclang`:** Check your target matches `build.rs` supported platforms (`linux`/`muslinux` `x86_64`/`aarch64`, `macos-arm64`, `windows-x86_64`), or supply `NTGCALLS_LIB_DIR` + `NTGCALLS_INCLUDE_DIR` / `BUILD_NTGCALLS_FROM_SOURCE=1`.
- **`/eval` replies disabled:** Set `enable_eval = true` in `config.toml` and invoke as `OWNER_ID`. Only read-only probes (`players`, `call`, `uptime`, `config`) exist.
- **Deprecated key warnings in `config.toml`:** Move top-level `support_channel`, `support_chat`, `default_thumb`, and `start_image` under `[ui]`.

## Contributing

1. Run formatting, lints, and build before opening a pull request:
   ```sh
   cargo fmt --check
   cargo clippy --locked --all-targets -- -D warnings
   cargo build --locked
   ```
2. Keep `cpp/ntgcalls/` untouched (third-party submodule).
3. Include the repository's 3-line MIT SPDX header on new owned source files.
4. _Missing on this branch:_ `src/tests/` is gitignored and no PR CI workflow is configured (`.github/workflows/release.yml` only triggers on `v*` tags / manual dispatch).

## License

Licensed under the [MIT License](LICENSE) — Copyright (c) 2026 SenpaiLabs.

## Credits

- [`pytgcalls/ntgcalls`](https://github.com/pytgcalls/ntgcalls) — native WebRTC / Telegram voice chat engine
- `grammers` (`grammers-client`, `grammers-mtsender`, `grammers-session`, `grammers-tl-types`) — pure-Rust Telegram MTProto crates
- [`yt-dlp/yt-dlp`](https://github.com/yt-dlp/yt-dlp) and [`BtbN/FFmpeg-Builds`](https://github.com/BtbN/FFmpeg-Builds) — media extraction and transcoding
- Built and maintained by [SenpaiLabs](https://github.com/SenpaiLabs/FerrixBeats)
