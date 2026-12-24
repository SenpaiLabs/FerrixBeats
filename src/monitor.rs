// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, info, warn};

use crate::bot::commands::announce_now_playing;
use crate::bot::commands::controls::maybe_autoplay_next;
use crate::bot::reply::send_localized_reply;
use crate::player::{on_track_finished_detail, stop, AdvanceOutcome, Player, PlayerDeps};
use crate::state::AppState;

/// Chats checked at the same time in one lifecycle tick (each check may call Telegram).
const TICK_CONCURRENCY: usize = 8;

type ChatFinishLocks = Arc<Mutex<HashMap<i64, Arc<Mutex<()>>>>>;

async fn prune_finish_lock(locks: &ChatFinishLocks, chat_id: i64, chat_lock: Arc<Mutex<()>>) {
    drop(chat_lock);
    let mut map = locks.lock().await;
    if map.get(&chat_id).is_some_and(|l| Arc::strong_count(l) <= 1) {
        map.remove(&chat_id);
    }
}

async fn handle_finished_track(
    state: AppState,
    locks: ChatFinishLocks,
    chat_lock: Arc<Mutex<()>>,
    chat_id: i64,
    gen_id: u64,
) {
    let guard = chat_lock.lock().await;
    if let Some(player) = state.existing_player(chat_id).await {
        let deps = state.player_deps();
        match on_track_finished_detail(&player, &deps, gen_id).await {
            Ok((AdvanceOutcome::Ended, Some(track))) => {
                if !player.lock().await.has_active_playlist_load() {
                    let _ = maybe_autoplay_next(&state, chat_id, &track).await;
                }
            }
            Ok((AdvanceOutcome::Ended | AdvanceOutcome::Stale, _)) => {}
            Ok((AdvanceOutcome::Playing(track), _)) => {
                if let Err(err) = announce_now_playing(&state, chat_id, None, &track).await {
                    warn!(chat_id, error = %err, "Failed to announce next queued track");
                }
            }
            Err(err) => warn!(chat_id, error = %err, "Failed to advance finished track"),
        }
    }
    drop(guard);
    prune_finish_lock(&locks, chat_id, chat_lock).await;
}

/// Process `(chat_id, gen_id)` stream-finish events serialized per chat until shutdown.
pub async fn run_finished_loop(state: AppState, mut rx: mpsc::UnboundedReceiver<(i64, u64)>) {
    let locks: ChatFinishLocks = Arc::new(Mutex::new(HashMap::new()));
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            item = rx.recv() => {
                let Some((chat_id, gen_id)) = item else { break };
                if state.shutdown.is_cancelled() {
                    break;
                }
                let chat_lock = {
                    let mut map = locks.lock().await;
                    Arc::clone(map.entry(chat_id).or_insert_with(|| Arc::new(Mutex::new(()))))
                };
                let st = state.clone();
                let locks_ref = Arc::clone(&locks);
                state.tracker.spawn(handle_finished_track(st, locks_ref, chat_lock, chat_id, gen_id));
            }
        }
    }
}

/// Run one pass of `auto_end` (empty VC) and `auto_leave` (idle assistant), several chats at a time.
pub async fn run_lifecycle_tick(state: &AppState) {
    let entries: Vec<(i64, Arc<Mutex<Player>>)> = {
        let map = state.players.read().await;
        map.iter().map(|(id, p)| (*id, Arc::clone(p))).collect()
    };
    let deps = state.player_deps();
    let idle_limit = Duration::from_secs(state.config.auto_leave_after_secs);

    stream::iter(entries)
        .for_each_concurrent(TICK_CONCURRENCY, |(chat_id, player)| {
            check_chat(state, &deps, idle_limit, chat_id, player)
        })
        .await;
}

async fn check_chat(
    state: &AppState,
    deps: &PlayerDeps,
    idle_limit: Duration,
    chat_id: i64,
    player: Arc<Mutex<Player>>,
) {
    let (is_playing, idle_since) = {
        let guard = player.lock().await;
        (guard.is_playing(), guard.idle_since())
    };
    if is_playing {
        if state.config.auto_end {
            maybe_auto_end(state, chat_id, &player, deps).await;
        }
        return;
    }
    let Some(since) = idle_since else {
        return;
    };
    if state.config.auto_leave && since.elapsed() >= idle_limit {
        maybe_auto_leave(state, chat_id, &player, idle_limit).await;
    }
}

async fn maybe_auto_end(
    state: &AppState,
    chat_id: i64,
    player: &Arc<Mutex<Player>>,
    deps: &PlayerDeps,
) -> bool {
    let gen_before = {
        let guard = player.lock().await;
        let Some(ref sess) = guard.session else {
            return false;
        };
        sess.generation
    };
    let count = state.call_backend.participant_count(chat_id).await;
    let should_stop = {
        let mut guard = player.lock().await;
        let Some(ref mut sess) = guard.session else {
            return false;
        };
        if sess.generation != gen_before {
            return false;
        }
        if count == Some(0) {
            sess.empty_vc_checks = sess.empty_vc_checks.saturating_add(1);
            sess.empty_vc_checks >= 2
        } else {
            sess.empty_vc_checks = 0;
            false
        }
    };
    if !should_stop {
        return false;
    }
    info!(
        chat_id,
        "Voice chat is empty for two consecutive checks; ending stream via auto_end"
    );
    let _ = stop(player, deps).await;
    let _ = send_localized_reply(
        state.responder.as_ref(),
        &state.i18n,
        state.repo.as_ref(),
        &state.config.default_lang,
        chat_id,
        None,
        "stream_ended",
        &[],
        Vec::new(),
    )
    .await;
    true
}

fn is_idle_past_limit(guard: &Player, idle_limit: Duration) -> bool {
    !guard.is_playing()
        && guard.is_queue_empty()
        && guard
            .idle_since()
            .is_some_and(|s| s.elapsed() >= idle_limit)
}

pub(crate) async fn maybe_auto_leave(
    state: &AppState,
    chat_id: i64,
    player: &Arc<Mutex<Player>>,
    idle_limit: Duration,
) {
    {
        let guard = player.lock().await;
        if !is_idle_past_limit(&guard, idle_limit) {
            return;
        }
    }
    if let Err(err) = state.call_backend.assistant_leave_chat(chat_id).await {
        debug!(chat_id, error = %err, "Assistant auto_leave failed");
        return;
    }
    {
        let mut guard = player.lock().await;
        if !is_idle_past_limit(&guard, idle_limit) {
            return;
        }
        guard.clear_idle();
    }
    info!(chat_id, "Assistant left idle chat via auto_leave");
    let mut map = state.players.write().await;
    let should_prune = map
        .get(&chat_id)
        .and_then(|p| {
            p.try_lock()
                .ok()
                .map(|g| !g.is_playing() && g.is_queue_empty() && g.idle_since().is_none())
        })
        .unwrap_or(false);
    if should_prune {
        map.remove(&chat_id);
    }
}

pub async fn run_lifecycle_monitor(state: AppState) {
    let mut interval = tokio::time::interval(Duration::from_secs(15));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = interval.tick() => run_lifecycle_tick(&state).await,
        }
    }
}
