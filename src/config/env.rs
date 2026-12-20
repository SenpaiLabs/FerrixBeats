// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::PathBuf;

use url::Url;

use crate::config::ConfigIssue;

const DEFAULT_YTDLP_CONCURRENCY: usize = 6;

pub(super) struct ValidatedEnv {
    pub api_id: i32,
    pub api_hash: String,
    pub bot_token: String,
    pub sessions: Vec<String>,
    pub mongo_url: String,
    pub song_mongo_url: String,
    pub logger_id: i64,
    pub storage_id: i64,
    pub owner_id: i64,
    pub cookie_url: Option<Url>,
    pub ytdlp_path: Option<PathBuf>,
    pub ffmpeg_path: Option<PathBuf>,
    pub ytdlp_concurrency: usize,
}

pub(super) fn parse_env_vars<F>(get_env: &F, issues: &mut Vec<ConfigIssue>) -> Option<ValidatedEnv>
where
    F: Fn(&str) -> Option<String>,
{
    let api_id = parse_int(
        get_env,
        "API_ID",
        |v: i32| v > 0,
        "positive integer",
        "Get API_ID from https://my.telegram.org.",
        issues,
    );
    let api_hash = req_str(
        get_env,
        "API_HASH",
        "Get API_HASH from https://my.telegram.org.",
        issues,
    );
    let bot_token = parse_bot_token(get_env, issues);
    let sessions = parse_sessions(get_env, issues);
    let mongo_url = parse_mongo_uri(get_env, "MONGO_URL", issues);
    let song_mongo_url = parse_mongo_uri(get_env, "SONG_MONGO_URL", issues);
    let logger_id = parse_int(
        get_env,
        "LOGGER_ID",
        |v: i64| v != 0,
        "non-zero integer",
        "Set LOGGER_ID to your log group/channel Telegram ID.",
        issues,
    );
    let storage_id = parse_int(
        get_env,
        "STORAGE_ID",
        |v: i64| v != 0,
        "non-zero integer",
        "Set STORAGE_ID to your private song cache channel ID.",
        issues,
    );
    let owner_id = parse_int(
        get_env,
        "OWNER_ID",
        |v: i64| v > 0,
        "positive integer",
        "Set OWNER_ID to your Telegram user ID (check @userinfobot).",
        issues,
    );
    let cookie_url = non_empty(get_env, "COOKIE_URL").and_then(|raw| {
        validate_http_url(
            "COOKIE_URL",
            &raw,
            "Set COOKIE_URL to an http:// or https:// raw cookies.txt link.",
            issues,
        )
    });
    let ytdlp_concurrency = parse_ytdlp_concurrency(get_env, issues);

    Some(ValidatedEnv {
        api_id: api_id?,
        api_hash: api_hash?,
        bot_token: bot_token?,
        sessions: if sessions.is_empty() {
            return None;
        } else {
            sessions
        },
        mongo_url: mongo_url?,
        song_mongo_url: song_mongo_url?,
        logger_id: logger_id?,
        storage_id: storage_id?,
        owner_id: owner_id?,
        cookie_url,
        ytdlp_path: non_empty(get_env, "YTDLP_PATH").map(PathBuf::from),
        ffmpeg_path: non_empty(get_env, "FFMPEG_PATH").map(PathBuf::from),
        ytdlp_concurrency: ytdlp_concurrency?,
    })
}

fn parse_ytdlp_concurrency<F>(get_env: &F, issues: &mut Vec<ConfigIssue>) -> Option<usize>
where
    F: Fn(&str) -> Option<String>,
{
    if non_empty(get_env, "YTDLP_CONCURRENCY").is_none() {
        return Some(DEFAULT_YTDLP_CONCURRENCY);
    }
    parse_int(
        get_env,
        "YTDLP_CONCURRENCY",
        |v: usize| (1..=32).contains(&v),
        "integer between 1 and 32",
        "Set YTDLP_CONCURRENCY to a positive integer (recommended 4 to 8, default 6).",
        issues,
    )
}

fn parse_bot_token<F>(get_env: &F, issues: &mut Vec<ConfigIssue>) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let token = req_str(
        get_env,
        "BOT_TOKEN",
        "Create a bot in @BotFather on Telegram and paste its token.",
        issues,
    )?;
    if !token.contains(':') {
        issues.push(issue(
            "BOT_TOKEN",
            "must contain ':' in BotFather token format",
            "Copy the full token from @BotFather (example: 123456:ABC...).",
        ));
        return None;
    }
    Some(token)
}

fn parse_sessions<F>(get_env: &F, issues: &mut Vec<ConfigIssue>) -> Vec<String>
where
    F: Fn(&str) -> Option<String>,
{
    let sessions: Vec<String> = ["SESSION_1", "SESSION_2", "SESSION_3"]
        .into_iter()
        .filter_map(|k| non_empty(get_env, k))
        .collect();
    if sessions.is_empty() {
        issues.push(issue(
            "SESSION_1",
            "at least one assistant session string (SESSION_1..SESSION_3) is required",
            "Run `ferrix-beats --gen-session` to sign in and generate SESSION_1.",
        ));
    }
    sessions
}

pub(super) fn non_empty<F>(get_env: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    get_env(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn req_str<F>(get_env: &F, key: &str, fix: &str, issues: &mut Vec<ConfigIssue>) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    match non_empty(get_env, key) {
        Some(val) => Some(val),
        None => {
            issues.push(issue(key, "missing required value", fix));
            None
        }
    }
}

fn parse_int<T, F, P>(
    get_env: &F,
    key: &str,
    predicate: P,
    req: &str,
    fix: &str,
    issues: &mut Vec<ConfigIssue>,
) -> Option<T>
where
    T: std::str::FromStr + Copy,
    F: Fn(&str) -> Option<String>,
    P: FnOnce(T) -> bool,
{
    let raw = req_str(get_env, key, fix, issues)?;
    match raw.parse::<T>() {
        Ok(v) if predicate(v) => Some(v),
        Ok(_) => {
            issues.push(issue(key, format!("must be a {req}"), fix));
            None
        }
        Err(_) => {
            issues.push(issue(key, format!("expected {req}"), fix));
            None
        }
    }
}

fn parse_mongo_uri<F>(get_env: &F, key: &str, issues: &mut Vec<ConfigIssue>) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let fix = "Paste a MongoDB Atlas or server URI starting with mongodb:// or mongodb+srv://.";
    let uri = req_str(get_env, key, fix, issues)?;
    if !(uri.starts_with("mongodb://") || uri.starts_with("mongodb+srv://")) {
        issues.push(issue(
            key,
            "must start with mongodb:// or mongodb+srv://",
            fix,
        ));
        return None;
    }
    Some(uri)
}

pub(super) fn validate_http_url(
    key: &str,
    raw: &str,
    fix: &str,
    issues: &mut Vec<ConfigIssue>,
) -> Option<Url> {
    match Url::parse(raw) {
        Ok(parsed) if parsed.scheme() == "http" || parsed.scheme() == "https" => Some(parsed),
        Ok(_) => {
            issues.push(issue(key, "URL scheme must be http or https", fix));
            None
        }
        Err(err) => {
            issues.push(issue(key, format!("invalid URL ({err})"), fix));
            None
        }
    }
}

pub(super) fn issue(
    key: impl Into<String>,
    msg: impl Into<String>,
    fix: impl Into<String>,
) -> ConfigIssue {
    ConfigIssue {
        key: key.into(),
        message: msg.into(),
        fix_hint: fix.into(),
    }
}
