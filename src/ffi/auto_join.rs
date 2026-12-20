// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::future::Future;

use grammers_client::Client;
use grammers_mtsender::InvocationError;
use grammers_session::types::PeerRef;
use grammers_tl_types as tl;
use tokio::sync::RwLock;
use tokio::time::{Duration, Instant};
use tracing::{info, warn};

use crate::bot::client::resolve_peer_with;
use crate::error::{AppError, AppResult};
use crate::media::files::bounded_insert;

pub(super) const MAX_ASSISTANT_PEERS: usize = 5_000;
pub(crate) const DIALOG_SCAN_NEGATIVE_TTL: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(crate) struct NegativeScanCache {
    pub(crate) entries: RwLock<HashMap<i64, Instant>>,
}

impl NegativeScanCache {
    pub(crate) async fn remaining_wait_secs(&self, chat_id: i64) -> Option<u64> {
        let now = Instant::now();
        self.entries
            .read()
            .await
            .get(&chat_id)
            .and_then(|expires_at| {
                if now < *expires_at {
                    let rem = expires_at.saturating_duration_since(now);
                    Some(
                        rem.as_secs()
                            .saturating_add(u64::from(rem.subsec_nanos() > 0))
                            .max(1),
                    )
                } else {
                    None
                }
            })
    }

    pub(crate) async fn record_miss(&self, chat_id: i64) {
        let now = Instant::now();
        let mut map = self.entries.write().await;
        map.retain(|_, exp| now < *exp);
        bounded_insert(
            &mut map,
            MAX_ASSISTANT_PEERS,
            chat_id,
            now + DIALOG_SCAN_NEGATIVE_TTL,
        );
    }

    pub(crate) async fn clear(&self, chat_id: i64) {
        if self.entries.read().await.contains_key(&chat_id) {
            self.entries.write().await.remove(&chat_id);
        }
    }
}

fn append_retry_wait(err: AppError, wait_secs: u64) -> AppError {
    match err {
        AppError::Media(msg) => AppError::Media(format!("{msg} (retry in ~{wait_secs} s)")),
        other => AppError::Media(format!(
            "{} (retry in ~{wait_secs} s)",
            other.user_message()
        )),
    }
}

pub(super) async fn ensure_peer_via_dialogs_fallback<FindDialogs, FindDialogsFut>(
    chat_id: i64,
    neg_cache: &NegativeScanCache,
    join_err: AppError,
    find_in_dialogs: FindDialogs,
) -> AppResult<()>
where
    FindDialogs: FnOnce() -> FindDialogsFut,
    FindDialogsFut: Future<Output = AppResult<bool>>,
{
    if let Some(wait_secs) = neg_cache.remaining_wait_secs(chat_id).await {
        return Err(append_retry_wait(join_err, wait_secs));
    }
    if find_in_dialogs().await? {
        neg_cache.clear(chat_id).await;
        Ok(())
    } else {
        neg_cache.record_miss(chat_id).await;
        Err(join_err)
    }
}

pub(crate) async fn fetch_call_with_fallback<
    T,
    TryFetch,
    TryFetchFut,
    AutoJoin,
    AutoJoinFut,
    FindDialogs,
    FindDialogsFut,
>(
    chat_id: i64,
    neg_cache: &NegativeScanCache,
    mut try_fetch: TryFetch,
    auto_join: AutoJoin,
    find_in_dialogs: FindDialogs,
) -> AppResult<(T, bool)>
where
    TryFetch: FnMut() -> TryFetchFut,
    TryFetchFut: Future<Output = AppResult<T>>,
    AutoJoin: FnOnce() -> AutoJoinFut,
    AutoJoinFut: Future<Output = AppResult<()>>,
    FindDialogs: FnOnce() -> FindDialogsFut,
    FindDialogsFut: Future<Output = AppResult<bool>>,
{
    match try_fetch().await {
        Ok(call) => {
            neg_cache.clear(chat_id).await;
            return Ok((call, false));
        }
        Err(err) if is_assistant_joinable_error(&err) => {}
        Err(err) => return Err(err),
    }

    match auto_join().await {
        Ok(()) => {
            neg_cache.clear(chat_id).await;
            Ok((try_fetch().await?, true))
        }
        Err(join_err) if is_invite_permission_error(&join_err) => {
            ensure_peer_via_dialogs_fallback(chat_id, neg_cache, join_err, find_in_dialogs).await?;
            Ok((try_fetch().await?, true))
        }
        Err(join_err) => Err(join_err),
    }
}

pub(crate) fn is_invite_permission_error(err: &AppError) -> bool {
    match err {
        AppError::TelegramRpc(rpc) => matches!(
            rpc.name.as_str(),
            "CHAT_ADMIN_REQUIRED"
                | "CHAT_WRITE_FORBIDDEN"
                | "RIGHT_FORBIDDEN"
                | "CHAT_RESTRICTED"
                | "INVITE_FORBIDDEN"
        ),
        AppError::Media(msg) => {
            msg.contains("Invite Users via Link")
                || msg.contains("Could not create a group invite link")
                || msg.contains("approve its join request")
        }
        _ => false,
    }
}

pub(crate) fn select_assistant_index(chat_id: i64, assistants_len: usize) -> usize {
    (chat_id.unsigned_abs() as usize) % assistants_len
}

pub(crate) fn is_peer_resolution_error(err: &AppError) -> bool {
    match err {
        AppError::TelegramRpc(rpc) => matches!(
            rpc.name.as_str(),
            "CHANNEL_INVALID" | "CHANNEL_PRIVATE" | "CHAT_INVALID" | "PEER_ID_INVALID"
        ),
        AppError::Telegram(msg) => msg.contains("missing peer access hash"),
        _ => false,
    }
}

pub(crate) fn is_assistant_joinable_error(err: &AppError) -> bool {
    match err {
        AppError::TelegramRpc(rpc) => matches!(
            rpc.name.as_str(),
            "CHANNEL_PRIVATE"
                | "CHANNEL_INVALID"
                | "CHAT_INVALID"
                | "CHAT_FORBIDDEN"
                | "USER_NOT_PARTICIPANT"
                | "JOIN_AS_PEER_INVALID"
        ),
        AppError::Telegram(msg) => msg.contains("missing peer access hash"),
        _ => false,
    }
}

pub(crate) fn map_invite_export_error(err: InvocationError) -> AppError {
    match err {
        InvocationError::Rpc(ref rpc)
            if matches!(
                rpc.name.as_str(),
                "CHAT_ADMIN_REQUIRED" | "CHAT_WRITE_FORBIDDEN" | "RIGHT_FORBIDDEN"
            ) =>
        {
            AppError::Media(
                "Assistant is not in this group and the bot lacks the \"Invite Users via Link\" admin permission. Grant invite permission or add the assistant account manually.".to_string(),
            )
        }
        other => other.into(),
    }
}

pub(crate) fn extract_connection_params(updates: tl::enums::Updates) -> String {
    if let tl::enums::Updates::Updates(u) = updates {
        for upd in u.updates {
            if let tl::enums::Update::GroupCallConnection(conn) = upd {
                let tl::enums::DataJson::Json(json) = conn.params;
                return json.data;
            }
        }
    }
    "{\"transport\": null}".to_string()
}

/// Attempt to join `assistant` to `chat_id` via public `@username` or a single-use invite link.
/// Returns `Ok(Some(peer_ref))` when the joined peer handle is immediately known, or `Ok(None)`
/// when the caller should refresh the peer cache from dialogs.
pub(super) async fn join_assistant_to_chat(
    bot: Option<&Client>,
    bot_peer_refs: Option<&RwLock<HashMap<i64, PeerRef>>>,
    assistant: &Client,
    chat_id: i64,
) -> AppResult<Option<PeerRef>> {
    if chat_id >= 0 {
        return Err(AppError::Ffi(
            "voice chat streaming requires a group or channel".to_string(),
        ));
    }
    let Some(bot) = bot else {
        return Err(AppError::Media(
            "Music assistant is not in this group. Please add the assistant to the chat and try again.".to_string(),
        ));
    };
    let bot_chat_ref = if let Some(cache) = bot_peer_refs {
        if let Some(cached) = cache.read().await.get(&chat_id).copied() {
            cached
        } else {
            resolve_peer_with(bot, chat_id).await?
        }
    } else {
        resolve_peer_with(bot, chat_id).await?
    };

    if let Ok(bot_peer) = bot.resolve_peer(bot_chat_ref).await {
        if let Some(username) = bot_peer.username() {
            if let Ok(Some(ast_peer)) = assistant.resolve_username(username).await {
                if let Ok(Some(ast_ref)) = ast_peer.to_ref().await {
                    match assistant.join_chat(ast_ref).await {
                        Ok(_) => {
                            info!(chat_id, username, "Assistant auto-joined public chat");
                            return Ok(Some(ast_ref));
                        }
                        Err(InvocationError::Rpc(ref rpc))
                            if rpc.name == "USER_ALREADY_PARTICIPANT" =>
                        {
                            return Ok(Some(ast_ref));
                        }
                        Err(err) => {
                            warn!(chat_id, error = %err, "Public @username join failed; trying invite link");
                        }
                    }
                }
            }
        }
    }

    let exported = bot
        .invoke(&tl::functions::messages::ExportChatInvite {
            legacy_revoke_permanent: false,
            request_needed: false,
            peer: bot_chat_ref.into(),
            expire_date: None,
            usage_limit: Some(1),
            title: Some("Ferrix Music Assistant".to_string()),
            subscription_pricing: None,
        })
        .await
        .map_err(map_invite_export_error)?;

    let link = match exported {
        tl::enums::ExportedChatInvite::ChatInviteExported(c) => c.link,
        _ => {
            return Err(AppError::Media(
                "Could not create a group invite link for the music assistant. Add the assistant manually or grant \"Invite Users via Link\" permission.".to_string(),
            ))
        }
    };

    match assistant.accept_invite_link(&link).await {
        Ok(Some(joined_peer)) => {
            info!(chat_id, "Assistant auto-joined chat via invite link");
            Ok(joined_peer.to_ref().await.ok().flatten())
        }
        Ok(None) => {
            info!(chat_id, "Assistant accepted invite link");
            Ok(None)
        }
        Err(InvocationError::Rpc(ref rpc)) if rpc.name == "USER_ALREADY_PARTICIPANT" => Ok(None),
        Err(InvocationError::Rpc(ref rpc)) if rpc.name == "INVITE_REQUEST_SENT" => {
            Err(AppError::Media(
                "The assistant requested to join this group. Please approve its join request and run /play again.".to_string(),
            ))
        }
        Err(err) => Err(err.into()),
    }
}
