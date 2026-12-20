// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::{Path, PathBuf};

use grammers_client::media::{Document, Media};
use grammers_client::message::Message as ClientMessage;
use grammers_client::update::Message as UpdateMessage;
use grammers_tl_types as tl;

use crate::bot::CallerContext;
use crate::contracts::Track;
use crate::error::{AppError, AppResult};
use crate::media::files::next_unique_suffix;
use crate::state::AppState;

/// Maximum allowed Telegram replied media attachment size (100 MiB).
pub const MAX_REPLIED_MEDIA_BYTES: usize = 100 * 1024 * 1024;

/// Metadata for a replied Telegram media document whose download is deferred until checks pass.
#[derive(Debug, Clone)]
pub struct PendingRepliedDoc {
    message: ClientMessage,
    pub video_id: String,
    pub title: String,
    pub duration_secs: u64,
    pub size_bytes: Option<usize>,
    pub chat_id: i64,
    pub user_id: i64,
    pub user_name: String,
    pub is_video: bool,
}

/// Attached audio/video input for `/play` or `/vplay` (either ready local `Track` in tests or deferred Telegram doc).
#[derive(Debug, Clone)]
pub enum RepliedMedia {
    Ready(Track),
    Pending(Box<PendingRepliedDoc>),
}

/// Inspect a replied Telegram audio/video message without downloading media yet.
pub(super) async fn prepare_replied_media(
    state: &AppState,
    caller: &CallerContext,
    msg: &UpdateMessage,
    cmd_name: &str,
    args: &str,
) -> Option<RepliedMedia> {
    let allows_reply = cmd_name == "play" || (cmd_name == "vplay" && state.config.video_play);
    if !allows_reply || !args.is_empty() {
        return None;
    }
    let replied = msg.get_reply().await.ok().flatten()?;
    let Media::Document(doc) = replied.media()? else {
        return None;
    };
    let (title, duration_secs, is_video) = extract_doc_metadata(&doc, cmd_name == "vplay")?;
    Some(RepliedMedia::Pending(Box::new(PendingRepliedDoc {
        video_id: format!("tg_{}", doc.id()),
        size_bytes: doc.size(),
        message: replied,
        title,
        duration_secs,
        chat_id: caller.chat_id,
        user_id: caller.user_id,
        user_name: caller.user_name.clone(),
        is_video,
    })))
}

/// Download a previously inspected Telegram attachment into `downloads_dir`.
pub(crate) async fn download_pending_media(
    downloads_dir: &Path,
    pending: PendingRepliedDoc,
) -> AppResult<Track> {
    tokio::fs::create_dir_all(downloads_dir).await?;
    let dest: PathBuf = downloads_dir.join(format!(
        "{}_{}_{}.media",
        pending.video_id,
        pending.chat_id,
        next_unique_suffix()
    ));
    let ok = match pending.message.download_media(&dest).await {
        Ok(ok) => ok,
        Err(err) => {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err(AppError::Media(format!(
                "failed to download replied media: {err}"
            )));
        }
    };
    if !ok {
        let _ = tokio::fs::remove_file(&dest).await;
        return Err(AppError::Media(
            "replied message did not contain downloadable media".to_string(),
        ));
    }
    Ok(Track {
        video_id: pending.video_id,
        title: pending.title,
        duration_secs: pending.duration_secs,
        thumbnail_url: None,
        webpage_url: None,
        local_path: dest,
        requested_by_id: pending.user_id,
        requested_by_name: pending.user_name,
        is_video: pending.is_video,
    })
}

pub(crate) fn extract_doc_metadata(doc: &Document, is_vplay: bool) -> Option<(String, u64, bool)> {
    let tl::enums::Document::Document(d) = doc.raw.document.as_ref()? else {
        return None;
    };
    let mut title = doc.name().unwrap_or("Telegram Audio").to_string();
    let mut dur = 0u64;
    let mut has_media_attr = false;
    for attr in &d.attributes {
        match attr {
            tl::enums::DocumentAttribute::Audio(a) => {
                has_media_attr = true;
                dur = u64::try_from(a.duration).unwrap_or(0);
                if let Some(ref t) = a.title {
                    title.clone_from(t);
                }
            }
            tl::enums::DocumentAttribute::Video(v) => {
                has_media_attr = true;
                dur = if v.duration.is_finite() && v.duration >= 0.0 {
                    v.duration.round() as u64
                } else {
                    0
                };
            }
            tl::enums::DocumentAttribute::Sticker(_) => return None,
            _ => {}
        }
    }
    let mime = d.mime_type.trim().to_ascii_lowercase();
    let has_media_mime = mime.starts_with("audio/") || mime.starts_with("video/");
    if !has_media_attr && !has_media_mime {
        return None;
    }
    Some((title, dur, is_vplay))
}
