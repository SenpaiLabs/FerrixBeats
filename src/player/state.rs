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

pub struct Session {
    pub current: Track,
    /// Checked directly by the PCM streaming loop.
    pub paused: Arc<AtomicBool>,
    /// Extra repeats left after the current playthrough.
    pub loop_remaining: u32,
    /// Starting offset plus elapsed streamed seconds.
    pub played_secs: Arc<AtomicU64>,
    /// Monotonic ID used to drop stale finish events after skip/seek/stop.
    pub generation: u64,
    pub cancel: CancellationToken,
    /// Awaited during cleanup so the previous ffmpeg task finishes before restart.
    pub task: Option<JoinHandle<()>>,
    /// Consecutive empty-VC checks observed for `auto_end`.
    pub(crate) empty_vc_checks: u8,
}

impl Session {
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

#[derive(Debug, Clone)]
pub struct ChatQueue {
    items: VecDeque<Track>,
    max_len: usize,
}

impl ChatQueue {
    pub fn new(max_len: usize) -> Self {
        Self {
            items: VecDeque::new(),
            max_len,
        }
    }

    /// Append a track and return its 1-based queue position.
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

    pub fn pop_next(&mut self) -> Option<Track> {
        self.items.pop_front()
    }

    pub fn clear(&mut self) -> Vec<Track> {
        self.items.drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Track> {
        self.items.iter()
    }

    /// Return `(items_on_page, clamped_page, total_pages)` for a 1-indexed page.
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

/// Reference counter tracking how many queues/sessions share each downloaded file.
#[derive(Debug, Default)]
pub struct FileRefCounter {
    counts: Mutex<HashMap<PathBuf, usize>>,
}

impl FileRefCounter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn acquire(&self, path: &Path) {
        let mut guard = self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard.entry(path.to_path_buf()).or_insert(0) += 1;
    }

    /// Decrement ref count; deletes `path` once it hits zero.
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

    pub fn count(&self, path: &Path) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn track(id: &str) -> Track {
        Track {
            video_id: id.to_string(),
            title: id.to_string(),
            duration_secs: 1,
            thumbnail_url: None,
            webpage_url: None,
            local_path: PathBuf::from(id),
            requested_by_id: 1,
            requested_by_name: "n".to_string(),
            is_video: false,
        }
    }

    #[test]
    fn queue_numbers_tracks_and_refuses_past_its_limit() {
        let mut queue = ChatQueue::new(2);
        assert_eq!(queue.push(track("a")).unwrap(), 1);
        assert_eq!(queue.push(track("b")).unwrap(), 2);
        let err = queue.push(track("c")).unwrap_err();
        assert!(matches!(err, AppError::LimitExceeded(_)), "{err}");
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.pop_next().unwrap().video_id, "a");
        assert!(queue.push(track("c")).is_ok(), "room again after a pop");
    }

    #[test]
    fn pagination_is_clamped() {
        assert_eq!(paginate_bounds(0, 5, 10), (0, 1, 1));
        assert_eq!(paginate_bounds(25, 0, 10), (0, 1, 3));
        assert_eq!(paginate_bounds(25, 9, 10), (20, 3, 3));
        assert_eq!(
            paginate_bounds(10, 1, 0),
            (0, 1, 10),
            "per_page 0 acts as 1"
        );
    }
}
