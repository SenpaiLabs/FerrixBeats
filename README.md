# Ferrix Beats

Ferrix Beats (Telegram: FerrixBeatBot) is a fast, low memory Telegram voice chat music bot written in Rust. It plays songs and videos in group voice chats, keeps a cache of downloaded songs in a Telegram channel, and runs comfortably on a small server with 2 CPU cores and 4 GB of RAM.

## Deploy in 3 Steps

1. **Fork and clone** this repository:
   ```sh
   git clone <your-fork-url>
   cd "Ferrix Beats"
   ```
2. **Fill `.env`**:
   ```sh
   cp .env.example .env
   ```
   Open `.env` and fill in the required keys (each line explains where to get it; run `docker compose run --rm -it ferrix-beats ferrix-beats --gen-session` or `cargo run --locked -- --gen-session` to create `SESSION_1`).
3. **Run one command**:
   ```sh
   docker compose up -d --build
   ```
   The Docker image includes `yt-dlp`, `ffmpeg`, and the built `ntgcalls` C++ library, and runs a startup self-check automatically. Run `docker compose logs -f` to watch logs, or run `ferrix-beats --check` anytime to verify keys, sessions, MongoDB, `LOGGER_ID`, `STORAGE_ID`, `yt-dlp`, and `ffmpeg`.

## Features

- Play audio and video in group voice chats with `/play` and `/vplay`, plus replied Telegram audio/video files
- Queue, pause, resume, skip, seek, stop and loop controls
- Saved playlists (limit 20 songs each) — starts track #1 right away and loads the rest in the background
- Autoplay of related songs when the queue ends
- Inline search: type the bot `@username` and a song in any chat, then copy the link or share it
- Many languages through simple JSON files
- Owner and sudo tools: broadcast, restart, eval, status
- Authorised users who can run admin commands without being chat admins
- Blacklist for users and chats, and a list of active voice chats
- Song cache in a Telegram storage channel, so repeat songs download fast
- Assistant auto-join, idle `auto_leave`, and two-check `auto_end` to save resources
- Optional PNG thumbnail generation and centralized `[ui]` buttons/links in `config.toml`
- Runs on Linux, Windows and macOS, and in Docker

## How it works

The voice call work is done by the `ntgcalls` C++ library (`v3.0.7`), called from Rust through FFI (`cpp/wrapper.h` and `cpp/wrapper.cpp`). Telegram is handled by the `grammers` crates. Songs are fetched with `yt-dlp` (public `http`/`https` URLs and search queries, live streams rejected) and converted to raw audio/video frames by `ffmpeg`, both started as separate processes with explicit timeouts, concurrency limits, partial-file cleanup, and `kill_on_drop`. MongoDB stores settings, playlists, the blacklist and the song cache index.

## Configuration

Copy `.env.example` to `.env` and fill it in. Never share or commit `.env`.

| Variable | Meaning |
|----------|---------|
| `API_ID`, `API_HASH` | Telegram API credentials from https://my.telegram.org |
| `BOT_TOKEN` | Bot token from `@BotFather` |
| `SESSION_1`, `SESSION_2`, `SESSION_3` | Assistant account session strings (`--gen-session`, Telethon, or Pyrogram) |
| `MONGO_URL`, `SONG_MONGO_URL` | Main and song-cache MongoDB connection strings |
| `LOGGER_ID` | Chat id for startup and fatal-error notices (verified in `--check`) |
| `STORAGE_ID` | Private channel id for cached songs (bot must be admin) |
| `OWNER_ID` | Your Telegram user id (`@userinfobot`) |
| `COOKIE_URL` | Optional raw link to a Netscape `cookies.txt` file for `yt-dlp` (written with `0600` mode) |
| `YTDLP_PATH`, `FFMPEG_PATH` | Binary paths (Linux VPS: `/usr/local/bin/yt-dlp`, `/usr/local/bin/ffmpeg`); leave empty to use `./bin` |
| `YTDLP_CONCURRENCY` | Max concurrent `yt-dlp` probe/download processes (`1..=32`, default `6`) |
| `SUPPORT_CHANNEL`, `SUPPORT_CHAT` | Support channel and support group links shown on `/start` and `/help` |
| `START_IMG_URL`, `PING_IMG_URL`, `DEFAULT_THUMB_URL` | Image URLs/paths for `/start`, `/ping`, and Now Playing fallback thumbnails |

Non-secret behavior and UI settings live in `config.toml` (all keys have defaults):

| Setting | Default | Meaning |
|---------|---------|---------|
| `duration_limit_secs` | `3600` | Longest song allowed |
| `queue_limit` | `50` | Songs waiting per chat |
| `playlist_limit` | `20` | Songs per playlist |
| `auto_leave`, `auto_leave_after_secs` | `true`, `3600` | Assistant leaves a chat after this idle time |
| `auto_end` | `true` | End the stream after two consecutive empty voice chat checks |
| `video_play` | `true` | Turn `/vplay` on or off |
| `thumbnail_gen` | `true` | Turn PNG thumbnail generation on or off |
| `default_lang` | `"en"` | Default language |
| `downloads_dir` | `"downloads"` | Temporary media directory cleaned at startup |
| `enable_eval` | `false` | Turn owner-only `/eval` diagnostic command on or off |
| `[ui] support_channel`, `support_chat`, `source_code` | Preconfigured support links + optional repo button (overridable via `.env`) |
| `[ui] start_image`, `ping_image`, `default_thumb` | Preconfigured image URLs/paths (overridable via `.env`; falls back if missing) |

## Other Installation Methods

### Quick host setup scripts (`setup.sh` / `setup.ps1`)

If you prefer running directly on a host with Rust (`>= 1.88`), CMake, and Clang/`libclang`:

- **Linux / macOS**: `chmod +x setup.sh && ./setup.sh`
- **Windows (PowerShell)**: `.\setup.ps1`

Both scripts check tools, initialize `.env` if missing, build `--release --locked`, reuse `scripts/fetch-binaries.sh` (Linux) or `src/media/binaries.rs` runtime downloads (macOS/Windows), run `--check`, and start the bot.

### Prebuilt GitHub Releases & GHCR Images

Tagged releases (`v*`) publish a container image (`ghcr.io/<owner>/<repo>`) and release archives via `.github/workflows/release.yml`.

### Linux VPS with `systemd` (Ubuntu / Debian)

```sh
sudo apt-get update && sudo apt-get install -y build-essential clang libclang-dev cmake pkg-config curl xz-utils
cargo build --release --locked
./target/release/ferrix-beats --check
```

Copy `target/release/ferrix-beats`, `config.toml`, `.env`, and `locales/` into `/opt/ferrix-beats`, install binaries via `sudo ./scripts/fetch-binaries.sh /usr/local/bin`, set `YTDLP_PATH=/usr/local/bin/yt-dlp` and `FFMPEG_PATH=/usr/local/bin/ffmpeg` in `.env`, and run with `systemd` (`ExecStart=/opt/ferrix-beats/ferrix-beats`, `WorkingDirectory=/opt/ferrix-beats`, `EnvironmentFile=/opt/ferrix-beats/.env`).

### Direct run / `tmux` (Linux, macOS, Windows)

Keep `config.toml`, `locales/`, and `.env` in the working directory, run `ferrix-beats --check`, then start `ferrix-beats` (missing `yt-dlp` and `ffmpeg` are downloaded into `./bin` automatically on first run).

### Container PaaS (Heroku, Railway, Render, Fly.io, Koyeb)

Deploy using the included `Dockerfile` as a **Worker / Background Service** (not an HTTP web service, because Ferrix Beats makes outbound MTProto/MongoDB connections and does not bind `$PORT`). Add all `.env.example` variables in your platform dashboard.

## Usage & Commands

1. Add the bot to your group and promote it to admin (manage voice chats, delete messages, and invite users via link so the assistant can auto-join).
2. Start a voice chat and send `/play <song or link>` (or reply to an audio/video file). If invite-link permission is off, add the assistant account manually first.

| Command | What it does |
|---------|--------------|
| `/play`, `/vplay` | Play audio or video |
| `/queue` | Show the queue |
| `/pause`, `/resume`, `/skip`, `/stop` | Playback controls |
| `/seek`, `/seekback` | Jump forward or back |
| `/loop` | Repeat the current song |
| `/playlist` | Save, list, play, and delete playlists (URL/search tracks) |
| `/autoplay` | Play related songs when the queue ends |
| `/language` | Change the chat language |
| `/auth`, `/unauth`, `/authusers` | Let non-admins use admin commands |
| `/ping`, `/start`, `/help` | Latency, welcome, and help |
| `/status`, `/activevc` | System metrics and active chats (owner and sudo) |
| `/broadcast [both\|groups\|users]` | Send a message to chats/users (owner and sudo) |
| `/blacklist`, `/unblacklist` | Block users or chats (owner and sudo) |
| `/addsudo`, `/delsudo`, `/sudolist` | Manage sudo users (owner) |
| `/restart`, `/eval` | In-place restart (owner/sudo) or read-only debug probe (owner, off by default) |

Inline search also works: type your bot's `@username` (for example `@FerrixBeatBot`) and a song name in any chat.

## Contributing & License

Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked` (unit and integration tests live in `src/tests/`) before opening a PR. Licensed under MIT — see [LICENSE](LICENSE).
