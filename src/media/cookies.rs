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

pub const COOKIES_FILE: &str = "cookies.txt";

/// Rewrite Batbin/Pastebin viewer URLs to their raw endpoints.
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

/// Verify downloaded bytes look like Netscape cookie text (not an HTML error page).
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

/// Fetch `cookies.txt` from `COOKIE_URL` into `dest` without logging URL or body.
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

pub(super) fn append_cookie_args(args: &mut Vec<String>, cookies_path: &Path) {
    if cookies_path.is_file() {
        args.push("--cookies".to_string());
        args.push(cookies_path.to_string_lossy().into_owned());
    }
}

/// Variables a child process may inherit. Everything else is removed, notably `BOT_TOKEN`,
/// `API_HASH`, `SESSION_*` and the Mongo URLs: `yt-dlp` and `ffmpeg` parse hostile input and
/// must not be able to read them if a bug in either is exploited.
const CHILD_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LD_LIBRARY_PATH",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    // Windows cannot start a process without these.
    "SystemRoot",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PATHEXT",
    "COMSPEC",
];

/// Start `cmd` with an empty environment plus [`CHILD_ENV_ALLOWLIST`].
pub(crate) fn scrub_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in CHILD_ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
}

pub(crate) async fn run_command_timeout(
    cmd: &mut Command,
    limit: Duration,
    label: &str,
) -> AppResult<std::process::Output> {
    scrub_env(cmd);
    cmd.kill_on_drop(true);
    let child = cmd.spawn()?;
    timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| AppError::Timeout(format!("{label} process timed out")))?
        .map_err(AppError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pastebin_viewer_urls_become_raw_urls() {
        let url = Url::parse("https://pastebin.com/AbC123").unwrap();
        assert_eq!(
            normalize_cookie_url(&url).as_str(),
            "https://pastebin.com/raw/AbC123"
        );
        let already_raw = Url::parse("https://pastebin.com/raw/AbC123").unwrap();
        assert_eq!(normalize_cookie_url(&already_raw), already_raw);
        let other = Url::parse("https://example.com/cookies.txt").unwrap();
        assert_eq!(normalize_cookie_url(&other), other);
    }

    #[test]
    fn netscape_validation_rejects_html_and_junk() {
        assert!(validate_netscape_cookies(b"# Netscape HTTP Cookie File\n").is_ok());
        assert!(validate_netscape_cookies(b".a.com\tTRUE\t/\tTRUE\t0\tn\tv\n").is_ok());
        assert!(validate_netscape_cookies(b"<html>nope</html>").is_err());
        assert!(validate_netscape_cookies(b"just some text").is_err());
        assert!(validate_netscape_cookies(&[0xff, 0xfe]).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn child_processes_do_not_inherit_secrets() {
        std::env::set_var("FX_TEST_SECRET_TOKEN", "hunter2");
        let mut cmd = Command::new("env");
        cmd.stdout(std::process::Stdio::piped());
        let out = run_command_timeout(&mut cmd, Duration::from_secs(5), "env")
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains("FX_TEST_SECRET_TOKEN"), "{text}");
        assert!(text.contains("PATH="), "allowlisted variables must survive");
    }
}
