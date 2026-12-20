// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;

use reqwest::Client as HttpClient;
use tracing::warn;

use crate::config::MediaSource;
use crate::contracts::{BotRepo, ChatResponder, PlayerSnapshot, Track};
use crate::error::AppResult;
use crate::i18n::I18n;
use crate::media::files::{format_duration, next_unique_suffix, TempFileGuard};
use crate::media::thumbnail::{fetch_media_source_bytes, normalize_telegram_photo};
use crate::player::state::paginate_bounds;
use crate::ui::queue_page_buttons;
use crate::ui::{close_button, InlineBtn};

/// Render `key` in a pre-resolved `lang` and send to `chat_id` without re-querying chat settings.
#[allow(clippy::too_many_arguments)]
pub async fn send_localized_with_lang(
    responder: &dyn ChatResponder,
    i18n: &I18n,
    lang: &str,
    chat_id: i64,
    reply_to: Option<i32>,
    key: &str,
    vars: &[(&str, &str)],
    buttons: Vec<Vec<InlineBtn>>,
) -> AppResult<()> {
    let text = i18n.t(lang, key, vars);
    responder
        .send_message(chat_id, reply_to, text, buttons)
        .await
        .map(|_| ())
}

/// Resolve the chat's language, render `key` with English fallback, and send to `chat_id`.
#[allow(clippy::too_many_arguments)]
pub async fn send_localized_reply(
    responder: &dyn ChatResponder,
    i18n: &I18n,
    repo: &dyn BotRepo,
    default_lang: &str,
    chat_id: i64,
    reply_to: Option<i32>,
    key: &str,
    vars: &[(&str, &str)],
    buttons: Vec<Vec<InlineBtn>>,
) -> AppResult<()> {
    let settings = repo.get_chat_settings(chat_id, default_lang).await?;
    send_localized_with_lang(
        responder,
        i18n,
        &settings.language,
        chat_id,
        reply_to,
        key,
        vars,
        buttons,
    )
    .await
}

/// Send `primary` image (local file or HTTP URL), falling back to `fallback` and then plain text.
#[allow(clippy::too_many_arguments)]
pub async fn send_image_with_fallback(
    responder: &dyn ChatResponder,
    http: &HttpClient,
    downloads_dir: &Path,
    chat_id: i64,
    reply_to: Option<i32>,
    primary: Option<&MediaSource>,
    fallback: Option<&MediaSource>,
    caption: String,
    buttons: Vec<Vec<InlineBtn>>,
) -> AppResult<()> {
    for (idx, candidate) in [primary, fallback].into_iter().flatten().enumerate() {
        if idx == 1 && primary == Some(candidate) {
            continue;
        }
        if try_send_source(
            responder,
            http,
            downloads_dir,
            chat_id,
            reply_to,
            candidate,
            caption.clone(),
            buttons.clone(),
        )
        .await
        {
            return Ok(());
        }
    }
    responder
        .send_message(chat_id, reply_to, caption, buttons)
        .await
        .map(|_| ())
}

fn is_ephemeral_thumb(path: &Path, downloads_dir: &Path) -> bool {
    path.starts_with(downloads_dir)
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("thumb_"))
}

#[allow(clippy::too_many_arguments)]
async fn try_send_source(
    responder: &dyn ChatResponder,
    http: &HttpClient,
    downloads_dir: &Path,
    chat_id: i64,
    reply_to: Option<i32>,
    source: &MediaSource,
    caption: String,
    buttons: Vec<Vec<InlineBtn>>,
) -> bool {
    let cache_key = match source {
        MediaSource::Url(url) => Some(format!("url:{url}")),
        MediaSource::Local(path) if !is_ephemeral_thumb(path, downloads_dir) => {
            Some(format!("file:{}", path.display()))
        }
        MediaSource::Local(_) => None,
    };
    if let Some(ref key) = cache_key {
        match responder
            .try_send_cached_photo(chat_id, reply_to, key, caption.clone(), buttons.clone())
            .await
        {
            Ok(true) => return true,
            Ok(false) => {}
            Err(err) => {
                warn!(error = %err, "Failed to send cached photo; falling back");
                return false;
            }
        }
    }
    let local_to_send = match source {
        MediaSource::Local(path) => {
            if !path.is_file() {
                warn!(path = %path.display(), "Configured image file is missing; falling back");
                return false;
            }
            None
        }
        MediaSource::Url(url) => {
            let Some(bytes) = fetch_media_source_bytes(http, source).await else {
                warn!(url = %url, "Failed to download remote image; falling back");
                return false;
            };
            let Some((ext, normalized)) = normalize_telegram_photo(bytes) else {
                warn!(url = %url, "Downloaded remote image could not be decoded for Telegram");
                return false;
            };
            if tokio::fs::create_dir_all(downloads_dir).await.is_err() {
                return false;
            }
            let tmp = downloads_dir.join(format!("img_{}.{}", next_unique_suffix(), ext));
            let guard = TempFileGuard::new(tmp.clone());
            if tokio::fs::write(&tmp, &normalized).await.is_err() {
                return false;
            }
            Some(guard)
        }
    };
    let send_path = local_to_send
        .as_ref()
        .map(|g| g.path().to_path_buf())
        .or_else(|| source.local_path().map(Path::to_path_buf));
    let Some(path) = send_path else {
        return false;
    };
    match responder
        .send_photo_cached(chat_id, reply_to, cache_key, path, caption, buttons)
        .await
    {
        Ok(()) => true,
        Err(err) => {
            warn!(error = %err, "Failed to send photo; falling back");
            false
        }
    }
}

/// Build localized `/queue` text and pagination buttons for a chat snapshot.
pub fn render_queue_page(
    i18n: &I18n,
    lang: &str,
    snapshot: &PlayerSnapshot,
    page: usize,
) -> (String, Vec<Vec<InlineBtn>>) {
    let Some(ref current) = snapshot.current else {
        return (
            i18n.t(lang, "queue_empty", &[]),
            vec![vec![close_button(i18n, lang)]],
        );
    };

    const PER_PAGE: usize = 8;
    let (start, clamped, total_pages) = paginate_bounds(snapshot.queued.len(), page, PER_PAGE);
    let items = format_queue_items(&snapshot.queued, start, PER_PAGE);
    let current_desc = format!(
        "{} [{} / {}]",
        current.title,
        format_duration(snapshot.position_secs),
        format_duration(current.duration_secs)
    );
    let page_s = clamped.to_string();
    let total_s = total_pages.to_string();
    let text = i18n.t(
        lang,
        "queue_header",
        &[
            ("page", &page_s),
            ("total_pages", &total_s),
            ("current", &current_desc),
            ("items", &items),
        ],
    );
    (text, queue_page_buttons(i18n, lang, clamped, total_pages))
}

fn format_queue_items(queued: &[Track], start: usize, per_page: usize) -> String {
    if queued.is_empty() {
        return "(empty)".to_string();
    }
    queued
        .iter()
        .skip(start)
        .take(per_page)
        .enumerate()
        .map(|(i, t)| {
            format!(
                "{}. {} ({})",
                start + i + 1,
                t.title,
                format_duration(t.duration_secs)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
