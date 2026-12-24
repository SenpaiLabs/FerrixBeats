// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use reqwest::Client as HttpClient;
use tokio::sync::{mpsc, Mutex, RwLock, Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::config::Config;
use crate::contracts::{BotRepo, CallBackend, ChatResponder, StorageChannel};
use crate::error::{AppError, AppResult};
use crate::i18n::I18n;
use crate::media::files::build_http_client;
use crate::player::state::FileRefCounter;
use crate::player::{self, Player, PlayerDeps};

const MAX_CACHED_KNOWN_TARGETS: usize = 20_000;
/// Songs one chat may have loading (searching or downloading) at the same time.
const MAX_JOBS_PER_CHAT: usize = 2;
const MAX_COOLDOWN_ENTRIES: usize = 10_000;

/// One of a chat's loading slots; the slot is freed when this is dropped.
pub struct ChatJobGuard {
    jobs: Arc<StdMutex<HashMap<i64, usize>>>,
    chat_id: i64,
}

impl Drop for ChatJobGuard {
    fn drop(&mut self) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = jobs.get_mut(&self.chat_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                jobs.remove(&self.chat_id);
            }
        }
    }
}

/// Claim a loading slot for `chat_id`, or `None` when it already has [`MAX_JOBS_PER_CHAT`].
fn claim_chat_job(jobs: &Arc<StdMutex<HashMap<i64, usize>>>, chat_id: i64) -> Option<ChatJobGuard> {
    let mut map = jobs.lock().unwrap_or_else(PoisonError::into_inner);
    let count = map.entry(chat_id).or_insert(0);
    if *count >= MAX_JOBS_PER_CHAT {
        return None;
    }
    *count += 1;
    Some(ChatJobGuard {
        jobs: Arc::clone(jobs),
        chat_id,
    })
}

/// `Err(seconds_to_wait)` when `user_id` ran a heavy command less than `cooldown` before `now`.
fn cooldown_wait(
    map: &mut HashMap<i64, Instant>,
    user_id: i64,
    now: Instant,
    cooldown: Duration,
) -> Result<(), u64> {
    if map.len() >= MAX_COOLDOWN_ENTRIES {
        map.retain(|_, last| now.duration_since(*last) < cooldown);
    }
    if let Some(last) = map.get(&user_id) {
        let since = now.duration_since(*last);
        if since < cooldown {
            return Err((cooldown - since).as_secs() + 1);
        }
    }
    map.insert(user_id, now);
    Ok(())
}

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub repo: Arc<dyn BotRepo>,
    pub i18n: I18n,
    pub responder: Arc<dyn ChatResponder>,
    /// Without leading `@`; used to strip `/cmd@BotName`.
    pub bot_username: String,
    pub started_at: Instant,
    /// One lock per chat (never a single global player lock).
    pub players: Arc<RwLock<HashMap<i64, Arc<Mutex<Player>>>>>,
    pub file_refs: Arc<FileRefCounter>,
    pub http: HttpClient,
    pub ytdlp_bin: PathBuf,
    pub ffmpeg_bin: PathBuf,
    pub call_backend: Arc<dyn CallBackend>,
    pub storage_channel: Option<Arc<dyn StorageChannel>>,
    /// Receives `(chat_id, generation)` when a stream finishes.
    pub finished_tx: mpsc::UnboundedSender<(i64, u64)>,
    pub tracker: TaskTracker,
    pub shutdown: CancellationToken,
    /// Signals `main` to re-exec after draining tasks (`/restart`).
    pub restart_requested: Arc<AtomicBool>,
    /// Reused across `/status` calls so CPU usage compares against a prior baseline.
    pub sys: Arc<std::sync::Mutex<Option<sysinfo::System>>>,
    /// Bounded cache of IDs already persisted to `known_targets`.
    pub known_targets_cache: Arc<RwLock<HashSet<i64>>>,
    /// Bounds concurrent `yt-dlp` probe/download subprocesses.
    pub ytdlp_semaphore: Arc<Semaphore>,
    /// Songs currently loading per chat, capped at [`MAX_JOBS_PER_CHAT`].
    chat_jobs: Arc<StdMutex<HashMap<i64, usize>>>,
    /// When each user last ran a heavy command, for `user_cooldown_secs`.
    cooldowns: Arc<StdMutex<HashMap<i64, Instant>>>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        repo: Arc<dyn BotRepo>,
        i18n: I18n,
        responder: Arc<dyn ChatResponder>,
        bot_username: impl Into<String>,
        ytdlp_bin: PathBuf,
        ffmpeg_bin: PathBuf,
        call_backend: Arc<dyn CallBackend>,
        storage_channel: Option<Arc<dyn StorageChannel>>,
        finished_tx: mpsc::UnboundedSender<(i64, u64)>,
        tracker: TaskTracker,
        shutdown: CancellationToken,
    ) -> Self {
        let sys = sysinfo::System::new().ok().map(|mut s| {
            s.refresh_cpu_usage();
            s
        });
        let ytdlp_permits = config.ytdlp_concurrency.max(1);
        Self {
            config,
            repo,
            i18n,
            responder,
            bot_username: bot_username.into(),
            started_at: Instant::now(),
            players: Arc::new(RwLock::new(HashMap::new())),
            file_refs: Arc::new(FileRefCounter::new()),
            http: build_http_client(),
            ytdlp_bin,
            ffmpeg_bin,
            call_backend,
            storage_channel,
            finished_tx,
            tracker,
            shutdown,
            restart_requested: Arc::new(AtomicBool::new(false)),
            sys: Arc::new(std::sync::Mutex::new(sys)),
            known_targets_cache: Arc::new(RwLock::new(HashSet::new())),
            ytdlp_semaphore: Arc::new(Semaphore::new(ytdlp_permits)),
            chat_jobs: Arc::new(StdMutex::new(HashMap::new())),
            cooldowns: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub async fn acquire_ytdlp_permit(&self) -> AppResult<SemaphorePermit<'_>> {
        crate::media::ytdlp::acquire_ytdlp_slot(&self.ytdlp_semaphore).await
    }

    /// Claim one of the chat's loading slots, or say that the chat already has too many.
    pub fn begin_chat_job(&self, chat_id: i64) -> AppResult<ChatJobGuard> {
        claim_chat_job(&self.chat_jobs, chat_id).ok_or_else(|| {
            AppError::LimitExceeded(
                "Two songs are already loading in this chat. Wait for one to finish.".to_string(),
            )
        })
    }

    /// Refuse a heavy command from a user who ran one less than `user_cooldown_secs` ago.
    pub fn check_cooldown(&self, user_id: i64) -> AppResult<()> {
        let cooldown = Duration::from_secs(self.config.user_cooldown_secs);
        if cooldown.is_zero() || user_id == self.config.owner_id {
            return Ok(());
        }
        let mut map = self
            .cooldowns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cooldown_wait(&mut map, user_id, Instant::now(), cooldown)
            .map_err(|wait| AppError::LimitExceeded(format!("Slow down. Try again in {wait} s.")))
    }

    /// How many more tracks `chat_id` can take: free queue room, plus one while nothing plays.
    pub async fn queue_slots_left(&self, chat_id: i64) -> usize {
        match self.existing_player(chat_id).await {
            Some(p) => {
                let snap = p.lock().await.snapshot();
                let active_slot = usize::from(snap.current.is_none());
                self.config
                    .queue_limit
                    .saturating_sub(snap.queued.len())
                    .saturating_add(active_slot)
            }
            None => self.config.queue_limit + 1,
        }
    }

    /// Look up an existing [`Player`] without allocating an idle entry.
    pub async fn existing_player(&self, chat_id: i64) -> Option<Arc<Mutex<Player>>> {
        self.players.read().await.get(&chat_id).cloned()
    }

    /// Look up an active [`Player`] or return `"nothing is currently playing"`.
    pub async fn require_player(
        &self,
        chat_id: i64,
    ) -> crate::error::AppResult<Arc<Mutex<Player>>> {
        self.existing_player(chat_id).await.ok_or_else(|| {
            crate::error::AppError::Media("nothing is currently playing".to_string())
        })
    }

    /// Get or insert the per-chat [`Player`] without holding the map lock across awaits.
    pub async fn player_for(&self, chat_id: i64) -> Arc<Mutex<Player>> {
        if let Some(existing) = self.players.read().await.get(&chat_id).cloned() {
            return existing;
        }
        let mut map = self.players.write().await;
        Arc::clone(
            map.entry(chat_id).or_insert_with(|| {
                Arc::new(Mutex::new(Player::new(chat_id, self.config.queue_limit)))
            }),
        )
    }

    pub fn player_deps(&self) -> PlayerDeps {
        PlayerDeps {
            ffmpeg_bin: self.ffmpeg_bin.clone(),
            call_backend: Arc::clone(&self.call_backend),
            file_refs: Arc::clone(&self.file_refs),
            finished_tx: self.finished_tx.clone(),
            tracker: self.tracker.clone(),
            shutdown: self.shutdown.clone(),
        }
    }

    /// `(chat_id, current_title)` for every chat currently playing.
    pub async fn active_playing_chats(&self) -> Vec<(i64, String)> {
        let entries: Vec<(i64, Arc<Mutex<Player>>)> = {
            let map = self.players.read().await;
            map.iter().map(|(id, p)| (*id, Arc::clone(p))).collect()
        };
        let mut active = Vec::new();
        for (chat_id, p) in entries {
            let snap = p.lock().await.snapshot();
            if let Some(track) = snap.current {
                active.push((chat_id, track.title));
            }
        }
        active
    }

    /// Stop all active players without holding the map lock across awaits.
    pub async fn stop_all_players(&self) {
        let players: Vec<Arc<Mutex<Player>>> = {
            let map = self.players.read().await;
            map.values().cloned().collect()
        };
        let deps = self.player_deps();
        for p in players {
            let _ = player::stop(&p, &deps).await;
        }
    }

    /// Claim `target_id` in cache; returns `true` when DB persistence should run.
    pub async fn claim_known_target(&self, target_id: i64) -> bool {
        if self.known_targets_cache.read().await.contains(&target_id) {
            return false;
        }
        let mut cache = self.known_targets_cache.write().await;
        if cache.contains(&target_id) {
            return false;
        }
        if cache.len() >= MAX_CACHED_KNOWN_TARGETS {
            if let Some(victim) = cache.iter().next().copied() {
                cache.remove(&victim);
            }
        }
        cache.insert(target_id);
        true
    }

    /// Release a failed claim so a later update can retry DB persistence.
    pub async fn unclaim_known_target(&self, target_id: i64) {
        self.known_targets_cache.write().await.remove(&target_id);
    }

    pub async fn chat_settings(&self, chat_id: i64) -> AppResult<crate::models::ChatSettings> {
        self.repo
            .get_chat_settings(chat_id, &self.config.default_lang)
            .await
    }

    pub fn uptime_string(&self) -> String {
        let mut rem = self.started_at.elapsed().as_secs();
        let days = rem / 86_400;
        rem %= 86_400;
        let hours = rem / 3_600;
        rem %= 3_600;
        let mins = rem / 60;
        let secs = rem % 60;
        let mut parts = Vec::with_capacity(4);
        if days > 0 {
            parts.push(format!("{days}d"));
        }
        if hours > 0 {
            parts.push(format!("{hours}h"));
        }
        if mins > 0 {
            parts.push(format!("{mins}m"));
        }
        if secs > 0 || parts.is_empty() {
            parts.push(format!("{secs}s"));
        }
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_gets_two_loading_slots_and_dropping_frees_them() {
        let jobs = Arc::new(StdMutex::new(HashMap::new()));
        let first = claim_chat_job(&jobs, 1).expect("slot 1");
        let _second = claim_chat_job(&jobs, 1).expect("slot 2");
        assert!(claim_chat_job(&jobs, 1).is_none(), "third song must wait");
        assert!(
            claim_chat_job(&jobs, 2).is_some(),
            "other chats are independent"
        );
        drop(first);
        assert!(
            claim_chat_job(&jobs, 1).is_some(),
            "a freed slot can be reused"
        );
    }

    #[test]
    fn finished_jobs_leave_nothing_behind() {
        let jobs = Arc::new(StdMutex::new(HashMap::new()));
        let guards: Vec<_> = (0..MAX_JOBS_PER_CHAT)
            .map(|_| claim_chat_job(&jobs, 7).unwrap())
            .collect();
        drop(guards);
        assert!(jobs.lock().unwrap().is_empty());
    }

    #[test]
    fn cooldown_refuses_a_repeat_and_reports_the_wait() {
        let cooldown = Duration::from_secs(3);
        let mut map = HashMap::new();
        let t0 = Instant::now();
        assert_eq!(cooldown_wait(&mut map, 1, t0, cooldown), Ok(()));
        assert_eq!(
            cooldown_wait(&mut map, 1, t0 + Duration::from_secs(1), cooldown),
            Err(3)
        );
        assert_eq!(cooldown_wait(&mut map, 2, t0, cooldown), Ok(()), "per user");
        assert_eq!(cooldown_wait(&mut map, 1, t0 + cooldown, cooldown), Ok(()));
    }

    #[test]
    fn full_cooldown_map_drops_expired_entries() {
        let cooldown = Duration::from_secs(3);
        let t0 = Instant::now();
        let mut map: HashMap<i64, Instant> = (0..MAX_COOLDOWN_ENTRIES as i64)
            .map(|id| (id, t0))
            .collect();
        let later = t0 + Duration::from_secs(10);
        assert_eq!(cooldown_wait(&mut map, -1, later, cooldown), Ok(()));
        assert_eq!(map.len(), 1);
    }
}
