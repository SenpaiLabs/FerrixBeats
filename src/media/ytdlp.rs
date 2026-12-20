// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::process::Command;
use url::Url;

use crate::contracts::TrackCandidate;
use crate::error::{AppError, AppResult};
use crate::media::cookies::{append_cookie_args, run_command_timeout};
use crate::media::files::{next_unique_suffix, safe_file_stem};

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_QUERY_LEN: usize = 300;

/// Normalize a user query or URL into a safe `yt-dlp` target string without shell interpolation.
pub fn normalize_target(query_or_url: &str, max_results: usize) -> AppResult<String> {
    let trimmed = query_or_url.trim();
    if trimmed.is_empty() {
        return Err(AppError::Media("empty track query".to_string()));
    }
    if trimmed.len() > MAX_QUERY_LEN {
        return Err(AppError::LimitExceeded(format!(
            "Query exceeds maximum length of {MAX_QUERY_LEN} characters."
        )));
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        return validate_public_url(&parsed, resolve_host_ips);
    }
    Ok(format!("ytsearch{max_results}:{trimmed}"))
}

fn resolve_host_ips(host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
    Ok((host, port)
        .to_socket_addrs()?
        .map(|addr| addr.ip())
        .collect())
}

pub(crate) fn validate_public_url<F>(parsed: &Url, resolve: F) -> AppResult<String>
where
    F: FnOnce(&str, u16) -> std::io::Result<Vec<IpAddr>>,
{
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(AppError::Media(
            "only http/https URLs are supported".to_string(),
        ));
    }
    let Some(host) = parsed.host() else {
        return Err(AppError::Media("URL missing host".to_string()));
    };
    match host {
        url::Host::Ipv4(v4) => {
            if is_blocked_ipv4(v4) {
                return Err(AppError::Media(
                    "local or private URLs are not allowed".to_string(),
                ));
            }
        }
        url::Host::Ipv6(v6) => {
            if is_blocked_ip(IpAddr::V6(v6)) {
                return Err(AppError::Media(
                    "local or private URLs are not allowed".to_string(),
                ));
            }
        }
        url::Host::Domain(domain) => {
            let clean = domain.trim_end_matches('.');
            if clean.is_empty()
                || clean.eq_ignore_ascii_case("localhost")
                || clean.to_ascii_lowercase().ends_with(".localhost")
            {
                return Err(AppError::Media(
                    "local or private URLs are not allowed".to_string(),
                ));
            }
            if let Ok(ip) = clean.parse::<IpAddr>() {
                if is_blocked_ip(ip) {
                    return Err(AppError::Media(
                        "local or private URLs are not allowed".to_string(),
                    ));
                }
            }
            let port = parsed.port_or_known_default().unwrap_or(80);
            if let Ok(addrs) = resolve(clean, port) {
                if addrs.into_iter().any(is_blocked_ip) {
                    return Err(AppError::Media(
                        "local or private URLs are not allowed".to_string(),
                    ));
                }
            }
        }
    }
    Ok(parsed.to_string())
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.octets()[0] == 0
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_blocked_ipv4(v4);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

async fn run_ytdlp(ytdlp_bin: &Path, args: &[String], limit: Duration) -> AppResult<String> {
    // Pass discrete argv elements with kill_on_drop(true) to prevent command injection and zombies.
    let mut cmd = Command::new(ytdlp_bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = run_command_timeout(&mut cmd, limit, "yt-dlp").await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Media(format!(
            "yt-dlp failed: {}",
            extract_ytdlp_error(&stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn extract_ytdlp_error(stderr: &str) -> String {
    let error_lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("ERROR:"))
        .collect();
    let chosen = if !error_lines.is_empty() {
        error_lines.join(" | ")
    } else {
        stderr
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .to_string()
    };
    chosen.chars().take(240).collect()
}

/// Search or resolve metadata for up to `limit` tracks without downloading media files.
pub async fn search_tracks(
    ytdlp_bin: &Path,
    query_or_url: &str,
    limit: usize,
    cookies_path: &Path,
) -> AppResult<Vec<TrackCandidate>> {
    let target = normalize_target(query_or_url, limit.max(1))?;
    let mut args = vec![
        "--dump-single-json".to_string(),
        "--flat-playlist".to_string(),
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
    ];
    append_cookie_args(&mut args, cookies_path);
    args.push("--".to_string());
    args.push(target);

    let stdout = run_ytdlp(ytdlp_bin, &args, PROBE_TIMEOUT).await?;
    parse_ytdlp_candidates(&stdout)
}

/// Probe metadata for the single best matching track.
pub async fn probe_track(
    ytdlp_bin: &Path,
    query_or_url: &str,
    cookies_path: &Path,
) -> AppResult<TrackCandidate> {
    let results = search_tracks(ytdlp_bin, query_or_url, 1, cookies_path).await?;
    results
        .into_iter()
        .next()
        .ok_or_else(|| AppError::Media("no matching track found".to_string()))
}

pub(crate) fn build_download_args(
    ffmpeg_bin: &Path,
    candidate: &TrackCandidate,
    template: &Path,
    is_video: bool,
    cookies_path: &Path,
) -> AppResult<Vec<String>> {
    let format_spec = if is_video {
        "bestvideo[height<=720]+bestaudio/best[height<=720]/best"
    } else {
        "bestaudio[ext=opus]/bestaudio[ext=webm]/bestaudio[ext=m4a]/bestaudio"
    };

    let safe_url = Url::parse(&candidate.webpage_url)
        .map_err(|_| AppError::Media("invalid track webpage URL".to_string()))
        .and_then(|u| validate_public_url(&u, resolve_host_ips))?;

    let mut args = vec![
        "--no-playlist".to_string(),
        "--no-warnings".to_string(),
        "--print".to_string(),
        "after_move:filepath".to_string(),
        "-f".to_string(),
        format_spec.to_string(),
        "-o".to_string(),
        template.to_string_lossy().into_owned(),
    ];
    if !ffmpeg_bin.as_os_str().is_empty()
        && (ffmpeg_bin.components().count() > 1 || ffmpeg_bin.is_file())
    {
        args.push("--ffmpeg-location".to_string());
        args.push(ffmpeg_bin.to_string_lossy().into_owned());
    }
    append_cookie_args(&mut args, cookies_path);
    args.push("--".to_string());
    args.push(safe_url);
    Ok(args)
}

struct DownloadPrefixGuard {
    dir: PathBuf,
    prefix_dot: String,
    disarmed: bool,
}

impl DownloadPrefixGuard {
    fn new(dir: PathBuf, prefix_dot: String) -> Self {
        Self {
            dir,
            prefix_dot,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for DownloadPrefixGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&self.prefix_dot)
                {
                    let path = entry.path();
                    if path.is_dir() {
                        let _ = std::fs::remove_dir_all(&path);
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }
}

/// Download best audio (`webm`/`opus`/`m4a`) or video into `downloads_dir` and return the file path.
pub async fn download_track(
    ytdlp_bin: &Path,
    ffmpeg_bin: &Path,
    candidate: &TrackCandidate,
    downloads_dir: &Path,
    is_video: bool,
    cookies_path: &Path,
) -> AppResult<PathBuf> {
    download_track_with_timeout(
        ytdlp_bin,
        ffmpeg_bin,
        candidate,
        downloads_dir,
        is_video,
        cookies_path,
        DOWNLOAD_TIMEOUT,
    )
    .await
}

pub(crate) async fn download_track_with_timeout(
    ytdlp_bin: &Path,
    ffmpeg_bin: &Path,
    candidate: &TrackCandidate,
    downloads_dir: &Path,
    is_video: bool,
    cookies_path: &Path,
    limit: Duration,
) -> AppResult<PathBuf> {
    let stem = safe_file_stem(&candidate.video_id);
    let suffix = if is_video { "v" } else { "a" };
    let prefix = format!("{stem}_{suffix}_{}", next_unique_suffix());
    let template = downloads_dir.join(format!("{prefix}.%(ext)s"));
    let args = build_download_args(ffmpeg_bin, candidate, &template, is_video, cookies_path)?;
    let mut partial_guard =
        DownloadPrefixGuard::new(downloads_dir.to_path_buf(), format!("{prefix}."));

    let stdout = run_ytdlp(ytdlp_bin, &args, limit).await?;
    let line = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| AppError::Media("yt-dlp did not print output filepath".to_string()))?;
    let path = PathBuf::from(line.trim());
    if !path.is_file() {
        return Err(AppError::Media(format!(
            "downloaded file missing at `{}`",
            path.display()
        )));
    }
    partial_guard.disarm();
    Ok(path)
}

#[derive(Debug, Deserialize)]
struct RawYtdlpOutput {
    id: Option<String>,
    title: Option<String>,
    duration: Option<f64>,
    is_live: Option<bool>,
    thumbnail: Option<String>,
    webpage_url: Option<String>,
    url: Option<String>,
    entries: Option<Vec<RawYtdlpOutput>>,
}

impl RawYtdlpOutput {
    fn into_candidate(self) -> Option<TrackCandidate> {
        if self.is_live == Some(true) {
            return None;
        }
        let video_id = self.id.filter(|s| !s.trim().is_empty())?;
        let duration_secs = self
            .duration
            .filter(|d| d.is_finite() && *d >= 0.0)
            .map(|d| d.round() as u64)?;
        let title = self
            .title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| video_id.clone());
        let webpage_url = self
            .webpage_url
            .or(self.url)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={video_id}"));
        let thumbnail_url = self.thumbnail.filter(|s| !s.trim().is_empty());

        Some(TrackCandidate {
            video_id,
            title,
            duration_secs,
            thumbnail_url,
            webpage_url,
        })
    }
}

/// Parse `yt-dlp --dump-single-json` output (single entry or `entries` search list) into candidates.
pub fn parse_ytdlp_candidates(raw_json: &str) -> AppResult<Vec<TrackCandidate>> {
    let parsed: RawYtdlpOutput = serde_json::from_str(raw_json)?;
    if let Some(entries) = parsed.entries {
        let candidates: Vec<TrackCandidate> = entries
            .into_iter()
            .filter_map(RawYtdlpOutput::into_candidate)
            .collect();
        if candidates.is_empty() {
            return Err(AppError::Media("no playable results found".to_string()));
        }
        return Ok(candidates);
    }

    parsed.into_candidate().map(|c| vec![c]).ok_or_else(|| {
        AppError::Media("yt-dlp JSON missing playable duration or is live".to_string())
    })
}
