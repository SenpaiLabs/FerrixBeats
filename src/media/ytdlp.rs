// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::{Semaphore, SemaphorePermit};
use url::Url;

use crate::config::Config;
use crate::contracts::TrackCandidate;
use crate::error::{AppError, AppResult};
use crate::media::cookies::{append_cookie_args, run_command_timeout};
use crate::media::files::{next_unique_suffix, safe_file_stem};

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_QUERY_LEN: usize = 300;
/// How long a command waits for a free yt-dlp slot before the bot answers "busy".
const SLOT_WAIT: Duration = Duration::from_secs(15);
/// A slow or hostile DNS server may hold a lookup for this long, no longer.
const DNS_TIMEOUT: Duration = Duration::from_secs(3);
/// Limits for one download, all but the timeout taken from `config.toml`.
#[derive(Debug, Clone, Copy)]
pub struct DownloadLimits {
    /// Passed to yt-dlp as `--max-filesize`; yt-dlp enforces it when the size is known up front.
    pub max_filesize_mb: u64,
    /// Refuse to start a download when the disk has less free space than this (`0` = no check).
    pub min_free_disk_mb: u64,
    pub timeout: Duration,
}

impl DownloadLimits {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            max_filesize_mb: cfg.max_download_mb,
            min_free_disk_mb: cfg.min_free_disk_mb,
            timeout: DOWNLOAD_TIMEOUT,
        }
    }
}

/// Only sites with their own yt-dlp extractor are allowed. The generic extractor follows
/// redirects and fetches any URL, which would bypass the private-address check.
const EXTRACTOR_ARGS: [&str; 2] = ["--use-extractors", "default,-generic"];

/// Wait for one of the yt-dlp slots, but not forever: a busy bot says so instead of hanging.
pub async fn acquire_ytdlp_slot(slots: &Semaphore) -> AppResult<SemaphorePermit<'_>> {
    match tokio::time::timeout(SLOT_WAIT, slots.acquire()).await {
        Ok(permit) => permit.map_err(|_| AppError::Media("yt-dlp limiter closed".to_string())),
        Err(_) => Err(AppError::LimitExceeded(
            "The bot is busy right now. Try again in a moment.".to_string(),
        )),
    }
}

/// Normalize a query or URL into a safe `yt-dlp` target (no shell interpolation).
pub async fn normalize_target(query_or_url: &str, max_results: usize) -> AppResult<String> {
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
        return validate_public_url(&parsed).await;
    }
    Ok(format!("ytsearch{max_results}:{trimmed}"))
}

/// Look up `host` without blocking a runtime thread, giving up after [`DNS_TIMEOUT`].
async fn resolve_host_ips(host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
    let lookup = tokio::net::lookup_host((host, port));
    let addrs = tokio::time::timeout(DNS_TIMEOUT, lookup)
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "DNS lookup timed out"))??;
    Ok(addrs.map(|addr| addr.ip()).collect())
}

fn blocked() -> AppError {
    AppError::Media("local or private URLs are not allowed".to_string())
}

/// `Ok(None)` (nothing left to resolve) unless the address is blocked.
fn ok_unless(is_blocked: bool) -> AppResult<Option<(String, u16)>> {
    if is_blocked {
        Err(blocked())
    } else {
        Ok(None)
    }
}

/// Checks that need no network. Returns `(host, port)` when the host is a domain name that
/// still has to be resolved.
fn check_url_shape(parsed: &Url) -> AppResult<Option<(String, u16)>> {
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(AppError::Media(
            "only http/https URLs are supported".to_string(),
        ));
    }
    let Some(host) = parsed.host() else {
        return Err(AppError::Media("URL missing host".to_string()));
    };
    match host {
        url::Host::Ipv4(v4) => ok_unless(is_blocked_ipv4(v4)),
        url::Host::Ipv6(v6) => ok_unless(is_blocked_ip(IpAddr::V6(v6))),
        url::Host::Domain(domain) => {
            let clean = domain.trim_end_matches('.');
            if clean.is_empty()
                || clean.eq_ignore_ascii_case("localhost")
                || clean.to_ascii_lowercase().ends_with(".localhost")
            {
                return Err(blocked());
            }
            if let Ok(ip) = clean.parse::<IpAddr>() {
                return ok_unless(is_blocked_ip(ip));
            }
            let port = parsed.port_or_known_default().unwrap_or(80);
            Ok(Some((clean.to_string(), port)))
        }
    }
}

/// Reject a lookup that returned nothing or any blocked address.
fn check_resolved(ips: &[IpAddr]) -> AppResult<()> {
    if ips.is_empty() {
        return Err(AppError::Media(
            "could not resolve the link's host".to_string(),
        ));
    }
    if ips.iter().copied().any(is_blocked_ip) {
        return Err(blocked());
    }
    Ok(())
}

/// Allow only public http(s) URLs. A failed or timed-out lookup is a refusal, not a pass.
pub(crate) async fn validate_public_url(parsed: &Url) -> AppResult<String> {
    if let Some((host, port)) = check_url_shape(parsed)? {
        let ips = resolve_host_ips(&host, port)
            .await
            .map_err(|_| AppError::Media("could not resolve the link's host".to_string()))?;
        check_resolved(&ips)?;
    }
    Ok(parsed.to_string())
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        // 100.64.0.0/10 carrier-grade NAT; Alibaba Cloud metadata is 100.100.100.200.
        || (a == 100 && (b & 0xC0) == 64)
        // 192.0.0.0/24 IETF protocol assignments.
        || (a == 192 && b == 0 && c == 0)
        // 198.18.0.0/15 benchmarking.
        || (a == 198 && (b & 0xFE) == 18)
        // 240.0.0.0/4 reserved, includes the broadcast address.
        || a >= 240
}

/// IPv4 address carried inside a NAT64 (`64:ff9b::/96`) or 6to4 (`2002::/16`) IPv6 address.
fn embedded_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = v6.segments();
    let nat64 = s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0; 4];
    let (hi, lo) = match (nat64, s[0] == 0x2002) {
        (true, _) => (s[6], s[7]),
        (_, true) => (s[1], s[2]),
        _ => return None,
    };
    let [a, b] = hi.to_be_bytes();
    let [c, d] = lo.to_be_bytes();
    Some(Ipv4Addr::new(a, b, c, d))
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6
                .to_ipv4_mapped()
                .or_else(|| v6.to_ipv4())
                .or_else(|| embedded_ipv4(v6))
            {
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
    // Discrete argv + kill_on_drop avoids command injection and zombie children.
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

/// Search/resolve metadata for up to `limit` tracks without downloading media.
pub async fn search_tracks(
    ytdlp_bin: &Path,
    query_or_url: &str,
    limit: usize,
    cookies_path: &Path,
) -> AppResult<Vec<TrackCandidate>> {
    let target = normalize_target(query_or_url, limit.max(1)).await?;
    let mut args = vec![
        "--dump-single-json".to_string(),
        "--flat-playlist".to_string(),
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
    ];
    args.extend(EXTRACTOR_ARGS.map(String::from));
    append_cookie_args(&mut args, cookies_path);
    args.push("--".to_string());
    args.push(target);

    let stdout = run_ytdlp(ytdlp_bin, &args, PROBE_TIMEOUT).await?;
    parse_ytdlp_candidates(&stdout)
}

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

pub(crate) async fn build_download_args(
    ffmpeg_bin: &Path,
    candidate: &TrackCandidate,
    template: &Path,
    is_video: bool,
    cookies_path: &Path,
    max_filesize_mb: u64,
) -> AppResult<Vec<String>> {
    let format_spec = if is_video {
        "bestvideo[height<=720]+bestaudio/best[height<=720]/best"
    } else {
        "bestaudio[ext=opus]/bestaudio[ext=webm]/bestaudio[ext=m4a]/bestaudio"
    };

    let parsed = Url::parse(&candidate.webpage_url)
        .map_err(|_| AppError::Media("invalid track webpage URL".to_string()))?;
    let safe_url = validate_public_url(&parsed).await?;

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
    args.extend(EXTRACTOR_ARGS.map(String::from));
    args.push("--max-filesize".to_string());
    args.push(format!("{max_filesize_mb}M"));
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

/// Download best audio (`webm`/`opus`/`m4a`) or video into `downloads_dir`.
pub async fn download_track(
    ytdlp_bin: &Path,
    ffmpeg_bin: &Path,
    candidate: &TrackCandidate,
    downloads_dir: &Path,
    is_video: bool,
    cookies_path: &Path,
    limits: DownloadLimits,
) -> AppResult<PathBuf> {
    let stem = safe_file_stem(&candidate.video_id);
    let suffix = if is_video { "v" } else { "a" };
    let prefix = format!("{stem}_{suffix}_{}", next_unique_suffix());
    let template = downloads_dir.join(format!("{prefix}.%(ext)s"));
    let args = build_download_args(
        ffmpeg_bin,
        candidate,
        &template,
        is_video,
        cookies_path,
        limits.max_filesize_mb,
    )
    .await?;
    let mut partial_guard =
        DownloadPrefixGuard::new(downloads_dir.to_path_buf(), format!("{prefix}."));

    let stdout = run_ytdlp(ytdlp_bin, &args, limits.timeout).await?;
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

/// Parse `yt-dlp --dump-single-json` output (single item or `entries` list).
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

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(url: &str) -> AppResult<Option<(String, u16)>> {
        check_url_shape(&Url::parse(url).unwrap())
    }

    #[test]
    fn refuses_local_and_private_literals() {
        for url in [
            "http://127.0.0.1/a.mp3",
            "http://10.0.0.5/",
            "http://169.254.169.254/latest/meta-data",
            "http://100.100.100.200/",
            "http://198.18.0.1/",
            "http://240.0.0.1/",
            "http://0.0.0.0/",
            "http://2130706433/", // decimal spelling of 127.0.0.1
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[64:ff9b::a00:1]/", // NAT64 wrapping 10.0.0.1
            "http://[2002:7f00:1::]/",  // 6to4 wrapping 127.0.0.1
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://localhost/",
            "http://foo.localhost/",
            "http://localhost./",
            "ftp://example.com/x",
        ] {
            assert!(shape(url).is_err(), "{url} must be refused");
        }
    }

    #[test]
    fn allows_public_literals_and_asks_for_dns_on_names() {
        assert!(matches!(shape("http://93.184.216.34/"), Ok(None)));
        assert!(matches!(shape("http://[2001:4860:4860::8888]/"), Ok(None)));
        assert!(matches!(shape("http://[64:ff9b::808:808]/"), Ok(None))); // NAT64 wrapping 8.8.8.8
        assert_eq!(
            shape("https://example.com/x").unwrap(),
            Some(("example.com".to_string(), 443))
        );
        assert_eq!(
            shape("http://example.com:8080/x").unwrap(),
            Some(("example.com".to_string(), 8080))
        );
    }

    #[test]
    fn resolved_addresses_fail_closed() {
        let public: IpAddr = "8.8.8.8".parse().unwrap();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(check_resolved(&[]).is_err());
        assert!(check_resolved(&[public]).is_ok());
        assert!(
            check_resolved(&[public, local]).is_err(),
            "one bad answer is enough"
        );
    }

    #[tokio::test]
    async fn normalize_target_handles_queries_and_urls() {
        assert_eq!(
            normalize_target("  lofi beats ", 3).await.unwrap(),
            "ytsearch3:lofi beats"
        );
        assert!(normalize_target("   ", 3).await.is_err());
        assert!(normalize_target(&"a".repeat(MAX_QUERY_LEN + 1), 3)
            .await
            .is_err());
        assert!(normalize_target("http://127.0.0.1:9/a.mp3", 3)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn download_args_disable_generic_extractor_and_cap_size() {
        let candidate = TrackCandidate {
            video_id: "id".to_string(),
            title: "t".to_string(),
            duration_secs: 10,
            thumbnail_url: None,
            webpage_url: "http://93.184.216.34/watch".to_string(),
        };
        let args = build_download_args(
            Path::new(""),
            &candidate,
            Path::new("/tmp/x.%(ext)s"),
            false,
            Path::new("/nonexistent/cookies.txt"),
            300,
        )
        .await
        .unwrap();
        let joined = args.join(" ");
        assert!(
            joined.contains("--use-extractors default,-generic"),
            "{joined}"
        );
        assert!(joined.contains("--max-filesize 300M"), "{joined}");
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args[args.len() - 1], "http://93.184.216.34/watch");
    }

    #[tokio::test]
    async fn download_args_refuse_private_webpage_url() {
        let candidate = TrackCandidate {
            video_id: "id".to_string(),
            title: "t".to_string(),
            duration_secs: 10,
            thumbnail_url: None,
            webpage_url: "http://10.0.0.1/".to_string(),
        };
        let res = build_download_args(
            Path::new(""),
            &candidate,
            Path::new("/tmp/x.%(ext)s"),
            false,
            Path::new("/nonexistent/cookies.txt"),
            300,
        )
        .await;
        assert!(res.is_err());
    }
}
