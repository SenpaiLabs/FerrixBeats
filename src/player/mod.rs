// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

pub mod advance;
pub mod controls;
pub mod pipeline;
pub mod state;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::contracts::{CallBackend, PlayerSnapshot, Track};
use crate::error::{AppError, AppResult};
use crate::player::state::ChatQueue;
use crate::player::state::FileRefCounter;
use crate::player::state::Session;

pub use advance::{on_track_finished, on_track_finished_detail, skip};
pub(crate) use controls::enqueue_for_playlist;
pub use controls::{pause, play_or_enqueue, resume, seek, stop};

/// Outcome returned when adding a track to a chat player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayOutcome {
    Started(Track),
    Queued { track: Track, position: usize },
}

/// Outcome returned when skipping or finishing a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvanceOutcome {
    Playing(Track),
    Ended,
    Stale,
}

/// Shared runtime dependencies injected into per-chat [`Player`] operations.
#[derive(Clone)]
pub struct PlayerDeps {
    pub ffmpeg_bin: PathBuf,
    pub call_backend: Arc<dyn CallBackend>,
    pub file_refs: Arc<FileRefCounter>,
    pub finished_tx: mpsc::UnboundedSender<(i64, u64)>,
    pub tracker: TaskTracker,
    pub shutdown: CancellationToken,
}

/// Per-chat playback controller owning the queue and active session.
pub struct Player {
    pub(super) chat_id: i64,
    pub(super) queue: ChatQueue,
    pub(crate) session: Option<Session>,
    next_generation: u64,
    idle_since: Option<Instant>,
    next_playlist_id: u64,
    active_playlist: Arc<std::sync::Mutex<Option<(u64, CancellationToken)>>>,
}

/// RAII guard clearing [`Player::active_playlist`] on normal exit, early return, abort, or panic.
pub(crate) struct PlaylistLoadFinishGuard {
    active_playlist: Arc<std::sync::Mutex<Option<(u64, CancellationToken)>>>,
    load_id: u64,
}

impl Drop for PlaylistLoadFinishGuard {
    fn drop(&mut self) {
        let mut guard = self
            .active_playlist
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|(id, _)| *id == self.load_id) {
            *guard = None;
        }
    }
}

impl Player {
    /// Create a new idle player for `chat_id` with bounded `queue_limit`.
    pub fn new(chat_id: i64, queue_limit: usize) -> Self {
        Self {
            chat_id,
            queue: ChatQueue::new(queue_limit),
            session: None,
            next_generation: 1,
            idle_since: None,
            next_playlist_id: 1,
            active_playlist: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Snapshot current track, position, and queued tracks.
    pub fn snapshot(&self) -> PlayerSnapshot {
        PlayerSnapshot {
            current: self.session.as_ref().map(|s| s.current.clone()),
            paused: self.session.as_ref().is_some_and(Session::is_paused),
            position_secs: self.session.as_ref().map_or(0, Session::position_secs),
            loop_remaining: self.session.as_ref().map_or(0, |s| s.loop_remaining),
            queued: self.queue.iter().cloned().collect(),
        }
    }

    pub fn is_queue_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn is_playing(&self) -> bool {
        self.session.is_some()
    }

    pub fn idle_since(&self) -> Option<Instant> {
        self.idle_since
    }

    pub fn clear_idle(&mut self) {
        self.idle_since = None;
    }

    pub(super) fn mark_idle_now(&mut self) {
        self.idle_since = Some(Instant::now());
    }

    /// Set remaining loop count for the active track.
    pub fn set_loop(&mut self, count: u32) -> AppResult<()> {
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| AppError::Media("nothing is currently playing".to_string()))?;
        session.loop_remaining = count;
        Ok(())
    }

    pub(super) fn alloc_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation += 1;
        g
    }

    /// Install and return `(load_id, cancel_token, finish_guard)` for background playlist loading.
    pub(crate) fn install_playlist_load(
        &mut self,
    ) -> Option<(u64, CancellationToken, PlaylistLoadFinishGuard)> {
        self.session.as_ref()?;
        let id = self.next_playlist_id;
        self.next_playlist_id += 1;
        let token = CancellationToken::new();
        {
            let mut active = self
                .active_playlist
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, prev)) = active.take() {
                prev.cancel();
            }
            *active = Some((id, token.clone()));
        }
        let guard = PlaylistLoadFinishGuard {
            active_playlist: Arc::clone(&self.active_playlist),
            load_id: id,
        };
        Some((id, token, guard))
    }

    /// Cancel any active background playlist loader for this chat.
    pub(crate) fn cancel_playlist_load(&mut self) {
        let prev = {
            let mut active = self
                .active_playlist
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active.take()
        };
        if let Some((_, token)) = prev {
            token.cancel();
        }
    }

    /// Return whether a background playlist loader is currently active for this chat.
    pub fn has_active_playlist_load(&self) -> bool {
        self.active_playlist
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|(_, cur)| !cur.is_cancelled())
    }

    /// Return whether `(load_id, token)` still belongs to an uncancelled playlist load.
    pub(crate) fn is_playlist_load_active(&self, load_id: u64, token: &CancellationToken) -> bool {
        !token.is_cancelled()
            && self
                .active_playlist
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|(id, cur)| *id == load_id && !cur.is_cancelled())
    }
}
