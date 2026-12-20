// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::future::Future;
use std::path::Path;

use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::bot::{CallerContext, PermissionLevel};
use crate::contracts::TrackCandidate;
use crate::error::{AppError, AppResult};
use crate::media::cookies::COOKIES_FILE;
use crate::media::files::validate_duration;
use crate::media::ytdlp;
use crate::models::PlaylistTrack;
use crate::state::AppState;

use super::play::play_candidate_for_playlist;
use super::{join_or_none, play_candidate_in_chat, require_caller, CommandArgs};

/// `/playlist <save|list|play|delete>` — personal playlists (capped at `playlist_limit`).
pub async fn handle(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Everyone).await?;

    let mut parts = cmd.args.splitn(3, char::is_whitespace);
    let sub = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let name = parts.next().unwrap_or("").trim();
    let query = parts.next().unwrap_or("").trim();

    match sub.as_str() {
        "list" | "" => list_user_playlists(&cmd).await,
        "save" => save_to_playlist(&cmd, name, query).await,
        "play" => play_saved_playlist(&cmd, name).await,
        "delete" | "del" => delete_saved_playlist(&cmd, name).await,
        _ => Err(AppError::InvalidInput(
            "Usage: /playlist <list|save <name> [song]|play <name>|delete <name>>".to_string(),
        )),
    }
}

async fn list_user_playlists(cmd: &CommandArgs<'_>) -> AppResult<()> {
    let playlists = cmd.state.repo.list_playlists(cmd.caller.user_id).await?;
    let items = join_or_none(
        playlists
            .iter()
            .map(|p| format!("- {} ({} tracks)", p.name, p.tracks.len())),
    );
    cmd.reply("playlist_list", &[("items", &items)]).await
}

async fn save_to_playlist(cmd: &CommandArgs<'_>, name: &str, query: &str) -> AppResult<()> {
    if name.is_empty() {
        return Err(AppError::InvalidInput(
            "Usage: /playlist save <name> [song_or_url]".to_string(),
        ));
    }
    let track = resolve_playlist_track(cmd, query).await?;
    let limit = cmd.state.config.playlist_limit;
    let limit_s = limit.to_string();
    match cmd
        .state
        .repo
        .add_playlist_track(cmd.caller.user_id, name, track.clone(), limit)
        .await
    {
        Ok(updated) => {
            let count_s = updated.tracks.len().to_string();
            cmd.reply(
                "playlist_saved",
                &[
                    ("title", &track.title),
                    ("name", name),
                    ("count", &count_s),
                    ("limit", &limit_s),
                ],
            )
            .await
        }
        Err(AppError::LimitExceeded(_)) => {
            cmd.reply("playlist_full", &[("name", name), ("limit", &limit_s)])
                .await
        }
        Err(err) => Err(err),
    }
}

async fn resolve_playlist_track(cmd: &CommandArgs<'_>, query: &str) -> AppResult<PlaylistTrack> {
    if query.is_empty() {
        let current = match cmd.state.existing_player(cmd.caller.chat_id).await {
            Some(p) => p.lock().await.snapshot().current,
            None => None,
        };
        let active = current.ok_or_else(|| {
            AppError::Media("No track playing and no song query provided.".to_string())
        })?;
        if active.video_id.starts_with("tg_") {
            return Err(AppError::Media(
                "Replied Telegram media files cannot be saved to playlists.".to_string(),
            ));
        }
        return Ok(PlaylistTrack {
            video_id: active.video_id,
            title: active.title,
            duration_secs: active.duration_secs,
            thumbnail_url: active.thumbnail_url,
            webpage_url: active.webpage_url,
        });
    }

    let candidate = {
        let _permit = cmd.state.acquire_ytdlp_permit().await?;
        ytdlp::probe_track(&cmd.state.ytdlp_bin, query, Path::new(COOKIES_FILE)).await?
    };
    validate_duration(
        candidate.duration_secs,
        cmd.state.config.duration_limit_secs,
    )?;
    Ok(PlaylistTrack {
        video_id: candidate.video_id,
        title: candidate.title,
        duration_secs: candidate.duration_secs,
        thumbnail_url: candidate.thumbnail_url,
        webpage_url: Some(candidate.webpage_url),
    })
}

async fn play_saved_playlist(cmd: &CommandArgs<'_>, name: &str) -> AppResult<()> {
    if name.is_empty() {
        return Err(AppError::InvalidInput(
            "Usage: /playlist play <name>".to_string(),
        ));
    }
    let Some(playlist) = cmd
        .state
        .repo
        .get_playlist(cmd.caller.user_id, name)
        .await?
    else {
        return cmd.reply("playlist_not_found", &[("name", name)]).await;
    };
    if playlist.tracks.is_empty() {
        return cmd.reply("playlist_not_found", &[("name", name)]).await;
    }

    let slots = remaining_queue_slots(cmd).await;
    play_playlist_candidates(
        cmd.state,
        &cmd.caller,
        Some(cmd.message_id),
        playlist.tracks,
        slots,
        |state, caller, reply_to, candidate, guard| async move {
            match guard {
                Some((load_id, cancel)) => {
                    play_candidate_for_playlist(
                        &state, &caller, reply_to, candidate, false, load_id, &cancel,
                    )
                    .await
                }
                None => play_candidate_in_chat(&state, &caller, reply_to, candidate, false).await,
            }
        },
    )
    .await
}

fn playlist_item_to_candidate(item: PlaylistTrack) -> Option<TrackCandidate> {
    let webpage_url = match item.webpage_url {
        Some(url) => url,
        None if item.video_id.starts_with("tg_") => return None,
        None => format!("https://www.youtube.com/watch?v={}", item.video_id),
    };
    Some(TrackCandidate {
        webpage_url,
        video_id: item.video_id,
        title: item.title,
        duration_secs: item.duration_secs,
        thumbnail_url: item.thumbnail_url,
    })
}

type PlaylistLoadToken = (u64, CancellationToken);

pub(crate) async fn play_playlist_candidates<F, Fut>(
    state: &AppState,
    caller: &CallerContext,
    reply_to: Option<i32>,
    items: Vec<PlaylistTrack>,
    slots: usize,
    play_one: F,
) -> AppResult<()>
where
    F: Fn(AppState, CallerContext, Option<i32>, TrackCandidate, Option<PlaylistLoadToken>) -> Fut
        + Send
        + Sync
        + 'static,
    Fut: Future<Output = AppResult<()>> + Send + 'static,
{
    if slots == 0 {
        return Err(AppError::LimitExceeded(format!(
            "Queue is full (limit {} tracks).",
            state.config.queue_limit
        )));
    }
    let mut iter = items
        .into_iter()
        .filter_map(playlist_item_to_candidate)
        .take(slots)
        .peekable();
    if iter.peek().is_none() {
        return Err(AppError::Media(
            "No playable tracks found in playlist.".to_string(),
        ));
    }

    let mut started = false;
    let mut last_err = None;
    for candidate in iter.by_ref() {
        match play_one(state.clone(), caller.clone(), reply_to, candidate, None).await {
            Ok(()) => {
                started = true;
                break;
            }
            Err(err @ AppError::LimitExceeded(_)) => return Err(err),
            Err(err) => {
                warn!(
                    chat_id = caller.chat_id,
                    error = %err,
                    "Failed to start playlist track"
                );
                last_err = Some(err);
            }
        }
    }
    if !started {
        return Err(last_err.unwrap_or_else(|| AppError::Media("Failed to play playlist.".into())));
    }

    let remaining: Vec<TrackCandidate> = iter.collect();
    if !remaining.is_empty() {
        let player = state.player_for(caller.chat_id).await;
        let (load_id, cancel, finish_guard) = {
            let mut guard = player.lock().await;
            let Some(tok) = guard.install_playlist_load() else {
                return Ok(());
            };
            tok
        };

        let state_bg = state.clone();
        let caller_bg = caller.clone();
        state.tracker.spawn(async move {
            let _finish_guard = finish_guard;
            for candidate in remaining {
                if state_bg.shutdown.is_cancelled() || cancel.is_cancelled() {
                    break;
                }
                match play_one(
                    state_bg.clone(),
                    caller_bg.clone(),
                    reply_to,
                    candidate,
                    Some((load_id, cancel.clone())),
                )
                .await
                {
                    Ok(()) => {}
                    Err(err) if cancel.is_cancelled() || state_bg.shutdown.is_cancelled() => {
                        warn!(
                            chat_id = caller_bg.chat_id,
                            error = %err,
                            "Stopped playlist loading"
                        );
                        break;
                    }
                    Err(AppError::LimitExceeded(msg)) => {
                        warn!(
                            chat_id = caller_bg.chat_id,
                            error = %msg,
                            "Stopping playlist load: queue full"
                        );
                        break;
                    }
                    Err(err) => {
                        warn!(
                            chat_id = caller_bg.chat_id,
                            error = %err,
                            "Skipping failed playlist track"
                        );
                    }
                }
            }
        });
    }
    Ok(())
}

async fn remaining_queue_slots(cmd: &CommandArgs<'_>) -> usize {
    match cmd.state.existing_player(cmd.caller.chat_id).await {
        Some(p) => {
            let snap = p.lock().await.snapshot();
            let active_slot = usize::from(snap.current.is_none());
            cmd.state
                .config
                .queue_limit
                .saturating_sub(snap.queued.len())
                .saturating_add(active_slot)
        }
        None => cmd.state.config.queue_limit + 1,
    }
}

async fn delete_saved_playlist(cmd: &CommandArgs<'_>, name: &str) -> AppResult<()> {
    if name.is_empty() {
        return Err(AppError::InvalidInput(
            "Usage: /playlist delete <name>".to_string(),
        ));
    }
    let deleted = cmd
        .state
        .repo
        .delete_playlist(cmd.caller.user_id, name)
        .await?;
    let key = if deleted {
        "playlist_deleted"
    } else {
        "playlist_not_found"
    };
    cmd.reply(key, &[("name", name)]).await
}
