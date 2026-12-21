// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use grammers_mtsender::InvocationError;
use thiserror::Error;

pub type AppResult<T> = std::result::Result<T, AppError>;

/// Unified error type for `ferrix-beats`.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("configuration error for `{key}`: {reason}")]
    Config { key: String, reason: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("URL parse error: {0}")]
    Url(#[from] url::ParseError),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("database error: {0}")]
    Database(#[from] mongodb::error::Error),

    #[error("database serialization error: {0}")]
    Bson(#[from] mongodb::bson::ser::Error),

    #[error("telegram error: {0}")]
    Telegram(String),

    /// Structured Telegram RPC error preserving `code`, `name`, and `value` (e.g. `FLOOD_WAIT`).
    #[error("telegram RPC error: {0}")]
    TelegramRpc(#[from] grammers_mtsender::RpcError),

    #[error("{0}")]
    InvalidInput(String),

    #[error("media error: {0}")]
    Media(String),

    #[error("voice call FFI error: {0}")]
    Ffi(String),

    #[error("locale error: {0}")]
    Locale(String),

    #[error("limit exceeded: {0}")]
    LimitExceeded(String),

    #[error("timeout: {0}")]
    Timeout(String),

    #[error("permission denied")]
    PermissionDenied,

    #[error("blacklisted")]
    Blacklisted,
}

impl From<InvocationError> for AppError {
    fn from(err: InvocationError) -> Self {
        match err {
            InvocationError::Rpc(rpc) => Self::TelegramRpc(rpc),
            other => Self::Telegram(other.to_string()),
        }
    }
}

impl AppError {
    /// Telegram `FLOOD_WAIT` / `FLOOD_PREMIUM_WAIT` delay in seconds, if applicable.
    pub fn flood_wait_secs(&self) -> Option<u32> {
        let Self::TelegramRpc(rpc) = self else {
            return None;
        };
        if rpc.is("FLOOD_WAIT") || rpc.is("FLOOD_PREMIUM_WAIT") {
            Some(rpc.value.unwrap_or(5))
        } else {
            None
        }
    }

    pub fn config(key: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Config {
            key: key.into(),
            reason: reason.into(),
        }
    }

    /// Redacted message safe to send to users (never leaks secrets or URIs).
    pub fn user_message(&self) -> String {
        match self {
            Self::Config { key, reason } => {
                format!("Configuration error for `{key}`: {reason}")
            }
            Self::Io(_) => "A local file or I/O operation failed.".to_string(),
            Self::Toml(_) => "Failed to read config.toml.".to_string(),
            Self::Json(_) => "Failed to parse JSON data.".to_string(),
            Self::Url(_) => "An invalid URL was provided.".to_string(),
            Self::Http(_) => "An external HTTP download failed.".to_string(),
            Self::Database(_) | Self::Bson(_) => "A database operation failed.".to_string(),
            Self::TelegramRpc(rpc) => match rpc.name.as_str() {
                "CHANNEL_PRIVATE" | "CHANNEL_INVALID" | "USER_NOT_PARTICIPANT" => {
                    "Unable to access this chat. Ensure the bot and assistant account are members or admins."
                        .to_string()
                }
                "GROUPCALL_FORBIDDEN" | "CHAT_ADMIN_REQUIRED" => {
                    "Missing permission to manage or join the group voice chat.".to_string()
                }
                "GROUPCALL_INVALID" => "No active group voice chat was found.".to_string(),
                "CHAT_WRITE_FORBIDDEN" | "CHAT_SEND_PLAIN_FORBIDDEN" => {
                    "I do not have permission to send messages in this chat.".to_string()
                }
                "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" => format!(
                    "Telegram rate limit hit; retry in {}s.",
                    self.flood_wait_secs().unwrap_or(5)
                ),
                code => format!("Telegram rejected the request ({code})."),
            },
            Self::Telegram(_) => "A Telegram connection/API call failed.".to_string(),
            Self::InvalidInput(msg) => msg.clone(),
            Self::Media(msg) => format!("Media error: {msg}"),
            Self::Ffi(msg) => format!("Voice call error: {msg}"),
            Self::Locale(msg) => format!("Locale error: {msg}"),
            Self::LimitExceeded(msg) => msg.clone(),
            Self::Timeout(msg) => format!("Operation timed out: {msg}"),
            Self::PermissionDenied => "You do not have permission to run this command.".to_string(),
            Self::Blacklisted => "You or this chat is blacklisted from using this bot.".to_string(),
        }
    }
}
