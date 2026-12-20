// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use grammers_client::update::CallbackQuery;
use grammers_tl_types as tl;
use tracing::{debug, warn};

use crate::bot::client::TelegramClients;
use crate::bot::commands::controls::{set_chat_paused, skip_in_chat, stop_in_chat};
use crate::bot::{
    build_caller_context, check_permission_with, render_queue_page, CallerContext, PermissionLevel,
};
use crate::contracts::PlayerSnapshot;
use crate::error::{AppError, AppResult};
use crate::player::AdvanceOutcome;
use crate::state::AppState;
use crate::ui::UiAction;

/// Pure callback action dispatcher shared by live Telegram updates and tests.
pub async fn handle_callback_data(
    state: &AppState,
    caller: CallerContext,
    message_id: i32,
    data: &str,
) -> AppResult<String> {
    handle_callback_data_with(state, None, caller, message_id, data).await
}

async fn handle_callback_data_with(
    state: &AppState,
    clients: Option<&TelegramClients>,
    caller: CallerContext,
    message_id: i32,
    data: &str,
) -> AppResult<String> {
    let Some(action) = UiAction::parse(data) else {
        return Ok(String::new());
    };
    let settings = state.chat_settings(caller.chat_id).await?;
    let lang = &settings.language;

    match action {
        UiAction::Close => handle_close(state, &caller, message_id).await,
        UiAction::QueuePage(page) => {
            handle_queue_page(state, &caller, message_id, lang, page).await
        }
        UiAction::SetLanguage(code) => {
            handle_set_language(state, clients, &caller, message_id, &code).await
        }
        UiAction::PlayerPause
        | UiAction::PlayerResume
        | UiAction::PlayerReplay
        | UiAction::PlayerSkip
        | UiAction::PlayerStop => {
            handle_player_action(state, clients, &caller, message_id, lang, action).await
        }
    }
}

async fn handle_close(
    state: &AppState,
    caller: &CallerContext,
    message_id: i32,
) -> AppResult<String> {
    check_permission_with(
        &state.config,
        state.repo.as_ref(),
        None,
        caller,
        PermissionLevel::Everyone,
    )
    .await?;
    state
        .responder
        .delete_message(caller.chat_id, message_id)
        .await?;
    Ok(String::new())
}

async fn handle_queue_page(
    state: &AppState,
    caller: &CallerContext,
    message_id: i32,
    lang: &str,
    page: usize,
) -> AppResult<String> {
    check_permission_with(
        &state.config,
        state.repo.as_ref(),
        None,
        caller,
        PermissionLevel::Everyone,
    )
    .await?;
    let snapshot = match state.existing_player(caller.chat_id).await {
        Some(p) => p.lock().await.snapshot(),
        None => PlayerSnapshot::default(),
    };
    let (text, buttons) = render_queue_page(&state.i18n, lang, &snapshot, page);
    state
        .responder
        .edit_message(caller.chat_id, message_id, text, buttons)
        .await?;
    Ok(String::new())
}

async fn handle_set_language(
    state: &AppState,
    clients: Option<&TelegramClients>,
    caller: &CallerContext,
    message_id: i32,
    code: &str,
) -> AppResult<String> {
    check_permission_with(
        &state.config,
        state.repo.as_ref(),
        clients,
        caller,
        PermissionLevel::ChatAdmin,
    )
    .await?;
    if !state.i18n.has_language(code) {
        return Err(AppError::Locale(format!("unknown language `{code}`")));
    }
    state.repo.set_chat_language(caller.chat_id, code).await?;
    let text = state.i18n.t(code, "language_set", &[("language", code)]);
    state
        .responder
        .edit_message(caller.chat_id, message_id, text.clone(), Vec::new())
        .await?;
    Ok(text)
}

async fn handle_player_action(
    state: &AppState,
    clients: Option<&TelegramClients>,
    caller: &CallerContext,
    message_id: i32,
    lang: &str,
    action: UiAction,
) -> AppResult<String> {
    check_permission_with(
        &state.config,
        state.repo.as_ref(),
        clients,
        caller,
        PermissionLevel::AdminOrAuth,
    )
    .await?;
    match action {
        UiAction::PlayerPause => {
            set_chat_paused(state, caller.chat_id, true).await?;
            Ok(state.i18n.t(lang, "paused", &[]))
        }
        UiAction::PlayerResume => {
            set_chat_paused(state, caller.chat_id, false).await?;
            Ok(state.i18n.t(lang, "resumed", &[]))
        }
        UiAction::PlayerReplay => {
            let p = state.require_player(caller.chat_id).await?;
            crate::player::seek(&p, &state.player_deps(), u64::MAX, false).await?;
            Ok(state.i18n.t(lang, "replayed", &[]))
        }
        UiAction::PlayerSkip => match skip_in_chat(state, caller.chat_id, None).await? {
            AdvanceOutcome::Playing(_) => Ok(state.i18n.t(lang, "skipped", &[])),
            AdvanceOutcome::Ended | AdvanceOutcome::Stale => {
                edit_stopped(state, caller.chat_id, message_id, lang).await
            }
        },
        UiAction::PlayerStop => {
            stop_in_chat(state, caller.chat_id).await?;
            edit_stopped(state, caller.chat_id, message_id, lang).await
        }
        _ => Ok(String::new()),
    }
}

async fn edit_stopped(
    state: &AppState,
    chat_id: i64,
    message_id: i32,
    lang: &str,
) -> AppResult<String> {
    let msg = state.i18n.t(lang, "stopped", &[]);
    state
        .responder
        .edit_message(chat_id, message_id, msg.clone(), Vec::new())
        .await?;
    Ok(msg)
}

/// Handle a live Telegram [`CallbackQuery`] update.
pub async fn handle_callback_query(
    state: &AppState,
    clients: &TelegramClients,
    query: CallbackQuery,
) {
    let tl::enums::Update::BotCallbackQuery(u) = &query.raw else {
        return;
    };
    let message_id = u.msg_id;
    let data = String::from_utf8_lossy(query.data()).into_owned();
    let user_name = query
        .sender()
        .and_then(|p| p.name())
        .unwrap_or("User")
        .to_string();
    let peer_ref = query.peer_ref().await.ok().flatten();
    let sender_ref = query.sender_ref().await.ok().flatten();
    let Some(caller) = build_caller_context(
        clients,
        peer_ref,
        sender_ref,
        query.peer_id(),
        query.sender_id(),
        user_name,
    )
    .await
    else {
        return;
    };
    let chat_id = caller.chat_id;

    match handle_callback_data_with(state, Some(clients), caller, message_id, &data).await {
        Ok(toast) => {
            let answer = if toast.is_empty() {
                query.answer()
            } else {
                query.answer().text(toast)
            };
            let _ = answer.send().await;
        }
        Err(err) => {
            match err {
                AppError::PermissionDenied | AppError::Blacklisted => {
                    debug!(chat_id, data = %data, error = %err, "Callback rejected");
                }
                _ => {
                    warn!(chat_id, data = %data, error = %err, "Callback action failed");
                }
            }
            let _ = query.answer().alert(err.user_message()).send().await;
        }
    }
}
