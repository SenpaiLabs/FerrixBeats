// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::PathBuf;

use serde::Deserialize;

use crate::config::env::{non_empty, validate_http_url};
use crate::config::{ConfigIssue, MediaSource, UiConfig};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawUiConfig {
    pub support_channel: String,
    pub support_chat: String,
    pub source_code: String,
    pub start_image: String,
    pub ping_image: String,
    pub default_thumb: String,
}

pub(super) struct LegacyUiFields<'a> {
    pub support_channel: Option<&'a str>,
    pub support_chat: Option<&'a str>,
    pub default_thumb: Option<&'a str>,
    pub start_image: Option<&'a str>,
}

pub(super) fn resolve_ui<F>(
    get_env: &F,
    raw: &RawUiConfig,
    legacy: LegacyUiFields<'_>,
    issues: &mut Vec<ConfigIssue>,
    warnings: &mut Vec<String>,
) -> UiConfig
where
    F: Fn(&str) -> Option<String>,
{
    let support_channel = pick_ui(
        "support_channel",
        non_empty(get_env, "SUPPORT_CHANNEL").as_deref(),
        &raw.support_channel,
        legacy.support_channel,
        warnings,
    );
    let support_chat = pick_ui(
        "support_chat",
        non_empty(get_env, "SUPPORT_CHAT").as_deref(),
        &raw.support_chat,
        legacy.support_chat,
        warnings,
    );
    let source_code = raw.source_code.trim().to_string();
    let raw_thumb = pick_ui(
        "default_thumb",
        non_empty(get_env, "DEFAULT_THUMB_URL").as_deref(),
        &raw.default_thumb,
        legacy.default_thumb,
        warnings,
    );
    let raw_start = pick_ui(
        "start_image",
        non_empty(get_env, "START_IMG_URL").as_deref(),
        &raw.start_image,
        legacy.start_image,
        warnings,
    );
    let raw_ping = pick_ui(
        "ping_image",
        non_empty(get_env, "PING_IMG_URL").as_deref(),
        &raw.ping_image,
        None,
        warnings,
    );

    validate_support_link("ui.support_channel", &support_channel, issues);
    validate_support_link("ui.support_chat", &support_chat, issues);
    if !source_code.is_empty() {
        validate_http_url(
            "ui.source_code",
            &source_code,
            "Set ui.source_code to an http(s):// repository URL or leave empty.",
            issues,
        );
    }

    let default_thumb = resolve_image("ui.default_thumb", &raw_thumb, None, issues, warnings);
    let start_image = resolve_image(
        "ui.start_image",
        &raw_start,
        default_thumb.as_ref(),
        issues,
        warnings,
    );
    let ping_image = resolve_image("ui.ping_image", &raw_ping, None, issues, warnings);

    UiConfig {
        support_channel,
        support_chat,
        source_code,
        start_image,
        ping_image,
        default_thumb,
    }
}

fn pick_ui(
    name: &str,
    env_val: Option<&str>,
    new_val: &str,
    legacy_val: Option<&str>,
    warnings: &mut Vec<String>,
) -> String {
    if let Some(old) = legacy_val {
        warnings.push(format!(
            "Deprecated top-level key `{name}` in config.toml; move it under [ui] as `ui.{name}`."
        ));
        if let Some(env_override) = env_val {
            return env_override.to_string();
        }
        let trimmed = new_val.trim();
        return if trimmed.is_empty() {
            old.trim().to_string()
        } else {
            trimmed.to_string()
        };
    }
    env_val.map_or_else(|| new_val.trim().to_string(), str::to_string)
}

fn resolve_image(
    key: &str,
    raw: &str,
    fallback: Option<&MediaSource>,
    issues: &mut Vec<ConfigIssue>,
    warnings: &mut Vec<String>,
) -> Option<MediaSource> {
    if raw.is_empty() {
        return None;
    }
    if raw.contains("://") {
        let fix = format!("Set {key} to a valid local image file or http(s):// URL.");
        return validate_http_url(key, raw, &fix, issues)
            .map(MediaSource::Url)
            .or_else(|| fallback.cloned());
    }
    let path = PathBuf::from(raw);
    if path.is_file() {
        return Some(MediaSource::Local(path));
    }
    let target = if fallback.is_some() {
        "ui.default_thumb"
    } else {
        "text-only messages"
    };
    warnings.push(format!(
        "Missing image for `{key}` at `{}`; falling back to {target}.",
        path.display()
    ));
    fallback.cloned()
}

fn validate_support_link(key: &str, raw: &str, issues: &mut Vec<ConfigIssue>) {
    if raw.is_empty() || raw.starts_with('@') {
        return;
    }
    let _ = validate_http_url(
        key,
        raw,
        "Use @username or an http(s)://t.me/... link in config.toml.",
        issues,
    );
}
