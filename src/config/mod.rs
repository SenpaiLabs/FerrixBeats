// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

mod env;
mod ui;
pub mod validate;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{AppError, AppResult};

/// Image asset location from a local path or validated HTTP(S) URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaSource {
    Local(PathBuf),
    Url(url::Url),
}

impl MediaSource {
    /// Return the underlying local path when this source points to disk.
    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::Local(p) => Some(p.as_path()),
            Self::Url(_) => None,
        }
    }
}

/// UI links and optional image paths/URLs configured under `[ui]` or `.env`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiConfig {
    /// Optional support channel link or `@username` (`SUPPORT_CHANNEL`).
    pub support_channel: String,
    /// Optional support group link or `@username` (`SUPPORT_CHAT`).
    pub support_chat: String,
    /// Optional repository URL for the Source Code button (hidden when empty).
    pub source_code: String,
    /// Optional `/start` banner image (`START_IMG_URL` / `ui.start_image`).
    pub start_image: Option<MediaSource>,
    /// Optional `/ping` banner image (`PING_IMG_URL` / `ui.ping_image`).
    pub ping_image: Option<MediaSource>,
    /// Optional fallback thumbnail image (`DEFAULT_THUMB_URL` / `ui.default_thumb`).
    pub default_thumb: Option<MediaSource>,
}

/// Non-secret diagnostic item returned by config validation for startup `--check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    pub key: String,
    pub message: String,
    pub fix_hint: String,
}

/// Validated runtime configuration loaded once at startup from `.env` and `config.toml`.
#[derive(Clone)]
pub struct Config {
    pub api_id: i32,
    pub api_hash: String,
    pub bot_token: String,
    pub sessions: Vec<String>,
    pub mongo_url: String,
    pub song_mongo_url: String,
    pub logger_id: i64,
    pub storage_id: i64,
    pub owner_id: i64,
    pub cookie_url: Option<url::Url>,
    pub ytdlp_path: Option<PathBuf>,
    pub ffmpeg_path: Option<PathBuf>,
    pub ytdlp_concurrency: usize,
    pub duration_limit_secs: u64,
    pub queue_limit: usize,
    pub playlist_limit: usize,
    pub auto_leave: bool,
    pub auto_leave_after_secs: u64,
    pub auto_end: bool,
    pub video_play: bool,
    pub thumbnail_gen: bool,
    pub default_lang: String,
    pub downloads_dir: PathBuf,
    pub enable_eval: bool,
    pub ui: UiConfig,
}

// Redact credentials and URIs so Debug formatting cannot leak secrets to logs.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("api_id", &self.api_id)
            .field("api_hash", &"[REDACTED]")
            .field("bot_token", &"[REDACTED]")
            .field("session_count", &self.sessions.len())
            .field("mongo_url", &"[REDACTED]")
            .field("song_mongo_url", &"[REDACTED]")
            .field("logger_id", &self.logger_id)
            .field("storage_id", &self.storage_id)
            .field("owner_id", &self.owner_id)
            .field("has_cookie_url", &self.cookie_url.is_some())
            .field("ytdlp_path", &self.ytdlp_path)
            .field("ffmpeg_path", &self.ffmpeg_path)
            .field("ytdlp_concurrency", &self.ytdlp_concurrency)
            .field("duration_limit_secs", &self.duration_limit_secs)
            .field("queue_limit", &self.queue_limit)
            .field("playlist_limit", &self.playlist_limit)
            .field("auto_leave", &self.auto_leave)
            .field("auto_leave_after_secs", &self.auto_leave_after_secs)
            .field("auto_end", &self.auto_end)
            .field("video_play", &self.video_play)
            .field("thumbnail_gen", &self.thumbnail_gen)
            .field("default_lang", &self.default_lang)
            .field("downloads_dir", &self.downloads_dir)
            .field("enable_eval", &self.enable_eval)
            .field("ui", &self.ui)
            .finish()
    }
}

impl Config {
    /// Load `.env` (if present) and `config.toml`, then validate every field.
    pub fn load(toml_path: &Path) -> AppResult<Self> {
        let _ = dotenvy::dotenv();
        let raw_toml = fs::read_to_string(toml_path).map_err(|err| {
            AppError::config(
                toml_path.display().to_string(),
                format!("cannot read config file: {err}"),
            )
        })?;
        Self::from_sources(|key| std::env::var(key).ok(), &raw_toml)
    }

    /// Build and validate configuration from an env lookup closure and TOML content.
    pub fn from_sources<F>(get_env: F, raw_toml: &str) -> AppResult<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let (res, warnings) = validate::build_from_sources(&get_env, raw_toml);
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        match res {
            Ok(cfg) => Ok(cfg),
            Err(issues) => match issues.first() {
                Some(first) => Err(AppError::config(&first.key, &first.message)),
                None => Err(AppError::config("config", "invalid configuration")),
            },
        }
    }

    /// Validate all env and TOML keys at once without failing fast, returning warnings and issues.
    pub fn diagnose_sources<F>(
        get_env: F,
        raw_toml: &str,
    ) -> (Option<Self>, Vec<String>, Vec<ConfigIssue>)
    where
        F: Fn(&str) -> Option<String>,
    {
        let (res, warnings) = validate::build_from_sources(&get_env, raw_toml);
        match res {
            Ok(cfg) => (Some(cfg), warnings, Vec::new()),
            Err(issues) => (None, warnings, issues),
        }
    }
}
