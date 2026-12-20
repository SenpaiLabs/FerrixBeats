// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::sync::Arc;

use tokio::sync::Mutex;

use crate::contracts::Track;
use crate::error::AppResult;
use crate::player::controls::{
    detach_session, rollback_failed_start, spawn_if_current_gen, stop_and_release, stop_detached,
    SpawnStatus, StoppedSession,
};
use crate::player::state::Session;
use crate::player::{AdvanceOutcome, Player, PlayerDeps};

enum AdvanceStep {
    Replay(i64, StoppedSession, u64),
    Next(i64, StoppedSession, Track, u64),
    End(i64, Option<StoppedSession>),
}

/// Skip the active track and immediately start the next queued track (or leave the call).
pub async fn skip(player: &Arc<Mutex<Player>>, deps: &PlayerDeps) -> AppResult<AdvanceOutcome> {
    let (outcome, _) = advance_internal(player, deps, None, false).await?;
    Ok(outcome)
}

/// Advance playback when a stream naturally finishes `generation`, honoring `loop_remaining`.
pub async fn on_track_finished(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    generation: u64,
) -> AppResult<AdvanceOutcome> {
    let (outcome, _) = advance_internal(player, deps, Some(generation), true).await?;
    Ok(outcome)
}

/// Advance playback on natural track finish, also returning the ended [`Track`] read under lock.
pub async fn on_track_finished_detail(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    generation: u64,
) -> AppResult<(AdvanceOutcome, Option<Track>)> {
    advance_internal(player, deps, Some(generation), true).await
}

async fn advance_internal(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    expected_gen: Option<u64>,
    respect_loop: bool,
) -> AppResult<(AdvanceOutcome, Option<Track>)> {
    let Some(step) = plan_advance_step(player, expected_gen, respect_loop).await else {
        let outcome = if expected_gen.is_some() {
            AdvanceOutcome::Stale
        } else {
            AdvanceOutcome::Ended
        };
        return Ok((outcome, None));
    };
    execute_advance_step(player, deps, step).await
}

async fn plan_advance_step(
    player: &Arc<Mutex<Player>>,
    expected_gen: Option<u64>,
    respect_loop: bool,
) -> Option<AdvanceStep> {
    let mut guard = player.lock().await;
    if let Some(exp) = expected_gen {
        if guard.session.as_ref().is_none_or(|s| s.generation != exp) {
            return None;
        }
    }
    let old = guard.session.take()?;

    if respect_loop && old.loop_remaining > 0 {
        let gen_id = guard.alloc_generation();
        let track = old.current.clone();
        guard.session = Some(Session::new(track, 0, old.loop_remaining - 1, gen_id));
        Some(AdvanceStep::Replay(
            guard.chat_id,
            detach_session(old),
            gen_id,
        ))
    } else if let Some(next_track) = guard.queue.pop_next() {
        let gen_id = guard.alloc_generation();
        guard.session = Some(Session::new(next_track.clone(), 0, 0, gen_id));
        Some(AdvanceStep::Next(
            guard.chat_id,
            detach_session(old),
            next_track,
            gen_id,
        ))
    } else {
        guard.mark_idle_now();
        Some(AdvanceStep::End(guard.chat_id, Some(detach_session(old))))
    }
}

async fn execute_advance_step(
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
    step: AdvanceStep,
) -> AppResult<(AdvanceOutcome, Option<Track>)> {
    match step {
        AdvanceStep::Replay(chat_id, stopped, gen_id) => {
            let track = stopped.track.clone();
            stop_detached(stopped).await;
            spawn_if_current_gen(player, chat_id, gen_id, 0, deps).await;
            Ok((AdvanceOutcome::Playing(track), None))
        }
        AdvanceStep::Next(chat_id, stopped, next_track, gen_id) => {
            stop_and_release(stopped, deps).await;
            if let Err(err) = deps
                .call_backend
                .join_call(chat_id, next_track.is_video)
                .await
            {
                rollback_failed_start(player, deps, gen_id, &next_track.local_path).await;
                let _ = deps.call_backend.leave(chat_id).await;
                return Err(err);
            }
            match spawn_if_current_gen(player, chat_id, gen_id, 0, deps).await {
                SpawnStatus::Spawned => Ok((AdvanceOutcome::Playing(next_track), None)),
                SpawnStatus::Cleared => {
                    let _ = deps.call_backend.leave(chat_id).await;
                    Ok((AdvanceOutcome::Ended, None))
                }
                SpawnStatus::Replaced => Ok((AdvanceOutcome::Stale, None)),
            }
        }
        AdvanceStep::End(chat_id, stopped) => {
            let ended_track = stopped.as_ref().map(|s| s.track.clone());
            if let Some(s) = stopped {
                stop_and_release(s, deps).await;
            }
            deps.call_backend.leave(chat_id).await?;
            Ok((AdvanceOutcome::Ended, ended_track))
        }
    }
}
