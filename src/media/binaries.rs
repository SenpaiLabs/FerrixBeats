// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::{Path, PathBuf};

use ffmpeg_sidecar::download::{
    download_ffmpeg_package, ffmpeg_download_url, unpack_ffmpeg_without_extras,
};
use futures_util::StreamExt;
use reqwest::Client as HttpClient;
use tokio::io::AsyncWriteExt;
use tracing::info;

use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::media::files::set_unix_mode;

/// Resolved local paths to `yt-dlp` and `ffmpeg` executables.
#[derive(Debug, Clone)]
pub struct ResolvedBinaries {
    pub ytdlp: PathBuf,
    pub ffmpeg: PathBuf,
}

/// Platform-appropriate filename for an executable binary.
pub fn platform_exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Official `yt-dlp` GitHub release URL for the given `(os, arch)` pair.
pub fn ytdlp_release_url(os: &str, arch: &str) -> AppResult<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => {
            Ok("https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux")
        }
        ("linux", "aarch64") => {
            Ok("https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64")
        }
        ("macos", _) => {
            Ok("https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos")
        }
        ("windows", _) => {
            Ok("https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe")
        }
        _ => Err(AppError::Media(format!(
            "unsupported platform for yt-dlp auto-download: {os}/{arch}"
        ))),
    }
}

/// Resolve an already-present binary from explicit env override or `bin_dir`, returning `None` if download is needed.
pub fn find_existing_binary(
    override_path: Option<&Path>,
    bin_dir: &Path,
    name: &str,
) -> AppResult<Option<PathBuf>> {
    if let Some(explicit) = override_path {
        if explicit.is_file() {
            return Ok(Some(explicit.to_path_buf()));
        }
        return Err(AppError::Media(format!(
            "configured `{name}` path does not exist: `{}`",
            explicit.display()
        )));
    }

    let candidate = bin_dir.join(platform_exe_name(name));
    if candidate.is_file() {
        return Ok(Some(candidate));
    }
    Ok(None)
}

/// Locate `yt-dlp` and `ffmpeg` from env overrides or `bin_dir`, downloading official releases when missing.
pub async fn resolve_or_install_binaries(
    cfg: &Config,
    bin_dir: &Path,
    http: &HttpClient,
) -> AppResult<ResolvedBinaries> {
    let ytdlp = match find_existing_binary(cfg.ytdlp_path.as_deref(), bin_dir, "yt-dlp")? {
        Some(path) => path,
        None => {
            tokio::fs::create_dir_all(bin_dir).await?;
            download_ytdlp(http, bin_dir).await?
        }
    };

    let ffmpeg = match find_existing_binary(cfg.ffmpeg_path.as_deref(), bin_dir, "ffmpeg")? {
        Some(path) => path,
        None => {
            tokio::fs::create_dir_all(bin_dir).await?;
            download_ffmpeg_into(bin_dir).await?
        }
    };

    Ok(ResolvedBinaries { ytdlp, ffmpeg })
}

async fn download_ytdlp(http: &HttpClient, bin_dir: &Path) -> AppResult<PathBuf> {
    let url = ytdlp_release_url(std::env::consts::OS, std::env::consts::ARCH)?;
    let dest = bin_dir.join(platform_exe_name("yt-dlp"));
    let tmp = bin_dir.join(format!("{}.part", platform_exe_name("yt-dlp")));

    info!(dest = %dest.display(), "Downloading official yt-dlp binary into bin/");
    let write_res: AppResult<()> = async {
        let resp = http.get(url).send().await?.error_for_status()?;
        let mut stream = resp.bytes_stream();
        let mut file = tokio::fs::File::create(&tmp).await?;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            file.write_all(&bytes).await?;
        }
        file.flush().await?;
        Ok(())
    }
    .await;
    if let Err(err) = write_res {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(err);
    }

    set_unix_mode(&tmp, 0o755)?;
    tokio::fs::rename(&tmp, &dest).await?;
    Ok(dest)
}

async fn download_ffmpeg_into(bin_dir: &Path) -> AppResult<PathBuf> {
    let dest_dir = bin_dir.to_path_buf();
    let expected = dest_dir.join(platform_exe_name("ffmpeg"));
    info!(dest = %expected.display(), "Downloading official ffmpeg binary via ffmpeg-sidecar");

    tokio::task::spawn_blocking(move || -> AppResult<PathBuf> {
        let primary_url = ffmpeg_download_url()
            .map_err(|e| AppError::Media(format!("unsupported platform for ffmpeg: {e}")))?;

        let archive = match download_ffmpeg_package(primary_url, &dest_dir) {
            Ok(path) => path,
            Err(primary_err) => {
                // Fallback to BtbN master build on Linux if pinned minor asset rotated.
                if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                    download_ffmpeg_package(
                        "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz",
                        &dest_dir,
                    )
                    .map_err(|e| AppError::Media(format!("ffmpeg download failed: {primary_err}; fallback failed: {e}")))?
                } else {
                    return Err(AppError::Media(format!("ffmpeg download failed: {primary_err}")));
                }
            }
        };

        unpack_ffmpeg_without_extras(&archive, &dest_dir)
            .map_err(|e| AppError::Media(format!("ffmpeg unpack failed: {e}")))?;

        if !expected.is_file() {
            return Err(AppError::Media(format!(
                "ffmpeg binary missing after unpack at `{}`",
                expected.display()
            )));
        }
        set_unix_mode(&expected, 0o755)?;
        Ok(expected)
    })
    .await
    .map_err(|e| AppError::Media(format!("ffmpeg download task failed: {e}")))?
}
