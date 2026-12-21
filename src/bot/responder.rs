// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::{Path, PathBuf};

use grammers_client::media::Media;
use grammers_client::message::{Button, InputMessage, ReplyMarkup};
use grammers_client::InvocationError;
use tracing::warn;

use crate::bot::client::TelegramClients;
use crate::contracts::{BoxFuture, ChatResponder, StorageChannel};
use crate::error::{AppError, AppResult};
use crate::media::files::TempFileGuard;
use crate::ui::{InlineBtn, InlineBtnKind};

fn to_grammers_buttons(rows: Vec<Vec<InlineBtn>>) -> Option<ReplyMarkup> {
    if rows.is_empty() {
        return None;
    }
    let mapped: Vec<Vec<Button>> = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|btn| match btn.kind {
                    InlineBtnKind::Callback(data) => Button::data(btn.text, data.into_bytes()),
                    InlineBtnKind::Url(url) => Button::url(btn.text, url),
                    InlineBtnKind::SwitchInlineCurrentChat(query) => {
                        Button::switch(btn.text, query)
                    }
                })
                .collect()
        })
        .collect();
    Some(ReplyMarkup::from_buttons(&mapped))
}

/// Build an [`InputMessage`] with optional reply target and inline buttons.
pub(crate) fn build_input_message(
    text: String,
    reply_to: Option<i32>,
    buttons: Vec<Vec<InlineBtn>>,
) -> InputMessage {
    let mut msg = InputMessage::new().text(text).reply_to(reply_to);
    if let Some(markup) = to_grammers_buttons(buttons) {
        msg = msg.reply_markup(markup);
    }
    msg
}

impl ChatResponder for TelegramClients {
    fn send_message(
        &self,
        chat_id: i64,
        reply_to: Option<i32>,
        text: String,
        buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'_, AppResult<i32>> {
        Box::pin(async move {
            let peer = self.resolve_peer_ref(chat_id).await?;
            let msg = build_input_message(text, reply_to, buttons);
            let sent = self.bot.send_message(peer, msg).await?;
            Ok(sent.id())
        })
    }

    fn try_send_cached_photo<'a>(
        &'a self,
        chat_id: i64,
        reply_to: Option<i32>,
        cache_key: &'a str,
        caption: String,
        buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'a, AppResult<bool>> {
        Box::pin(async move {
            let Some(cached) = self.get_cached_photo(cache_key).await else {
                return Ok(false);
            };
            let peer = self.resolve_peer_ref(chat_id).await?;
            let msg = build_input_message(caption, reply_to, buttons).media(cached);
            match self.bot.send_message(peer, msg).await {
                Ok(_) => Ok(true),
                Err(InvocationError::Rpc(ref rpc))
                    if rpc.name.contains("FILE_REFERENCE") || rpc.name.contains("MEDIA_EMPTY") =>
                {
                    warn!(cache_key, rpc = %rpc.name, "Cached photo reference expired; refreshing");
                    self.evict_cached_photo(cache_key).await;
                    Ok(false)
                }
                Err(err) => {
                    if matches!(err, InvocationError::Rpc(ref rpc) if rpc.code == 400) {
                        self.evict_cached_photo(cache_key).await;
                    }
                    Err(err.into())
                }
            }
        })
    }

    fn send_photo_cached(
        &self,
        chat_id: i64,
        reply_to: Option<i32>,
        cache_key: Option<String>,
        image_path: PathBuf,
        caption: String,
        buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            let peer = self.resolve_peer_ref(chat_id).await?;
            let uploaded = self.bot.upload_file(&image_path).await?;
            let msg = build_input_message(caption, reply_to, buttons).photo(uploaded);
            let sent = self.bot.send_message(peer, msg).await?;
            if let (Some(key), Some(photo)) = (cache_key, sent.photo()) {
                self.cache_photo(key, photo.to_raw_input_media()).await;
            }
            Ok(())
        })
    }

    fn edit_message(
        &self,
        chat_id: i64,
        message_id: i32,
        text: String,
        buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            let peer = self.resolve_peer_ref(chat_id).await?;
            let msg = build_input_message(text, None, buttons);
            match self.bot.edit_message(peer, message_id, msg).await {
                Ok(_) => Ok(()),
                Err(InvocationError::Rpc(ref rpc)) if rpc.is("MESSAGE_NOT_MODIFIED") => Ok(()),
                Err(err) => Err(err.into()),
            }
        })
    }

    fn delete_message(&self, chat_id: i64, message_id: i32) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            let peer = self.resolve_peer_ref(chat_id).await?;
            self.bot.delete_messages(peer, &[message_id]).await?;
            Ok(())
        })
    }
}

impl StorageChannel for TelegramClients {
    fn download_cached_message<'a>(
        &'a self,
        storage_id: i64,
        message_id: i32,
        dest: &'a Path,
    ) -> BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            let peer = self.resolve_peer_ref(storage_id).await?;
            let msgs = self.bot.get_messages_by_id(peer, &[message_id]).await?;
            let msg = msgs
                .into_iter()
                .flatten()
                .next()
                .ok_or_else(|| AppError::Media("cached message not found".to_string()))?;
            let mut dest_guard = TempFileGuard::new(dest.to_path_buf());
            let ok = msg.download_media(dest).await?;
            if !ok {
                return Err(AppError::Media("cached message had no media".to_string()));
            }
            dest_guard.disarm();
            Ok(())
        })
    }

    fn upload_cached_file<'a>(
        &'a self,
        storage_id: i64,
        file_path: &'a Path,
        title: &'a str,
        duration_secs: u64,
        is_video: bool,
    ) -> BoxFuture<'a, AppResult<(i32, String)>> {
        Box::pin(async move {
            let peer = self.resolve_peer_ref(storage_id).await?;
            let uploaded = self.bot.upload_file(file_path).await?;
            let kind = if is_video { "video" } else { "audio" };
            let caption = format!("{title} [{kind}, {duration_secs}s]");
            let sent = self
                .bot
                .send_message(peer, InputMessage::new().text(caption).document(uploaded))
                .await?;
            let file_id = match sent.media() {
                Some(Media::Document(doc)) => doc.id().to_string(),
                _ => sent.id().to_string(),
            };
            Ok((sent.id(), file_id))
        })
    }
}
