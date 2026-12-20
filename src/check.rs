// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use reqwest::Client as HttpClient;
use tokio::process::Command;

use crate::bot::client::ConnectedTelegram;
use crate::bot::session::parse_session_string;
use crate::config::{Config, ConfigIssue};
use crate::db::client::MongoConnections;
use crate::media::binaries::resolve_or_install_binaries;
use crate::media::cookies::run_command_timeout;

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Verified runtime resources produced by startup preflight checks.
pub struct PreflightReady {
    pub cfg: Config,
    pub ytdlp_bin: PathBuf,
    pub ffmpeg_bin: PathBuf,
    pub mongo: MongoConnections,
    pub connected: ConnectedTelegram,
}

/// Single check result displayed in the startup self-check list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckItem {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix_hint: Option<String>,
}

/// Consolidated non-secret startup self-check report.
#[derive(Debug, Default, Clone)]
pub struct StartupCheckReport {
    pub items: Vec<CheckItem>,
    pub warnings: Vec<String>,
    pub retry_after_secs: Option<u32>,
}

impl StartupCheckReport {
    pub fn pass(&mut self, name: impl Into<String>, detail: impl Into<String>) {
        self.items.push(CheckItem {
            name: name.into(),
            ok: true,
            detail: detail.into(),
            fix_hint: None,
        });
    }

    pub fn fail(
        &mut self,
        name: impl Into<String>,
        detail: impl Into<String>,
        fix: impl Into<String>,
    ) {
        self.items.push(CheckItem {
            name: name.into(),
            ok: false,
            detail: detail.into(),
            fix_hint: Some(fix.into()),
        });
    }

    pub fn all_ok(&self) -> bool {
        self.items.iter().all(|item| item.ok)
    }

    /// Format the checklist as plain human-readable text without exposing any secrets.
    pub fn format_report(&self) -> String {
        let mut out = String::from("Ferrix Beats Startup Self-Check:\n");
        for item in &self.items {
            let tag = if item.ok { "[OK]" } else { "[FAIL]" };
            let _ = writeln!(out, "  {tag} {}: {}", item.name, item.detail);
            if let Some(ref fix) = item.fix_hint {
                let _ = writeln!(out, "       Fix: {fix}");
            }
        }
        for w in &self.warnings {
            let _ = writeln!(out, "  [WARN] {w}");
        }
        out
    }
}

/// Validate env and `config.toml` into `report`, returning `Some(Config)` when valid.
pub fn check_config_sources<F>(
    get_env: F,
    raw_toml: &str,
    report: &mut StartupCheckReport,
) -> Option<Config>
where
    F: Fn(&str) -> Option<String>,
{
    let (cfg_opt, warnings, issues) = Config::diagnose_sources(get_env, raw_toml);
    report.warnings.extend(warnings);
    match cfg_opt {
        Some(cfg) => {
            report.pass(
                "Configuration",
                format!(
                    "all required keys present ({} assistant session(s) configured)",
                    cfg.sessions.len()
                ),
            );
            record_session_format_checks(&cfg.sessions, report);
            Some(cfg)
        }
        None => {
            record_config_issues(&issues, report);
            None
        }
    }
}

fn record_config_issues(issues: &[ConfigIssue], report: &mut StartupCheckReport) {
    for issue in issues {
        report.fail(
            format!("Config `{}`", issue.key),
            &issue.message,
            &issue.fix_hint,
        );
    }
}

fn record_session_format_checks(sessions: &[String], report: &mut StartupCheckReport) {
    for (idx, raw) in sessions.iter().enumerate() {
        let key = format!("SESSION_{}", idx + 1);
        match parse_session_string(raw) {
            Ok(_) => report.pass(&key, "session string format valid"),
            Err(err) => report.fail(
                &key,
                err.to_string(),
                format!("Regenerate {key} with `ferrix-beats --gen-session` or paste a valid Telethon/Pyrogram string."),
            ),
        }
    }
}

/// Probe a media tool binary (`--version` or `-version`) with a timeout and `kill_on_drop`.
pub async fn probe_binary(bin: &Path, arg: &str, label: &str) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = run_command_timeout(&mut cmd, PROBE_TIMEOUT, label)
        .await
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("exited with status {}", output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let ver = stdout
        .lines()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ok");
    Ok(format!("{label} ({ver})"))
}

/// Check `yt-dlp` and `ffmpeg` availability and execution, recording results into `report`.
pub async fn check_media_binaries(
    cfg: &Config,
    http: &HttpClient,
    report: &mut StartupCheckReport,
) -> Option<(PathBuf, PathBuf)> {
    let bins = match resolve_or_install_binaries(cfg, Path::new("bin"), http).await {
        Ok(b) => b,
        Err(err) => {
            report.fail(
                "Media binaries",
                err.user_message(),
                "Install yt-dlp and ffmpeg into ./bin or set YTDLP_PATH / FFMPEG_PATH in .env.",
            );
            return None;
        }
    };
    let yt = probe_and_record(&bins.ytdlp, "--version", "yt-dlp", "YTDLP_PATH", report).await;
    let ff = probe_and_record(&bins.ffmpeg, "-version", "ffmpeg", "FFMPEG_PATH", report).await;
    (yt && ff).then_some((bins.ytdlp, bins.ffmpeg))
}

async fn probe_and_record(
    bin: &Path,
    arg: &str,
    name: &str,
    env_key: &str,
    report: &mut StartupCheckReport,
) -> bool {
    match probe_binary(bin, arg, name).await {
        Ok(ver) => {
            report.pass(name, ver);
            true
        }
        Err(err) => {
            report.fail(
                name,
                err,
                format!("Check ./bin/{name} permissions or set {env_key} in .env."),
            );
            false
        }
    }
}
