// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::contracts::Track;
use crate::error::{AppError, AppResult};
use crate::player::pipeline::{run_stream_job, StreamJob};
use crate::player::state::Session;
use crate::player::{PlayOutcome, Player, PlayerDeps};

pub(super) struct StoppedSession {
    pub cancel: CancellationToken,
    pub task: Option<JoinHandle<()>>,
    pub track: Track,
}

pub(super) fn detach_session(session: Session) -> StoppedSession {
    StoppedSession {
        cancel: session.cancel,
        task: session.task,
        track: session.current,
    }
}

pub(super) async fn stop_detached(stopped: StoppedSession) {
    stopped.cancel.cancel();
    if let Some(task) = stopped.task {
        let _ = task.await;
    }
}

pub(super) async fn stop_and_release(stopped: StoppedSession, deps: &PlayerDeps) {
    let old_path = stopped.track.local_path.clone();
    stop_detached(stopped).await;
    deps.file_refs.release(&old_path);
}

fn spawn_session_task(chat_id: i64, session: &mut Session, seek_secs: u64, deps: &PlayerDeps) {
    let child_cancel = deps.shutdown.child_token();
    session.cancel = child_cancel.clone();
    let job = StreamJob {
        chat_id,
        generation: session.generation,
        track: session.current.clone(),
        seek_secs,
        ffmpeg_bin: deps.ffmpeg_bin.clone(),
        call_backend: Arc::clone(&deps.call_backend),
        paused: Arc::clone(&session.paused),
        played_secs: Arc::clone(&session.played_secs),
        cancel: child_cancel,
        finished_tx: deps.finished_tx.clone(),
    };
    session.task = Some(deps.tracker.spawn(run_stream_job(job)));
}

pub(super) enum SpawnStatus {
    Spawned,
    Cleared,
    Replaced,
}

pub(super) async fn spawn_if_current_gen(
    player: &Arc<Mutex<Player>>,
    chat_id: i64,
    gen_id: u64,
    seek_secs: u64,
    deps: &PlayerDeps,
) -> SpawnStatus {
    let mut guard = player.lock().await;
    match guard.session.as_mut() {
        Some(sess) if sess.generation == gen_id => {
            spawn_session_task(chat_id, sess, seek_secs, deps);
            SpawnStatus::Spawned
        }
        Some(_) => SpawnStatus::Replaced,
        None => SpawnStatus::Cleared,
    }
}

pub(super) async fn rollback_failed_start(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    gen_id: u64,
    local_path: &Path,
) {
    let queued = {
        let mut guard = player.lock().await;
        if guard
            .session
            .as_ref()
            .is_some_and(|s| s.generation == gen_id)
        {
            guard.session = None;
            guard.mark_idle_now();
        }
        if guard.session.is_none() {
            guard.cancel_playlist_load();
            guard.queue.clear()
        } else {
            Vec::new()
        }
    };
    deps.file_refs.release(local_path);
    for q in queued {
        deps.file_refs.release(&q.local_path);
    }
}

/// Play `track` immediately if idle, or append it to the chat queue.
pub async fn play_or_enqueue(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    track: Track,
) -> AppResult<PlayOutcome> {
    enqueue_inner(player, deps, track, None).await
}

/// Enqueue `track` (or start a fresh session if natural-end left idle) for an active playlist load.
pub(crate) async fn enqueue_for_playlist(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    track: Track,
    load_id: u64,
    cancel: &CancellationToken,
) -> AppResult<PlayOutcome> {
    enqueue_inner(player, deps, track, Some((load_id, cancel))).await
}

async fn enqueue_inner(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    track: Track,
    playlist_guard: Option<(u64, &CancellationToken)>,
) -> AppResult<PlayOutcome> {
    deps.file_refs.acquire(&track.local_path);
    let action = {
        let mut guard = player.lock().await;
        if let Some((load_id, cancel)) = playlist_guard {
            if !guard.is_playlist_load_active(load_id, cancel) {
                drop(guard);
                deps.file_refs.release(&track.local_path);
                return Err(AppError::Media("playlist loading cancelled".to_string()));
            }
        }
        if guard.session.is_some() {
            match guard.queue.push(track.clone()) {
                Ok(position) => Ok(position),
                Err(err) => {
                    drop(guard);
                    deps.file_refs.release(&track.local_path);
                    return Err(err);
                }
            }
        } else {
            let gen_id = guard.alloc_generation();
            guard.clear_idle();
            guard.session = Some(Session::new(track.clone(), 0, 0, gen_id));
            Err((guard.chat_id, gen_id))
        }
    };

    match action {
        Ok(position) => Ok(PlayOutcome::Queued { track, position }),
        Err((chat_id, gen_id)) => {
            start_allocated_session(player, deps, track, chat_id, gen_id).await
        }
    }
}

async fn start_allocated_session(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    track: Track,
    chat_id: i64,
    gen_id: u64,
) -> AppResult<PlayOutcome> {
    if let Err(err) = deps.call_backend.join_call(chat_id, track.is_video).await {
        rollback_failed_start(player, deps, gen_id, &track.local_path).await;
        return Err(err);
    }
    match spawn_if_current_gen(player, chat_id, gen_id, 0, deps).await {
        SpawnStatus::Spawned => Ok(PlayOutcome::Started(track)),
        SpawnStatus::Cleared => {
            let _ = deps.call_backend.leave(chat_id).await;
            Err(AppError::Media(
                "playback stopped before call connected".to_string(),
            ))
        }
        SpawnStatus::Replaced => Err(AppError::Media(
            "playback changed before call connected".to_string(),
        )),
    }
}

/// Pause the active session for `player`.
pub async fn pause(player: &Arc<Mutex<Player>>, deps: &PlayerDeps) -> AppResult<()> {
    set_paused(player, deps, true).await
}

/// Resume a paused session for `player`.
pub async fn resume(player: &Arc<Mutex<Player>>, deps: &PlayerDeps) -> AppResult<()> {
    set_paused(player, deps, false).await
}

async fn set_paused(player: &Arc<Mutex<Player>>, deps: &PlayerDeps, paused: bool) -> AppResult<()> {
    let chat_id = {
        let guard = player.lock().await;
        let sess = guard
            .session
            .as_ref()
            .ok_or_else(|| AppError::Media("nothing is currently playing".to_string()))?;
        sess.paused.store(paused, Ordering::Release);
        guard.chat_id
    };
    if paused {
        let _ = deps.call_backend.pause(chat_id)?;
    } else {
        let _ = deps.call_backend.resume(chat_id)?;
    }
    Ok(())
}

/// Seek forward or backward in the currently playing track by `offset_secs`.
pub async fn seek(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    offset_secs: u64,
    forward: bool,
) -> AppResult<u64> {
    let (chat_id, stopped, clamped, gen_id) = {
        let mut guard = player.lock().await;
        let old = guard
            .session
            .take()
            .ok_or_else(|| AppError::Media("nothing is currently playing".to_string()))?;
        let clamped = compute_seek_target(&old, offset_secs, forward);
        let next = Session::new(
            old.current.clone(),
            clamped,
            old.loop_remaining,
            guard.alloc_generation(),
        );
        next.paused.store(old.is_paused(), Ordering::Release);
        let gen_id = next.generation;
        guard.session = Some(next);
        (guard.chat_id, detach_session(old), clamped, gen_id)
    };

    stop_detached(stopped).await;
    spawn_if_current_gen(player, chat_id, gen_id, clamped, deps).await;
    Ok(clamped)
}

fn compute_seek_target(old: &Session, offset_secs: u64, forward: bool) -> u64 {
    let cur = old.position_secs();
    let raw = if forward {
        cur.saturating_add(offset_secs)
    } else {
        cur.saturating_sub(offset_secs)
    };
    if old.current.duration_secs > 0 {
        raw.min(old.current.duration_secs.saturating_sub(1))
    } else {
        raw
    }
}

/// Stop active playback, clear the queue, release all file references, and leave the voice chat.
pub async fn stop(player: &Arc<Mutex<Player>>, deps: &PlayerDeps) -> AppResult<()> {
    let (chat_id, stopped, queued) = {
        let mut guard = player.lock().await;
        guard.cancel_playlist_load();
        let stopped = guard.session.take().map(detach_session);
        let queued = guard.queue.clear();
        guard.mark_idle_now();
        (guard.chat_id, stopped, queued)
    };

    if let Some(s) = stopped {
        stop_and_release(s, deps).await;
    }
    for q in queued {
        deps.file_refs.release(&q.local_path);
    }
    deps.call_backend.leave(chat_id).await
}
