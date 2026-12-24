// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::PathBuf;

use serde::Deserialize;

use crate::config::env::{issue, parse_env_vars, ValidatedEnv};
use crate::config::ui::{resolve_ui, LegacyUiFields, RawUiConfig};
use crate::config::{Config, ConfigIssue, UiConfig};

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTomlConfig {
    duration_limit_secs: u64,
    queue_limit: usize,
    playlist_limit: usize,
    user_cooldown_secs: u64,
    max_download_mb: u64,
    min_free_disk_mb: u64,
    auto_leave: bool,
    auto_leave_after_secs: u64,
    auto_end: bool,
    video_play: bool,
    thumbnail_gen: bool,
    default_lang: String,
    downloads_dir: String,
    enable_eval: bool,
    ui: RawUiConfig,
    // Legacy top-level keys retained for backward compatibility with deprecation warnings.
    support_channel: Option<String>,
    support_chat: Option<String>,
    default_thumb: Option<String>,
    start_image: Option<String>,
}

impl Default for RawTomlConfig {
    fn default() -> Self {
        Self {
            duration_limit_secs: 3600,
            queue_limit: 50,
            playlist_limit: 20,
            user_cooldown_secs: 3,
            max_download_mb: 300,
            min_free_disk_mb: 1024,
            auto_leave: true,
            auto_leave_after_secs: 3600,
            auto_end: true,
            video_play: true,
            thumbnail_gen: true,
            default_lang: "en".to_string(),
            downloads_dir: "downloads".to_string(),
            enable_eval: false,
            ui: RawUiConfig::default(),
            support_channel: None,
            support_chat: None,
            default_thumb: None,
            start_image: None,
        }
    }
}

pub(super) fn build_from_sources<F>(
    get_env: &F,
    raw_toml: &str,
) -> (Result<Config, Vec<ConfigIssue>>, Vec<String>)
where
    F: Fn(&str) -> Option<String>,
{
    let mut issues = Vec::new();
    let mut warnings = Vec::new();
    let env_opt = parse_env_vars(get_env, &mut issues);

    let parsed = match toml::from_str::<RawTomlConfig>(raw_toml) {
        Ok(p) => Some(p),
        Err(err) => {
            issues.push(issue(
                "config.toml",
                format!("TOML parse error: {err}"),
                "Fix the syntax or unknown keys in config.toml.",
            ));
            None
        }
    };

    let cfg_opt = parsed.and_then(|raw| {
        validate_toml_limits(&raw, &mut issues);
        let legacy = LegacyUiFields {
            support_channel: raw.support_channel.as_deref(),
            support_chat: raw.support_chat.as_deref(),
            default_thumb: raw.default_thumb.as_deref(),
            start_image: raw.start_image.as_deref(),
        };
        let ui = resolve_ui(get_env, &raw.ui, legacy, &mut issues, &mut warnings);
        let env = env_opt?;
        if !issues.is_empty() {
            return None;
        }
        Some(assemble_config(env, raw, ui))
    });

    match cfg_opt {
        Some(cfg) if issues.is_empty() => (Ok(cfg), warnings),
        _ => (Err(issues), warnings),
    }
}

fn assemble_config(env: ValidatedEnv, raw: RawTomlConfig, ui: UiConfig) -> Config {
    Config {
        api_id: env.api_id,
        api_hash: env.api_hash,
        bot_token: env.bot_token,
        sessions: env.sessions,
        mongo_url: env.mongo_url,
        song_mongo_url: env.song_mongo_url,
        logger_id: env.logger_id,
        storage_id: env.storage_id,
        owner_id: env.owner_id,
        cookie_url: env.cookie_url,
        ytdlp_path: env.ytdlp_path,
        ffmpeg_path: env.ffmpeg_path,
        ytdlp_concurrency: env.ytdlp_concurrency,
        duration_limit_secs: raw.duration_limit_secs,
        queue_limit: raw.queue_limit,
        playlist_limit: raw.playlist_limit,
        user_cooldown_secs: raw.user_cooldown_secs,
        max_download_mb: raw.max_download_mb,
        min_free_disk_mb: raw.min_free_disk_mb,
        auto_leave: raw.auto_leave,
        auto_leave_after_secs: raw.auto_leave_after_secs,
        auto_end: raw.auto_end,
        video_play: raw.video_play,
        thumbnail_gen: raw.thumbnail_gen,
        default_lang: raw.default_lang.trim().to_string(),
        downloads_dir: PathBuf::from(raw.downloads_dir.trim()),
        enable_eval: raw.enable_eval,
        ui,
    }
}

fn validate_toml_limits(raw: &RawTomlConfig, issues: &mut Vec<ConfigIssue>) {
    for (key, val) in [
        ("duration_limit_secs", raw.duration_limit_secs),
        ("queue_limit", raw.queue_limit as u64),
        ("playlist_limit", raw.playlist_limit as u64),
        ("max_download_mb", raw.max_download_mb),
    ] {
        if val == 0 {
            issues.push(issue(
                key,
                "must be greater than 0",
                format!("Set {key} >= 1 in config.toml."),
            ));
        }
    }
    if raw.auto_leave && raw.auto_leave_after_secs == 0 {
        issues.push(issue(
            "auto_leave_after_secs",
            "must be greater than 0 when auto_leave is true",
            "Increase auto_leave_after_secs or set auto_leave = false.",
        ));
    }
    for (key, val, hint) in [
        ("default_lang", &raw.default_lang, "en"),
        ("downloads_dir", &raw.downloads_dir, "downloads"),
    ] {
        if val.trim().is_empty() {
            issues.push(issue(
                key,
                "must not be empty",
                format!("Set {key} = \"{hint}\" in config.toml."),
            ));
        }
    }
}
