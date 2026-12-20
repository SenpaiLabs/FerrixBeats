// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;
use std::time::Duration;

use reqwest::Client as HttpClient;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::info;
use url::Url;

use crate::error::{AppError, AppResult};
use crate::media::files::{read_bounded_bytes, write_private_file};

/// Default path for `yt-dlp` Netscape cookies file.
pub const COOKIES_FILE: &str = "cookies.txt";

/// Rewrite known paste viewer URLs (Batbin/Pastebin) to their raw text endpoints.
pub fn normalize_cookie_url(url: &Url) -> Url {
    let mut normalized = url.clone();
    let host = normalized.host_str().unwrap_or("").to_ascii_lowercase();
    if matches!(
        host.as_str(),
        "batbin.me" | "pastebin.com" | "www.pastebin.com"
    ) {
        let trimmed = normalized.path().trim_matches('/');
        if !trimmed.is_empty() && !trimmed.contains('/') {
            normalized.set_path(&format!("/raw/{trimmed}"));
        }
    }
    normalized
}

/// Validate that downloaded cookie bytes look like Netscape cookie text rather than an HTML page.
pub fn validate_netscape_cookies(bytes: &[u8]) -> AppResult<()> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| AppError::Media("COOKIE_URL response is not valid UTF-8 text".to_string()))?;
    let trimmed = text.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        return Err(AppError::Media(
            "COOKIE_URL returned HTML instead of a raw Netscape cookies file".to_string(),
        ));
    }
    let has_cookie_syntax = text.lines().any(|line| {
        let l = line.trim();
        l.contains("Netscape HTTP Cookie File")
            || l.contains("HTTP Cookie File")
            || (!l.is_empty() && !l.starts_with('#') && l.split('\t').count() >= 7)
    });
    if !has_cookie_syntax {
        return Err(AppError::Media(
            "COOKIE_URL did not contain valid Netscape cookie entries".to_string(),
        ));
    }
    Ok(())
}

/// Download `cookies.txt` from `COOKIE_URL` into `dest` when configured, never logging URL or body.
pub async fn refresh_cookies(
    cookie_url: Option<&Url>,
    http: &HttpClient,
    dest: &Path,
) -> AppResult<bool> {
    let Some(url) = cookie_url else {
        return Ok(false);
    };
    let raw_url = normalize_cookie_url(url);
    let resp = http
        .get(raw_url.as_str())
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?;
    let bytes = read_bounded_bytes(resp, 1_048_576, "cookies file").await?;
    validate_netscape_cookies(&bytes)?;
    let dest_owned = dest.to_path_buf();
    let len = bytes.len();
    tokio::task::spawn_blocking(move || write_private_file(&dest_owned, &bytes))
        .await
        .map_err(|e| AppError::Media(format!("cookies write task failed: {e}")))??;
    info!(bytes = len, "Refreshed yt-dlp cookies file");
    Ok(true)
}

/// Append `--cookies <path>` args when a cookies file exists.
pub(super) fn append_cookie_args(args: &mut Vec<String>, cookies_path: &Path) {
    if cookies_path.is_file() {
        args.push("--cookies".to_string());
        args.push(cookies_path.to_string_lossy().into_owned());
    }
}

/// Run a `Command` with discrete args, timeout, and `kill_on_drop`.
pub(crate) async fn run_command_timeout(
    cmd: &mut Command,
    limit: Duration,
    label: &str,
) -> AppResult<std::process::Output> {
    cmd.kill_on_drop(true);
    let child = cmd.spawn()?;
    timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| AppError::Timeout(format!("{label} process timed out")))?
        .map_err(AppError::from)
}
