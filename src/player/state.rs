// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::contracts::Track;
use crate::error::{AppError, AppResult};

/// Active playback session state for a single voice chat.
pub struct Session {
    pub current: Track,
    /// Shared pause flag checked immediately by the PCM streaming loop.
    pub paused: Arc<AtomicBool>,
    /// Number of additional repeats remaining after the current playthrough.
    pub loop_remaining: u32,
    /// Shared playback progress in seconds (starting offset + elapsed streamed time).
    pub played_secs: Arc<AtomicU64>,
    /// Monotonic generation ID to ignore stale completion callbacks after skip/seek/stop.
    pub generation: u64,
    /// Cancellation token that stops the ffmpeg pipeline immediately.
    pub cancel: CancellationToken,
    /// Join handle of the active streaming task so cleanup can await completion.
    pub task: Option<JoinHandle<()>>,
    /// Consecutive `auto_end` empty-chat checks observed for this session.
    pub(crate) empty_vc_checks: u8,
}

impl Session {
    /// Create a new active session starting at `start_secs`.
    pub fn new(current: Track, start_secs: u64, loop_remaining: u32, generation: u64) -> Self {
        Self {
            current,
            paused: Arc::new(AtomicBool::new(false)),
            loop_remaining,
            played_secs: Arc::new(AtomicU64::new(start_secs)),
            generation,
            cancel: CancellationToken::new(),
            task: None,
            empty_vc_checks: 0,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn position_secs(&self) -> u64 {
        self.played_secs.load(Ordering::Relaxed)
    }
}

/// Bounded per-chat FIFO track queue.
#[derive(Debug, Clone)]
pub struct ChatQueue {
    items: VecDeque<Track>,
    max_len: usize,
}

impl ChatQueue {
    /// Create a queue capped at `max_len` waiting tracks.
    pub fn new(max_len: usize) -> Self {
        Self {
            items: VecDeque::new(),
            max_len,
        }
    }

    /// Append a track to the back of the queue, returning its 1-based waiting position.
    pub fn push(&mut self, track: Track) -> AppResult<usize> {
        if self.items.len() >= self.max_len {
            return Err(AppError::LimitExceeded(format!(
                "Queue is full (limit {} tracks).",
                self.max_len
            )));
        }
        self.items.push_back(track);
        Ok(self.items.len())
    }

    /// Pop the next waiting track in FIFO order.
    pub fn pop_next(&mut self) -> Option<Track> {
        self.items.pop_front()
    }

    /// Drain and return every waiting track.
    pub fn clear(&mut self) -> Vec<Track> {
        self.items.drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the queue has no waiting tracks.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Iterate over waiting tracks in FIFO order without allocating an intermediate slice.
    pub fn iter(&self) -> impl Iterator<Item = &Track> {
        self.items.iter()
    }

    /// Return a paginated slice `(items_on_page, clamped_page, total_pages)` (1-indexed page).
    pub fn page(&self, page: usize, per_page: usize) -> (Vec<&Track>, usize, usize) {
        let per_page = per_page.max(1);
        let (start, clamped_page, total_pages) = paginate_bounds(self.items.len(), page, per_page);
        let slice: Vec<&Track> = self.items.iter().skip(start).take(per_page).collect();
        (slice, clamped_page, total_pages)
    }
}

/// Compute `(start_offset, clamped_page, total_pages)` for 1-indexed pagination.
pub(crate) fn paginate_bounds(len: usize, page: usize, per_page: usize) -> (usize, usize, usize) {
    let per_page = per_page.max(1);
    let total_pages = len.div_ceil(per_page).max(1);
    let clamped_page = page.clamp(1, total_pages);
    let start = (clamped_page - 1) * per_page;
    (start, clamped_page, total_pages)
}

/// Thread-safe reference counter tracking how many chat queues/sessions use each downloaded file.
#[derive(Debug, Default)]
pub struct FileRefCounter {
    counts: Mutex<HashMap<PathBuf, usize>>,
}

impl FileRefCounter {
    /// Create an empty file reference counter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Increment the reference count for `path`.
    pub fn acquire(&self, path: &Path) {
        let mut guard = self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard.entry(path.to_path_buf()).or_insert(0) += 1;
    }

    /// Decrement the reference count for `path`, deleting the file once the count reaches zero.
    pub fn release(&self, path: &Path) -> bool {
        let should_delete = {
            let mut guard = self
                .counts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get_mut(path) {
                Some(cnt) if *cnt > 1 => {
                    *cnt -= 1;
                    false
                }
                Some(_) => {
                    guard.remove(path);
                    true
                }
                None => false,
            }
        };

        if should_delete {
            if let Err(err) = fs::remove_file(path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    debug!(path = %path.display(), error = %err, "Failed to delete released media file");
                }
            }
        }
        should_delete
    }

    /// Current active reference count for `path`.
    pub fn count(&self, path: &Path) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}
