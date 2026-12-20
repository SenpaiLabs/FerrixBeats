// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;
use std::process::ExitCode;

use anyhow::Context;
use grammers_client::{Client, SignInError};
use grammers_session::storages::MemorySession;
use grammers_session::SessionData;
use reqwest::Client as HttpClient;
use tokio_util::task::TaskTracker;
use tracing::warn;

use crate::bot::client::{spawn_memory_client, ConnectedTelegram, SpawnedClient, TelegramClients};
use crate::bot::session::export_memory_session_string;
use crate::check::{
    check_config_sources, check_media_binaries, PreflightReady, StartupCheckReport,
};
use crate::config::Config;
use crate::contracts::ChatResponder;
use crate::db::client::MongoConnections;
use crate::error::AppError;

/// Supported CLI modes for `ferrix-beats`.
#[derive(Debug, PartialEq, Eq)]
pub enum CliMode {
    RunBot,
    GenSession,
    Check,
}

/// Parse CLI arguments (`--gen-session`, `--check`, or default bot startup).
pub fn parse_cli_mode<I, S>(args: I) -> Result<CliMode, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter().skip(1);
    match iter.next() {
        None => Ok(CliMode::RunBot),
        Some(flag) if flag.as_ref() == "--gen-session" && iter.next().is_none() => {
            Ok(CliMode::GenSession)
        }
        Some(flag) if flag.as_ref() == "--check" && iter.next().is_none() => Ok(CliMode::Check),
        Some(flag) => Err(flag.as_ref().to_string()),
    }
}

/// Run config, binary, MongoDB, Telegram, and `STORAGE_ID` checks, returning verified connections.
pub async fn preflight_and_connect(
    toml_path: &Path,
    tracker: &TaskTracker,
) -> (StartupCheckReport, Option<PreflightReady>) {
    let _ = dotenvy::dotenv();
    let mut report = StartupCheckReport::default();
    let Ok(raw_toml) = tokio::fs::read_to_string(toml_path).await else {
        report.fail(
            "config.toml",
            format!("cannot read `{}`", toml_path.display()),
            "Ensure config.toml exists in the working directory.",
        );
        return (report, None);
    };
    let Some(cfg) = check_config_sources(|k| std::env::var(k).ok(), &raw_toml, &mut report) else {
        return (report, None);
    };
    for w in &report.warnings {
        warn!("{w}");
    }

    let http = HttpClient::new();
    let bins = check_media_binaries(&cfg, &http, &mut report).await;
    let mongo = check_mongo(&cfg, &mut report).await;
    let connected = check_telegram(&cfg, tracker, &mut report).await;

    let ready = match (report.all_ok(), bins, mongo, connected) {
        (true, Some((ytdlp_bin, ffmpeg_bin)), Some(mongo), Some(connected)) => {
            Some(PreflightReady {
                cfg,
                ytdlp_bin,
                ffmpeg_bin,
                mongo,
                connected,
            })
        }
        (_, _, _, maybe_conn) => {
            if let Some(c) = maybe_conn {
                c.clients.shutdown();
            }
            None
        }
    };
    (report, ready)
}

async fn check_mongo(cfg: &Config, report: &mut StartupCheckReport) -> Option<MongoConnections> {
    match MongoConnections::connect(&cfg.mongo_url, &cfg.song_mongo_url).await {
        Ok(m) => {
            report.pass("MongoDB", "main and song cache databases reachable");
            Some(m)
        }
        Err(err) => {
            report.fail(
                "MongoDB",
                err.user_message(),
                "Verify MONGO_URL and SONG_MONGO_URL in .env and allow this IP in MongoDB Atlas.",
            );
            None
        }
    }
}

async fn check_telegram(
    cfg: &Config,
    tracker: &TaskTracker,
    report: &mut StartupCheckReport,
) -> Option<ConnectedTelegram> {
    match TelegramClients::connect(cfg, tracker).await {
        Ok(conn) => {
            report.pass(
                "Telegram auth",
                format!(
                    "bot @{} and {} assistant(s) authorized",
                    conn.clients.bot_username,
                    conn.clients.assistants.len()
                ),
            );
            if let Err(err) = conn.clients.resolve_peer_ref(cfg.storage_id).await {
                record_telegram_check_failure(
                    report,
                    "Storage channel",
                    &err,
                    "Add the bot as admin to STORAGE_ID and verify its negative channel ID.",
                );
            } else {
                report.pass("Storage channel", "STORAGE_ID is reachable by the bot");
            }
            if let Err(err) = conn.clients.resolve_peer_ref(cfg.logger_id).await {
                record_telegram_check_failure(
                    report,
                    "Log channel",
                    &err,
                    "Add the bot to LOGGER_ID and verify its negative chat ID.",
                );
            } else {
                report.pass("Log channel", "LOGGER_ID is reachable by the bot");
            }
            Some(conn)
        }
        Err(err) => {
            record_telegram_check_failure(
                report,
                "Telegram auth",
                &err,
                "Verify API_ID, API_HASH, BOT_TOKEN, and regenerate expired SESSION_* with --gen-session.",
            );
            None
        }
    }
}

pub(crate) fn record_telegram_check_failure(
    report: &mut StartupCheckReport,
    name: &str,
    err: &AppError,
    default_fix: &str,
) {
    let detail = describe_telegram_check_err(err);
    if let Some(wait) = err.flood_wait_secs() {
        report.retry_after_secs = Some(report.retry_after_secs.unwrap_or(0).max(wait.max(5)));
        report.fail(
            name,
            detail,
            format!("Wait {wait}s for Telegram rate limit to expire before retrying."),
        );
    } else {
        report.fail(name, detail, default_fix);
    }
}

pub(crate) fn describe_telegram_check_err(err: &AppError) -> String {
    match err {
        AppError::TelegramRpc(rpc) => match rpc.value {
            Some(wait) => format!(
                "Telegram RPC `{}` (code {}, wait {}s)",
                rpc.name, rpc.code, wait
            ),
            None => format!("Telegram RPC `{}` (code {})", rpc.name, rpc.code),
        },
        AppError::Telegram(msg) => format!("Telegram error: {msg}"),
        other => other.user_message(),
    }
}

/// Run the `--check` diagnostic command and return a process exit code.
pub async fn run_check_command() -> ExitCode {
    let tracker = TaskTracker::new();
    let (report, ready) = preflight_and_connect(Path::new("config.toml"), &tracker).await;
    if let Some(r) = ready {
        r.connected.clients.shutdown();
    }
    tracker.close();
    tracker.wait().await;
    print!("{}", report.format_report());
    if report.all_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn prompt_line(prompt: &'static str) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        print!("{prompt}");
        std::io::stdout().flush()?;
        let mut line = String::new();
        anyhow::ensure!(std::io::stdin().read_line(&mut line)? > 0, "unexpected EOF");
        Ok(line.trim().to_string())
    })
    .await?
}

async fn env_or_prompt(key: &str, prompt: &'static str) -> anyhow::Result<String> {
    if let Some(val) = std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        println!("Using `{key}` from environment/.env.");
        return Ok(val);
    }
    prompt_line(prompt).await
}

async fn sign_in_and_export(
    client: &Client,
    session: &MemorySession,
    api_hash: &str,
    phone: &str,
) -> anyhow::Result<String> {
    let token = client.request_login_code(phone, api_hash).await?;
    let code = prompt_line("Telegram login code: ").await?;
    let user = match client.sign_in(&token, &code).await {
        Ok(user) => user,
        Err(SignInError::PasswordRequired(pw_token)) => {
            if let Some(hint) = pw_token.hint().filter(|h| !h.is_empty()) {
                println!("2FA hint: {hint}");
            }
            let password = prompt_line("2FA password (input visible): ").await?;
            client.check_password(pw_token, password.as_bytes()).await?
        }
        Err(SignInError::SignUpRequired) => {
            anyhow::bail!("phone number is not registered; sign up in an official app first");
        }
        Err(SignInError::InvalidCode) => anyhow::bail!("invalid Telegram login code"),
        Err(err) => return Err(err.into()),
    };

    Ok(export_memory_session_string(session, Some(user.id())).await?)
}

/// Interactive Telegram login wizard generating `SESSION_1=...` for `.env`.
pub async fn run_gen_session() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    let api_id: i32 = env_or_prompt("API_ID", "API_ID: ")
        .await?
        .parse()
        .context("API_ID must be a positive integer")?;
    anyhow::ensure!(api_id > 0, "API_ID must be a positive integer");
    let api_hash = env_or_prompt("API_HASH", "API_HASH: ").await?;
    anyhow::ensure!(!api_hash.is_empty(), "API_HASH must not be empty");
    let phone = prompt_line("Phone number (international format, e.g. +15551234567): ").await?;
    anyhow::ensure!(!phone.is_empty(), "phone number must not be empty");

    let SpawnedClient {
        session,
        handle,
        client,
        updates: _updates,
        runner_task,
    } = spawn_memory_client(api_id, SessionData::default(), None);

    let result = sign_in_and_export(&client, &session, &api_hash, &phone).await;
    handle.quit();
    if let Some(task) = runner_task {
        let _ = task.await;
    }
    let session_string = result?;
    println!("\nCopy this into your `.env` (keep it secret):\nSESSION_1={session_string}");
    Ok(())
}

/// Remove stale temporary media inside `dir` while preserving `.gitkeep`.
pub fn clean_downloads_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create downloads dir `{}`", dir.display()))?;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == ".gitkeep" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Render a redacted user-safe message for startup/fatal `anyhow` errors.
pub fn format_fatal_error(err: &anyhow::Error) -> String {
    err.downcast_ref::<AppError>()
        .map_or_else(|| err.to_string(), AppError::user_message)
}

/// Deliver a best-effort startup or fatal notice to `LOGGER_ID` with a short timeout.
pub async fn send_logger_notice(responder: &dyn ChatResponder, logger_id: i64, text: String) {
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        responder.send_message(logger_id, None, text, Vec::new()),
    )
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => warn!(logger_id, error = %err, "Failed to send LOGGER_ID notice"),
        Err(_) => warn!(logger_id, "Timed out sending LOGGER_ID notice"),
    }
}
