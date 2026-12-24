// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::time::timeout;

use crate::error::{AppError, AppResult};
use crate::media::cookies::scrub_env;

pub const PCM_SAMPLE_RATE: u32 = 48_000;
pub const PCM_CHANNELS: u8 = 2;
/// Matches `ntgcalls` `AudioSink::frame_time` (10 ms).
pub const PCM_FRAME_MS: u64 = 10;
/// `48000 Hz * 2 ch * 2 B * 10 ms`.
pub const PCM_FRAME_BYTES: usize = 1920;
pub const VIDEO_WIDTH: i16 = 1280;
pub const VIDEO_HEIGHT: i16 = 720;
pub const VIDEO_FPS: u8 = 30;
/// `1280 * 720 * 3 / 2` bytes per YUV420p frame.
pub const VIDEO_YUV_FRAME_BYTES: usize = (1280 * 720 * 3) / 2;

/// Managed `ffmpeg` child streaming raw frames over stdout (killed on drop).
pub struct FfmpegProcess {
    pub(crate) child: Child,
    stdout: BufReader<ChildStdout>,
}

impl FfmpegProcess {
    pub fn open_audio(ffmpeg_bin: &Path, input_path: &Path, seek_secs: u64) -> AppResult<Self> {
        let extra = [
            "-vn",
            "-acodec",
            "pcm_s16le",
            "-f",
            "s16le",
            "-ac",
            "2",
            "-ar",
            "48000",
        ];
        spawn_ffmpeg_pipe(ffmpeg_bin, input_path, seek_secs, &extra)
    }

    pub fn open_video(ffmpeg_bin: &Path, input_path: &Path, seek_secs: u64) -> AppResult<Self> {
        let extra = [
            "-an",
            "-vf",
            "scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2",
            "-r",
            "30",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
        ];
        spawn_ffmpeg_pipe(ffmpeg_bin, input_path, seek_secs, &extra)
    }

    /// Read up to `buf.len()` bytes with a timeout; returns `Ok(None)` on EOF.
    pub async fn read_frame(
        &mut self,
        buf: &mut [u8],
        read_timeout: Duration,
    ) -> AppResult<Option<usize>> {
        let mut filled = 0;
        while filled < buf.len() {
            let n = timeout(read_timeout, self.stdout.read(&mut buf[filled..]))
                .await
                .map_err(|_| AppError::Timeout("ffmpeg stdout read timed out".to_string()))??;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            Ok(None)
        } else {
            Ok(Some(filled))
        }
    }

    /// Kill and reap the child process immediately.
    pub async fn stop(mut self) -> AppResult<()> {
        let _ = self.child.start_kill();
        let _ = timeout(Duration::from_secs(3), self.child.wait()).await;
        Ok(())
    }
}

impl Drop for FfmpegProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.try_wait();
    }
}

fn spawn_ffmpeg_pipe(
    ffmpeg_bin: &Path,
    input_path: &Path,
    seek_secs: u64,
    output_args: &[&str],
) -> AppResult<FfmpegProcess> {
    let mut cmd = Command::new(ffmpeg_bin);
    scrub_env(&mut cmd);
    if seek_secs > 0 {
        cmd.arg("-ss").arg(seek_secs.to_string());
    }
    cmd.arg("-i")
        .arg(input_path)
        .args(output_args)
        .args(["-threads", "1", "-loglevel", "error", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::Media("failed to capture ffmpeg stdout".to_string()))?;

    Ok(FfmpegProcess {
        child,
        stdout: BufReader::with_capacity(PCM_FRAME_BYTES * 4, stdout),
    })
}
