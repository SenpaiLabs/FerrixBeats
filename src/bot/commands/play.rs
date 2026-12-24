// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;

use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::bot::replied_media::{download_pending_media, RepliedMedia, MAX_REPLIED_MEDIA_BYTES};
use crate::bot::{send_image_with_fallback, send_localized_reply, CallerContext, PermissionLevel};
use crate::config::MediaSource;
use crate::contracts::{Track, TrackCandidate};
use crate::error::{AppError, AppResult};
use crate::media::cache::resolve_or_cache_media;
use crate::media::cookies::COOKIES_FILE;
use crate::media::files::{format_duration, validate_duration, TempFileGuard};
use crate::media::thumbnail::generate_thumbnail_png;
use crate::media::ytdlp;
use crate::media::ytdlp::DownloadLimits;
use crate::player::{self, play_or_enqueue, PlayOutcome};
use crate::state::AppState;
use crate::ui::{player_controls, InlineBtn};

use super::{require_caller, CommandArgs};

/// Handle `/play` and `/vplay` from a query, URL, or replied audio/video message.
pub async fn handle(mut cmd: CommandArgs<'_>) -> AppResult<()> {
    if let Err(err) = require_caller(&cmd, PermissionLevel::Everyone).await {
        cleanup_replied(cmd.replied_media.as_ref()).await;
        return Err(err);
    }

    let is_video = cmd.name == "vplay";
    if is_video && !cmd.state.config.video_play {
        cleanup_replied(cmd.replied_media.as_ref()).await;
        return cmd.reply("video_disabled", &[]).await;
    }

    let _job = match cmd.state.begin_chat_job(cmd.caller.chat_id) {
        Ok(guard) => guard,
        Err(err) => {
            cleanup_replied(cmd.replied_media.as_ref()).await;
            return Err(err);
        }
    };

    if let Some(replied) = cmd.replied_media.take() {
        return handle_replied_track(&cmd, replied).await;
    }
    let query = cmd.args.trim();
    if query.is_empty() {
        return Err(AppError::InvalidInput(
            "Provide a song name, link, or reply to an audio message.".to_string(),
        ));
    }

    let lang = cmd.state.chat_settings(cmd.caller.chat_id).await?.language;
    let mut status_id = send_progress(
        cmd.state,
        cmd.caller.chat_id,
        cmd.message_id,
        &lang,
        "searching",
        ("query", query),
    )
    .await;

    let probe_res = {
        let permit = cmd.state.acquire_ytdlp_permit().await;
        match permit {
            Ok(_permit) => {
                ytdlp::probe_track(&cmd.state.ytdlp_bin, query, Path::new(COOKIES_FILE)).await
            }
            Err(err) => Err(err),
        }
    };
    let candidate = match probe_res {
        Ok(c) => c,
        Err(err) => {
            return finish_progress(cmd.state, cmd.caller.chat_id, status_id, Err(err)).await
        }
    };
    if let Err(err) = validate_duration(
        candidate.duration_secs,
        cmd.state.config.duration_limit_secs,
    ) {
        return finish_progress(cmd.state, cmd.caller.chat_id, status_id, Err(err)).await;
    }

    edit_progress(
        cmd.state,
        cmd.caller.chat_id,
        &mut status_id,
        &lang,
        "downloading",
        ("title", &candidate.title),
    )
    .await;
    let res = play_candidate_in_chat(
        cmd.state,
        &cmd.caller,
        Some(cmd.message_id),
        candidate,
        is_video,
    )
    .await;
    finish_progress(cmd.state, cmd.caller.chat_id, status_id, res).await
}

async fn handle_replied_track(cmd: &CommandArgs<'_>, replied: RepliedMedia) -> AppResult<()> {
    if let RepliedMedia::Pending(p) = &replied {
        if p.size_bytes.is_some_and(|sz| sz > MAX_REPLIED_MEDIA_BYTES) {
            return Err(AppError::LimitExceeded(format!(
                "Attached media exceeds maximum size of {} MiB.",
                MAX_REPLIED_MEDIA_BYTES / (1024 * 1024)
            )));
        }
    }
    let duration_secs = match &replied {
        RepliedMedia::Ready(t) => t.duration_secs,
        RepliedMedia::Pending(p) => p.duration_secs,
    };
    if let Err(err) = validate_duration(duration_secs, cmd.state.config.duration_limit_secs) {
        cleanup_replied(Some(&replied)).await;
        return Err(err);
    }

    let (track, status_id) = match replied {
        RepliedMedia::Ready(t) => (t, None),
        RepliedMedia::Pending(p) => {
            let lang = cmd.state.chat_settings(cmd.caller.chat_id).await?.language;
            let status_id = send_progress(
                cmd.state,
                cmd.caller.chat_id,
                cmd.message_id,
                &lang,
                "downloading",
                ("title", &p.title),
            )
            .await;
            match download_pending_media(&cmd.state.config.downloads_dir, *p).await {
                Ok(track) => (track, status_id),
                Err(err) => {
                    return finish_progress(cmd.state, cmd.caller.chat_id, status_id, Err(err))
                        .await
                }
            }
        }
    };
    let path = track.local_path.clone();
    let res =
        enqueue_track_and_announce(cmd.state, cmd.caller.chat_id, Some(cmd.message_id), track)
            .await;
    if res.is_err() && cmd.state.file_refs.count(&path) == 0 {
        let _ = tokio::fs::remove_file(path).await;
    }
    finish_progress(cmd.state, cmd.caller.chat_id, status_id, res).await
}

async fn send_progress(
    state: &AppState,
    chat_id: i64,
    reply_to: i32,
    lang: &str,
    key: &str,
    var: (&str, &str),
) -> Option<i32> {
    let text = state.i18n.t(lang, key, &[var]);
    state
        .responder
        .send_message(chat_id, Some(reply_to), text, Vec::new())
        .await
        .ok()
}

async fn edit_progress(
    state: &AppState,
    chat_id: i64,
    status_id: &mut Option<i32>,
    lang: &str,
    key: &str,
    var: (&str, &str),
) {
    let Some(id) = *status_id else {
        return;
    };
    let text = state.i18n.t(lang, key, &[var]);
    if state
        .responder
        .edit_message(chat_id, id, text, Vec::new())
        .await
        .is_err()
    {
        *status_id = None;
    }
}

async fn finish_progress(
    state: &AppState,
    chat_id: i64,
    status_id: Option<i32>,
    res: AppResult<()>,
) -> AppResult<()> {
    match res {
        Ok(()) => {
            if let Some(id) = status_id {
                let _ = state.responder.delete_message(chat_id, id).await;
            }
            Ok(())
        }
        Err(err) => {
            if let Some(id) = status_id {
                if state
                    .responder
                    .edit_message(chat_id, id, err.user_message(), Vec::new())
                    .await
                    .is_ok()
                {
                    warn!(chat_id, error = %err, "/play failed after progress update");
                    return Ok(());
                }
            }
            Err(err)
        }
    }
}

async fn cleanup_replied(replied: Option<&RepliedMedia>) {
    if let Some(RepliedMedia::Ready(t)) = replied {
        let _ = tokio::fs::remove_file(&t.local_path).await;
    }
}

/// Send an image from [`AppState`] with primary/fallback resolution and plain-text fallback.
pub(super) async fn send_state_image(
    state: &AppState,
    chat_id: i64,
    reply_to: Option<i32>,
    primary: Option<&MediaSource>,
    fallback: Option<&MediaSource>,
    caption: String,
    buttons: Vec<Vec<InlineBtn>>,
) -> AppResult<()> {
    send_image_with_fallback(
        state.responder.as_ref(),
        &state.http,
        &state.config.downloads_dir,
        chat_id,
        reply_to,
        primary,
        fallback,
        caption,
        buttons,
    )
    .await
}

/// Resolve a [`TrackCandidate`] via cache or `yt-dlp`, enforce limits, enqueue, and announce.
pub async fn play_candidate_in_chat(
    state: &AppState,
    caller: &CallerContext,
    reply_to: Option<i32>,
    candidate: TrackCandidate,
    is_video: bool,
) -> AppResult<()> {
    play_candidate_internal(state, caller, reply_to, candidate, is_video, None).await
}

/// Resolve and enqueue a playlist track in the background, stopping if `cancel` fires.
pub(crate) async fn play_candidate_for_playlist(
    state: &AppState,
    caller: &CallerContext,
    reply_to: Option<i32>,
    candidate: TrackCandidate,
    is_video: bool,
    load_id: u64,
    cancel: &CancellationToken,
) -> AppResult<()> {
    play_candidate_internal(
        state,
        caller,
        reply_to,
        candidate,
        is_video,
        Some((load_id, cancel)),
    )
    .await
}

async fn play_candidate_internal(
    state: &AppState,
    caller: &CallerContext,
    reply_to: Option<i32>,
    candidate: TrackCandidate,
    is_video: bool,
    playlist_guard: Option<(u64, &CancellationToken)>,
) -> AppResult<()> {
    validate_duration(candidate.duration_secs, state.config.duration_limit_secs)?;
    // Check before downloading: a full queue would throw the finished file away.
    if state.queue_slots_left(caller.chat_id).await == 0 {
        return Err(AppError::LimitExceeded(format!(
            "Queue is full (limit {} tracks).",
            state.config.queue_limit
        )));
    }
    let fetch_fut = resolve_or_cache_media(
        state.repo.as_ref(),
        state.storage_channel.as_deref(),
        state.config.storage_id,
        &state.ytdlp_bin,
        &state.ffmpeg_bin,
        Path::new(COOKIES_FILE),
        &state.config.downloads_dir,
        &candidate,
        is_video,
        Some(state.ytdlp_semaphore.as_ref()),
        DownloadLimits::from_config(&state.config),
    );
    let local_path = match playlist_guard {
        Some((_, cancel)) => {
            tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(crate::error::AppError::Media(
                        "playlist loading cancelled".to_string(),
                    ));
                }
                res = fetch_fut => res?,
            }
        }
        None => fetch_fut.await?,
    };

    let track = Track {
        video_id: candidate.video_id,
        title: candidate.title,
        duration_secs: candidate.duration_secs,
        thumbnail_url: candidate.thumbnail_url,
        webpage_url: Some(candidate.webpage_url),
        local_path,
        requested_by_id: caller.user_id,
        requested_by_name: caller.user_name.clone(),
        is_video,
    };

    if let Some((load_id, cancel)) = playlist_guard {
        let player = state.player_for(caller.chat_id).await;
        let deps = state.player_deps();
        return match player::enqueue_for_playlist(&player, &deps, track, load_id, cancel).await? {
            PlayOutcome::Started(t) => {
                announce_now_playing(state, caller.chat_id, reply_to, &t).await
            }
            PlayOutcome::Queued { track, position } => {
                send_queued_reply(state, caller.chat_id, reply_to, &track, position).await
            }
        };
    }

    enqueue_track_and_announce(state, caller.chat_id, reply_to, track).await
}

pub async fn probe_and_play(
    state: &AppState,
    caller: &CallerContext,
    reply_to: Option<i32>,
    query: &str,
    is_video: bool,
) -> AppResult<()> {
    let candidate = {
        let _permit = state.acquire_ytdlp_permit().await?;
        ytdlp::probe_track(&state.ytdlp_bin, query, Path::new(COOKIES_FILE)).await?
    };
    play_candidate_in_chat(state, caller, reply_to, candidate, is_video).await
}

pub async fn enqueue_track_and_announce(
    state: &AppState,
    chat_id: i64,
    reply_to: Option<i32>,
    track: Track,
) -> AppResult<()> {
    let player = state.player_for(chat_id).await;
    let deps = state.player_deps();
    match play_or_enqueue(&player, &deps, track).await? {
        PlayOutcome::Started(track) => announce_now_playing(state, chat_id, reply_to, &track).await,
        PlayOutcome::Queued { track, position } => {
            send_queued_reply(state, chat_id, reply_to, &track, position).await
        }
    }
}

async fn send_queued_reply(
    state: &AppState,
    chat_id: i64,
    reply_to: Option<i32>,
    track: &Track,
    position: usize,
) -> AppResult<()> {
    let pos_s = position.to_string();
    let dur_s = format_duration(track.duration_secs);
    send_localized_reply(
        state.responder.as_ref(),
        &state.i18n,
        state.repo.as_ref(),
        &state.config.default_lang,
        chat_id,
        reply_to,
        "queued",
        &[
            ("position", &pos_s),
            ("title", &track.title),
            ("duration", &dur_s),
        ],
        Vec::new(),
    )
    .await
}

pub async fn announce_now_playing(
    state: &AppState,
    chat_id: i64,
    reply_to: Option<i32>,
    track: &Track,
) -> AppResult<()> {
    let settings = state.chat_settings(chat_id).await?;
    let dur_s = format_duration(track.duration_secs);
    let buttons = player_controls();
    let caption = state.i18n.t(
        &settings.language,
        "now_playing",
        &[
            ("title", &track.title),
            ("duration", &dur_s),
            ("requester", &track.requested_by_name),
        ],
    );

    let generated_png = if state.config.thumbnail_gen {
        generate_thumbnail_png(
            &state.http,
            track.thumbnail_url.as_deref(),
            state.config.ui.default_thumb.as_ref(),
            &state.config.downloads_dir,
            &track.video_id,
        )
        .await
        .ok()
        .map(TempFileGuard::new)
    } else {
        None
    };
    let primary = generated_png
        .as_ref()
        .map(|g| MediaSource::Local(g.path().to_path_buf()));
    let fallback = if primary.is_some() {
        None
    } else {
        state.config.ui.default_thumb.as_ref()
    };

    send_state_image(
        state,
        chat_id,
        reply_to,
        primary.as_ref(),
        fallback,
        caption,
        buttons,
    )
    .await
}
