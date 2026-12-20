// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::time::Instant;

use grammers_client::update::{Message as UpdateMessage, Update};
use grammers_mtsender::UpdatesConfiguration;
use grammers_session::updates::UpdatesLike;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, error, warn};

use crate::bot::callbacks::handle_callback_query;
use crate::bot::client::TelegramClients;
use crate::bot::commands::{self, CommandArgs};
use crate::bot::inline_query::handle_inline_query;
use crate::bot::replied_media::{prepare_replied_media, RepliedMedia};
use crate::bot::{build_caller_context, send_localized_reply, CallerContext};
use crate::error::{AppError, AppResult};
use crate::models::BroadcastTargetKind;
use crate::state::AppState;

/// Parsed Telegram slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    /// Lowercase name without leading `/` or `@bot` suffix.
    pub name: String,
    pub args: String,
}

/// Parse a slash command addressed to this bot (ignores `@other_bot`).
pub fn parse_command(text: &str, bot_username: &str) -> Option<ParsedCommand> {
    let without_slash = text.trim().strip_prefix('/')?;
    let mut parts = without_slash.splitn(2, char::is_whitespace);
    let head = parts.next()?.trim();
    if head.is_empty() {
        return None;
    }
    let args = parts.next().map_or("", str::trim).to_string();
    let (cmd, target_bot) = match head.split_once('@') {
        Some((c, b)) => (c, Some(b)),
        None => (head, None),
    };
    if target_bot.is_some_and(|t| !t.eq_ignore_ascii_case(bot_username)) {
        return None;
    }
    if cmd.is_empty() || !cmd.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(ParsedCommand {
        name: cmd.to_ascii_lowercase(),
        args,
    })
}

/// Route one incoming text message through target tracking, parsing, and command execution.
pub async fn handle_text_message(
    state: &AppState,
    caller: CallerContext,
    message_id: i32,
    text: &str,
    replied_media: Option<RepliedMedia>,
) -> AppResult<()> {
    handle_text_message_with(
        state,
        None,
        caller,
        message_id,
        text,
        replied_media,
        Instant::now(),
    )
    .await
}

async fn handle_text_message_with(
    state: &AppState,
    clients: Option<&TelegramClients>,
    caller: CallerContext,
    message_id: i32,
    text: &str,
    replied_media: Option<RepliedMedia>,
    received_at: Instant,
) -> AppResult<()> {
    let Some(cmd) = parse_command(text, &state.bot_username) else {
        return Ok(());
    };
    let target_kind = if caller.is_group {
        BroadcastTargetKind::Chat
    } else {
        BroadcastTargetKind::User
    };
    if !state.shutdown.is_cancelled() && state.claim_known_target(caller.chat_id).await {
        let bg_state = state.clone();
        let chat_id = caller.chat_id;
        state.tracker.spawn(async move {
            if let Err(err) = bg_state
                .repo
                .record_known_target(chat_id, target_kind)
                .await
            {
                bg_state.unclaim_known_target(chat_id).await;
                warn!(chat_id, error = %err, "Failed to record known broadcast target");
            }
        });
    }

    let res = commands::execute(CommandArgs {
        state,
        clients,
        caller: caller.clone(),
        message_id,
        name: &cmd.name,
        args: &cmd.args,
        replied_media,
        received_at,
    })
    .await;

    map_command_result(state, &caller, message_id, res).await
}

async fn map_command_result(
    state: &AppState,
    caller: &CallerContext,
    message_id: i32,
    res: AppResult<()>,
) -> AppResult<()> {
    match res {
        Ok(()) => Ok(()),
        Err(AppError::Blacklisted) => {
            reply_error_key(state, caller.chat_id, message_id, "blacklisted").await
        }
        Err(AppError::PermissionDenied) => {
            reply_error_key(state, caller.chat_id, message_id, "no_permission").await
        }
        Err(err) => {
            let msg = err.user_message();
            let _ = state
                .responder
                .send_message(caller.chat_id, Some(message_id), msg, Vec::new())
                .await;
            Err(err)
        }
    }
}

async fn reply_error_key(
    state: &AppState,
    chat_id: i64,
    message_id: i32,
    key: &str,
) -> AppResult<()> {
    send_localized_reply(
        state.responder.as_ref(),
        &state.i18n,
        state.repo.as_ref(),
        &state.config.default_lang,
        chat_id,
        Some(message_id),
        key,
        &[],
        Vec::new(),
    )
    .await
}

/// Stream updates until `shutdown` fires, spawning each handler onto `tracker`.
pub async fn run_bot_updates(
    state: AppState,
    clients: TelegramClients,
    bot_updates: mpsc::Receiver<UpdatesLike>,
    shutdown: CancellationToken,
    tracker: TaskTracker,
) -> AppResult<()> {
    let mut stream = clients
        .bot
        .stream_updates(bot_updates, UpdatesConfiguration { catch_up: false })
        .await
        .map_err(|err| AppError::Telegram(format!("failed to stream updates: {err}")))?;

    let mut stream_err = None;
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            update = stream.next() => match update {
                Ok(u) => dispatch_update(&state, &clients, &tracker, u),
                Err(err) => {
                    error!(error = %err, "Telegram update stream error");
                    stream_err = Some(AppError::Telegram(format!("telegram update stream error: {err}")));
                    break;
                }
            }
        }
    }

    if let Err(err) = stream.sync_update_state().await {
        warn!(error = %err, "Failed to sync update state on shutdown");
    }
    match stream_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn dispatch_update(
    state: &AppState,
    clients: &TelegramClients,
    tracker: &TaskTracker,
    update: Update,
) {
    match update {
        Update::NewMessage(msg) if !msg.outgoing() => {
            let received_at = Instant::now();
            let text = msg.text().to_string();
            let Some(cmd) = parse_command(&text, &state.bot_username) else {
                return;
            };
            let state = state.clone();
            let clients = clients.clone();
            tracker.spawn(Box::pin(process_message_update(
                state,
                clients,
                msg,
                text,
                cmd,
                received_at,
            )));
        }
        Update::CallbackQuery(query) => {
            let state = state.clone();
            let clients = clients.clone();
            tracker.spawn(async move {
                handle_callback_query(&state, &clients, query).await;
            });
        }
        Update::InlineQuery(query) => {
            let state = state.clone();
            tracker.spawn(async move {
                handle_inline_query(&state, query).await;
            });
        }
        _ => {}
    }
}

async fn process_message_update(
    state: AppState,
    clients: TelegramClients,
    msg: UpdateMessage,
    text: String,
    cmd: ParsedCommand,
    received_at: Instant,
) {
    let peer_ref = msg.peer_ref().await.ok().flatten();
    let sender_ref = msg.sender_ref().await.ok().flatten();
    let Some(sender_id) = msg.sender_id() else {
        return;
    };
    let user_name = msg
        .sender()
        .and_then(|s| s.name())
        .unwrap_or("User")
        .to_string();
    let Some(caller) = build_caller_context(
        &clients,
        peer_ref,
        sender_ref,
        msg.peer_id(),
        sender_id,
        user_name,
    )
    .await
    else {
        return;
    };
    let replied_media = prepare_replied_media(&state, &caller, &msg, &cmd.name, &cmd.args).await;
    let chat_id = caller.chat_id;
    if let Err(err) = handle_text_message_with(
        &state,
        Some(&clients),
        caller,
        msg.id(),
        &text,
        replied_media,
        received_at,
    )
    .await
    {
        if matches!(err, AppError::InvalidInput(_)) {
            debug!(chat_id, cmd = %cmd.name, error = %err, "Command rejected: invalid input");
        } else {
            warn!(chat_id, cmd = %cmd.name, error = %err, "Command handler returned error");
        }
    }
}
