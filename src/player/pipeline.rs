// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{Interval, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::contracts::{BoxFuture, CallBackend, Track};
use crate::error::AppResult;
use crate::media::ffmpeg::{
    FfmpegProcess, PCM_FRAME_BYTES, PCM_FRAME_MS, VIDEO_FPS, VIDEO_YUV_FRAME_BYTES,
};

const READ_TIMEOUT: Duration = Duration::from_secs(10);
const PAUSE_POLL_INTERVAL: Duration = Duration::from_millis(20);
const FRAMES_PER_SECOND: u64 = 1000 / PCM_FRAME_MS;

pub(crate) trait FrameReader: Send {
    fn read_frame<'a>(
        &'a mut self,
        buf: &'a mut [u8],
        read_timeout: Duration,
    ) -> BoxFuture<'a, AppResult<Option<usize>>>;
}

impl FrameReader for FfmpegProcess {
    fn read_frame<'a>(
        &'a mut self,
        buf: &'a mut [u8],
        read_timeout: Duration,
    ) -> BoxFuture<'a, AppResult<Option<usize>>> {
        Box::pin(FfmpegProcess::read_frame(self, buf, read_timeout))
    }
}

/// How [`pump_audio_loop`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamEnd {
    /// The file played to its end.
    Finished,
    /// An error stopped the stream: the ffmpeg read failed or the call rejected audio.
    Failed,
    /// The job was cancelled by skip, stop or seek.
    Cancelled,
}

pub struct StreamJob {
    pub chat_id: i64,
    pub generation: u64,
    pub track: Track,
    pub seek_secs: u64,
    pub ffmpeg_bin: PathBuf,
    pub call_backend: Arc<dyn CallBackend>,
    pub paused: Arc<AtomicBool>,
    pub played_secs: Arc<AtomicU64>,
    pub cancel: CancellationToken,
    pub finished_tx: mpsc::UnboundedSender<(i64, u64)>,
}

/// Spawn `ffmpeg` and pump paced 10 ms PCM chunks (plus optional video) to `CallBackend`.
pub async fn run_stream_job(job: StreamJob) {
    let mut audio_proc =
        match FfmpegProcess::open_audio(&job.ffmpeg_bin, &job.track.local_path, job.seek_secs) {
            Ok(p) => p,
            Err(err) => {
                warn!(chat_id = job.chat_id, error = %err, "Failed to start ffmpeg audio stream");
                let _ = job.finished_tx.send((job.chat_id, job.generation));
                return;
            }
        };

    let video_cancel = job.cancel.child_token();
    let video_task = if job.track.is_video {
        spawn_video_pump(&job, video_cancel.clone())
    } else {
        None
    };

    let end = pump_audio_loop(&job, &mut audio_proc).await;
    let _ = audio_proc.stop().await;
    video_cancel.cancel();
    if let Some(vt) = video_task {
        let _ = vt.await;
    }

    // A failed stream must also move the queue on, or the chat stays "playing" in silence.
    if end != StreamEnd::Cancelled && !job.cancel.is_cancelled() {
        let _ = job.finished_tx.send((job.chat_id, job.generation));
    }
}

pub(crate) async fn pump_audio_loop<R: FrameReader>(job: &StreamJob, reader: &mut R) -> StreamEnd {
    // shortcut: Delay keeps frames evenly spaced but never catches up after a stall; try Burst
    // only after checking how ntgcalls buffers a burst of frames.
    let mut ticker = tokio::time::interval(Duration::from_millis(PCM_FRAME_MS));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut pcm_buf = vec![0u8; PCM_FRAME_BYTES];
    let mut frames_sent: u64 = 0;

    while let Some(read_res) = next_paced_frame(
        &job.cancel,
        &job.paused,
        PAUSE_POLL_INTERVAL,
        &mut ticker,
        reader,
        &mut pcm_buf,
    )
    .await
    {
        match read_res {
            Ok(Some(n)) => {
                if n < PCM_FRAME_BYTES {
                    pcm_buf[n..].fill(0);
                }
                if let Err(err) = job.call_backend.send_audio(job.chat_id, &pcm_buf) {
                    warn!(chat_id = job.chat_id, error = %err, "send_audio failed; ending stream");
                    return StreamEnd::Failed;
                }
                frames_sent += 1;
                if frames_sent.is_multiple_of(FRAMES_PER_SECOND) {
                    job.played_secs.store(
                        job.seek_secs + (frames_sent / FRAMES_PER_SECOND),
                        Ordering::Relaxed,
                    );
                }
            }
            Ok(None) => return StreamEnd::Finished,
            Err(err) => {
                warn!(chat_id = job.chat_id, error = %err, "ffmpeg read error");
                return StreamEnd::Failed;
            }
        }
    }
    StreamEnd::Cancelled
}

async fn next_paced_frame<R: FrameReader>(
    cancel: &CancellationToken,
    paused: &AtomicBool,
    pause_poll: Duration,
    ticker: &mut Interval,
    reader: &mut R,
    buf: &mut [u8],
) -> Option<AppResult<Option<usize>>> {
    loop {
        if !wait_while_paused(cancel, paused, pause_poll, ticker).await {
            return None;
        }
        tokio::select! {
            _ = cancel.cancelled() => return None,
            _ = ticker.tick() => {}
        }
        if paused.load(Ordering::Acquire) {
            continue;
        }
        return tokio::select! {
            _ = cancel.cancelled() => None,
            res = reader.read_frame(buf, READ_TIMEOUT) => Some(res),
        };
    }
}

async fn wait_while_paused(
    cancel: &CancellationToken,
    paused: &AtomicBool,
    poll_interval: Duration,
    ticker: &mut Interval,
) -> bool {
    let mut was_paused = false;
    while paused.load(Ordering::Acquire) {
        was_paused = true;
        tokio::select! {
            _ = cancel.cancelled() => return false,
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
    if was_paused {
        ticker.reset();
    }
    !cancel.is_cancelled()
}

fn spawn_video_pump(
    job: &StreamJob,
    video_cancel: CancellationToken,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut video_proc =
        match FfmpegProcess::open_video(&job.ffmpeg_bin, &job.track.local_path, job.seek_secs) {
            Ok(p) => p,
            Err(err) => {
                warn!(chat_id = job.chat_id, error = %err, "Failed to start ffmpeg video stream");
                return None;
            }
        };

    let chat_id = job.chat_id;
    let call_backend = Arc::clone(&job.call_backend);
    let paused = Arc::clone(&job.paused);
    Some(tokio::spawn(async move {
        pump_video_loop(chat_id, call_backend, paused, video_cancel, &mut video_proc).await;
        let _ = video_proc.stop().await;
    }))
}

pub(crate) async fn pump_video_loop<R: FrameReader>(
    chat_id: i64,
    call_backend: Arc<dyn CallBackend>,
    paused: Arc<AtomicBool>,
    cancel: CancellationToken,
    reader: &mut R,
) {
    let frame_period = Duration::from_nanos(1_000_000_000 / u64::from(VIDEO_FPS));
    let mut ticker = tokio::time::interval(frame_period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut yuv_buf = vec![0u8; VIDEO_YUV_FRAME_BYTES];
    while let Some(read_res) = next_paced_frame(
        &cancel,
        &paused,
        frame_period,
        &mut ticker,
        reader,
        &mut yuv_buf,
    )
    .await
    {
        match read_res {
            Ok(Some(n)) if n == VIDEO_YUV_FRAME_BYTES => {
                if call_backend.send_video(chat_id, &yuv_buf).is_err() {
                    break;
                }
            }
            _ => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    use tokio::sync::broadcast;

    use super::*;
    use crate::contracts::CallEvent;
    use crate::error::AppError;

    /// Plays back a fixed list of read results, then blocks like a stalled ffmpeg.
    struct Script(VecDeque<AppResult<Option<usize>>>);

    impl FrameReader for Script {
        fn read_frame<'a>(
            &'a mut self,
            _buf: &'a mut [u8],
            _read_timeout: Duration,
        ) -> BoxFuture<'a, AppResult<Option<usize>>> {
            match self.0.pop_front() {
                Some(res) => Box::pin(std::future::ready(res)),
                None => Box::pin(std::future::pending()),
            }
        }
    }

    struct FakeBackend {
        sent: AtomicUsize,
        reject_audio: bool,
        events: broadcast::Sender<CallEvent>,
    }

    impl FakeBackend {
        fn new(reject_audio: bool) -> Arc<Self> {
            Arc::new(Self {
                sent: AtomicUsize::new(0),
                reject_audio,
                events: broadcast::channel(1).0,
            })
        }
    }

    impl CallBackend for FakeBackend {
        fn join_call(&self, _chat_id: i64, _has_video: bool) -> BoxFuture<'_, AppResult<()>> {
            Box::pin(std::future::ready(Ok(())))
        }
        fn send_audio(&self, _chat_id: i64, _pcm: &[u8]) -> AppResult<()> {
            if self.reject_audio {
                return Err(AppError::Media("call rejected audio".to_string()));
            }
            self.sent.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn send_video(&self, _chat_id: i64, _yuv: &[u8]) -> AppResult<()> {
            Ok(())
        }
        fn pause(&self, _chat_id: i64) -> AppResult<bool> {
            Ok(true)
        }
        fn resume(&self, _chat_id: i64) -> AppResult<bool> {
            Ok(true)
        }
        fn leave(&self, _chat_id: i64) -> BoxFuture<'_, AppResult<()>> {
            Box::pin(std::future::ready(Ok(())))
        }
        fn participant_count(&self, _chat_id: i64) -> BoxFuture<'_, Option<usize>> {
            Box::pin(std::future::ready(None))
        }
        fn assistant_leave_chat(&self, _chat_id: i64) -> BoxFuture<'_, AppResult<()>> {
            Box::pin(std::future::ready(Ok(())))
        }
        fn subscribe_events(&self) -> broadcast::Receiver<CallEvent> {
            self.events.subscribe()
        }
        fn version(&self) -> String {
            "fake".to_string()
        }
    }

    fn job(backend: Arc<FakeBackend>, seek_secs: u64) -> StreamJob {
        StreamJob {
            chat_id: 1,
            generation: 1,
            track: Track {
                video_id: "id".to_string(),
                title: "t".to_string(),
                duration_secs: 60,
                thumbnail_url: None,
                webpage_url: None,
                local_path: PathBuf::from("/nonexistent"),
                requested_by_id: 1,
                requested_by_name: "n".to_string(),
                is_video: false,
            },
            seek_secs,
            ffmpeg_bin: PathBuf::new(),
            call_backend: backend,
            paused: Arc::new(AtomicBool::new(false)),
            played_secs: Arc::new(AtomicU64::new(0)),
            cancel: CancellationToken::new(),
            finished_tx: mpsc::unbounded_channel().0,
        }
    }

    fn script(items: Vec<AppResult<Option<usize>>>) -> Script {
        Script(items.into())
    }

    #[tokio::test(start_paused = true)]
    async fn file_that_plays_to_its_end_is_finished() {
        let backend = FakeBackend::new(false);
        let job = job(backend.clone(), 0);
        let mut reader = script(vec![Ok(Some(PCM_FRAME_BYTES)), Ok(Some(100)), Ok(None)]);
        assert_eq!(
            pump_audio_loop(&job, &mut reader).await,
            StreamEnd::Finished
        );
        assert_eq!(
            backend.sent.load(Ordering::Relaxed),
            2,
            "short frame is padded and sent"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn played_seconds_count_from_the_seek_point() {
        let backend = FakeBackend::new(false);
        let job = job(backend, 30);
        let mut items: Vec<_> = (0..FRAMES_PER_SECOND)
            .map(|_| Ok(Some(PCM_FRAME_BYTES)))
            .collect();
        items.push(Ok(None));
        let mut reader = script(items);
        assert_eq!(
            pump_audio_loop(&job, &mut reader).await,
            StreamEnd::Finished
        );
        assert_eq!(job.played_secs.load(Ordering::Relaxed), 31);
    }

    #[tokio::test(start_paused = true)]
    async fn read_error_is_a_failure_not_a_finish() {
        let backend = FakeBackend::new(false);
        let job = job(backend, 0);
        let mut reader = script(vec![
            Ok(Some(PCM_FRAME_BYTES)),
            Err(AppError::Media("ffmpeg died".to_string())),
        ]);
        assert_eq!(pump_audio_loop(&job, &mut reader).await, StreamEnd::Failed);
    }

    #[tokio::test(start_paused = true)]
    async fn rejected_audio_is_a_failure() {
        let backend = FakeBackend::new(true);
        let job = job(backend, 0);
        let mut reader = script(vec![Ok(Some(PCM_FRAME_BYTES)), Ok(Some(PCM_FRAME_BYTES))]);
        assert_eq!(pump_audio_loop(&job, &mut reader).await, StreamEnd::Failed);
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_during_a_stalled_read_is_cancelled() {
        let backend = FakeBackend::new(false);
        let job = job(backend, 0);
        let mut reader = script(vec![]); // first read never returns
        let cancel = job.cancel.clone();
        let (end, ()) = tokio::join!(pump_audio_loop(&job, &mut reader), async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.cancel();
        });
        assert_eq!(end, StreamEnd::Cancelled);
    }
}
