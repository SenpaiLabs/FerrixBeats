// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::{Path, PathBuf};

use tokio::sync::Semaphore;
use tracing::{info, warn};

use crate::contracts::{BotRepo, StorageChannel, TrackCandidate};
use crate::error::{AppError, AppResult};
use crate::media::files::{next_unique_suffix, safe_file_stem, TempFileGuard};
use crate::media::ytdlp;
use crate::models::SongCache;

/// Resolve a local media file using the optional MongoDB song cache + Telegram storage channel before `yt-dlp`.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_or_cache_media(
    repo: &dyn BotRepo,
    storage: Option<&dyn StorageChannel>,
    storage_id: i64,
    ytdlp_bin: &Path,
    ffmpeg_bin: &Path,
    cookies_path: &Path,
    downloads_dir: &Path,
    candidate: &TrackCandidate,
    is_video: bool,
    ytdlp_semaphore: Option<&Semaphore>,
) -> AppResult<PathBuf> {
    if let Some(storage) = storage {
        if let Some(path) = try_download_cached(
            repo,
            storage,
            storage_id,
            downloads_dir,
            candidate,
            is_video,
        )
        .await?
        {
            return Ok(path);
        }
    }

    let local_path = {
        let _permit = match ytdlp_semaphore {
            Some(sem) => Some(
                sem.acquire()
                    .await
                    .map_err(|_| AppError::Media("yt-dlp limiter closed".to_string()))?,
            ),
            None => None,
        };
        ytdlp::download_track(
            ytdlp_bin,
            ffmpeg_bin,
            candidate,
            downloads_dir,
            is_video,
            cookies_path,
        )
        .await?
    };
    let mut local_guard = TempFileGuard::new(local_path.clone());
    if let Some(storage) = storage {
        upload_to_cache(repo, storage, storage_id, &local_path, candidate, is_video).await;
    }
    local_guard.disarm();
    Ok(local_path)
}

async fn try_download_cached(
    repo: &dyn BotRepo,
    storage: &dyn StorageChannel,
    storage_id: i64,
    downloads_dir: &Path,
    candidate: &TrackCandidate,
    is_video: bool,
) -> AppResult<Option<PathBuf>> {
    let Some(cached) = repo.get_cached_song(&candidate.video_id, is_video).await? else {
        return Ok(None);
    };
    let stem = safe_file_stem(&candidate.video_id);
    let ext = if is_video { "mp4" } else { "webm" };
    let tag = if is_video { "v" } else { "a" };
    let dest = downloads_dir.join(format!("{stem}_{tag}_{}.{ext}", next_unique_suffix()));
    let mut dest_guard = TempFileGuard::new(dest.clone());
    match storage
        .download_cached_message(storage_id, cached.storage_message_id, &dest)
        .await
    {
        Ok(()) if dest.is_file() => {
            dest_guard.disarm();
            info!(video_id = %candidate.video_id, "Cache hit: downloaded from Telegram storage channel");
            return Ok(Some(dest));
        }
        Ok(()) => {}
        Err(err) => {
            warn!(video_id = %candidate.video_id, error = %err, "Storage cache download failed; falling back to yt-dlp");
        }
    }
    Ok(None)
}

async fn upload_to_cache(
    repo: &dyn BotRepo,
    storage: &dyn StorageChannel,
    storage_id: i64,
    local_path: &Path,
    candidate: &TrackCandidate,
    is_video: bool,
) {
    match storage
        .upload_cached_file(
            storage_id,
            local_path,
            &candidate.title,
            candidate.duration_secs,
            is_video,
        )
        .await
    {
        Ok((storage_message_id, file_id)) => {
            if let Err(err) = repo
                .upsert_cached_song(SongCache {
                    video_id: candidate.video_id.clone(),
                    is_video,
                    storage_message_id,
                    file_id,
                    title: candidate.title.clone(),
                    duration_secs: candidate.duration_secs,
                })
                .await
            {
                warn!(video_id = %candidate.video_id, error = %err, "Failed to persist song cache metadata");
            }
        }
        Err(err) => {
            warn!(video_id = %candidate.video_id, error = %err, "Failed to upload song to Telegram storage channel");
        }
    }
}
