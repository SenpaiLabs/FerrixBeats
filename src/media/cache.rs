// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::{Path, PathBuf};

use tokio::sync::Semaphore;
use tracing::{info, warn};

use crate::contracts::{BotRepo, StorageChannel, TrackCandidate};
use crate::error::{AppError, AppResult};
use crate::media::files::{
    available_disk_bytes, next_unique_suffix, safe_file_stem, TempFileGuard,
};
use crate::media::ytdlp::{self, DownloadLimits};
use crate::models::SongCache;

/// Resolve local media via MongoDB song cache + Telegram storage channel before `yt-dlp`.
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
    limits: DownloadLimits,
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

    ensure_free_disk(downloads_dir, limits.min_free_disk_mb).await?;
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
            limits,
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

/// Refuse a new download while the disk is nearly full (`min_free_mb == 0` turns this off).
async fn ensure_free_disk(downloads_dir: &Path, min_free_mb: u64) -> AppResult<()> {
    if min_free_mb == 0 {
        return Ok(());
    }
    let dir = downloads_dir.to_path_buf();
    let free = tokio::task::spawn_blocking(move || available_disk_bytes(&dir))
        .await
        .map_err(|e| AppError::Media(format!("disk check task failed: {e}")))??;
    if free < min_free_mb.saturating_mul(1_048_576) {
        return Err(AppError::LimitExceeded(
            "The bot is low on disk space right now. Try again later.".to_string(),
        ));
    }
    Ok(())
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
