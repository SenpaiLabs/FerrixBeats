// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use grammers_client::tl;
use grammers_client::Client;
use grammers_mtsender::{SenderPool, SenderPoolFatHandle};
use grammers_session::storages::MemorySession;
use grammers_session::types::PeerRef;
use grammers_session::SessionData;
use tokio::sync::RwLock;
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

use crate::bot::session::{export_memory_session_string, parse_session_string};
use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::media::files::{bounded_insert, write_private_file};

const BOT_SESSION_FILE: &str = "bot.session";
const MAX_CACHED_PEERS: usize = 10_000;
const MAX_CACHED_PHOTOS: usize = 128;
const MAX_CACHED_ADMINS: usize = 5_000;
const ADMIN_CACHE_TTL: Duration = Duration::from_secs(60);

type AdminCache = Arc<RwLock<HashMap<(i64, i64), (Instant, bool)>>>;

struct HandlesCleanupGuard(Vec<SenderPoolFatHandle>);

impl HandlesCleanupGuard {
    fn disarm(mut self) -> Vec<SenderPoolFatHandle> {
        std::mem::take(&mut self.0)
    }
}

impl Drop for HandlesCleanupGuard {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.quit();
        }
    }
}

/// Connected Telegram bot client and 1..3 assistant user clients.
#[derive(Clone)]
pub struct TelegramClients {
    pub bot: Client,
    pub bot_username: String,
    pub assistants: Vec<Client>,
    handles: Vec<SenderPoolFatHandle>,
    peer_refs: Arc<RwLock<HashMap<i64, PeerRef>>>,
    photo_cache: Arc<RwLock<HashMap<String, tl::types::InputMediaPhoto>>>,
    admin_cache: AdminCache,
}

/// Pair of connected [`TelegramClients`] and the initial bot update receiver.
pub struct ConnectedTelegram {
    pub clients: TelegramClients,
    pub bot_updates: tokio::sync::mpsc::Receiver<grammers_session::updates::UpdatesLike>,
}

/// Spawned MTProto [`Client`] backed by an in-memory session pool.
pub struct SpawnedClient {
    pub session: Arc<MemorySession>,
    pub handle: SenderPoolFatHandle,
    pub client: Client,
    pub updates: tokio::sync::mpsc::Receiver<grammers_session::updates::UpdatesLike>,
    pub runner_task: Option<tokio::task::JoinHandle<()>>,
}

/// Construct a [`MemorySession`] client pool, spawning the MTProto runner onto `tracker` when provided.
pub fn spawn_memory_client(
    api_id: i32,
    session_data: SessionData,
    tracker: Option<&TaskTracker>,
) -> SpawnedClient {
    let session = Arc::new(MemorySession::from(session_data));
    let SenderPool {
        runner,
        updates,
        handle,
    } = SenderPool::new(Arc::clone(&session), api_id);
    let client = Client::new(handle.clone());
    let runner_task = match tracker {
        Some(t) => {
            t.spawn(async move {
                runner.run().await;
            });
            None
        }
        None => Some(tokio::spawn(async move {
            runner.run().await;
        })),
    };
    SpawnedClient {
        session,
        handle,
        client,
        updates,
        runner_task,
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedBotSession {
    fingerprint: String,
    session: String,
}

fn bot_session_fingerprint(api_id: i32, bot_token: &str) -> String {
    // 128-bit deterministic FNV-1a tag binding the cached session to API_ID + BOT_TOKEN without writing secrets.
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0xaf63bd4c8601b7df;
    for b in api_id
        .to_le_bytes()
        .into_iter()
        .chain(bot_token.trim().as_bytes().iter().copied())
    {
        h1 = (h1 ^ u64::from(b)).wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x100000001b3) ^ u64::from(b);
    }
    format!("{h1:016x}{h2:016x}")
}

pub(crate) fn load_cached_bot_session(
    path: &Path,
    api_id: i32,
    bot_token: &str,
) -> Option<SessionData> {
    let raw = std::fs::read_to_string(path).ok()?;
    let cached: CachedBotSession = serde_json::from_str(&raw).ok()?;
    if cached.fingerprint != bot_session_fingerprint(api_id, bot_token) {
        return None;
    }
    parse_session_string(&cached.session).ok()
}

pub(crate) fn save_cached_bot_session(
    path: &Path,
    api_id: i32,
    bot_token: &str,
    session: &str,
) -> AppResult<()> {
    let payload = serde_json::to_vec(&CachedBotSession {
        fingerprint: bot_session_fingerprint(api_id, bot_token),
        session: session.to_string(),
    })?;
    write_private_file(path, &payload)
}

/// Resolve a Telegram dialog ID into a [`PeerRef`] using any authorized MTProto `client`.
pub async fn resolve_peer_with(client: &Client, chat_id: i64) -> AppResult<PeerRef> {
    let peer_id = grammers_session::types::PeerId::from_bot_api_dialog_id(chat_id)
        .ok_or_else(|| AppError::Telegram(format!("invalid dialog id {chat_id}")))?;
    let peer = client.resolve_peer(peer_id.to_ambient_ref()).await?;
    peer.to_ref()
        .await
        .map_err(|e| AppError::Telegram(e.to_string()))?
        .ok_or_else(|| AppError::Telegram(format!("missing peer access hash for dialog {chat_id}")))
}

impl TelegramClients {
    /// Connect and verify authorization for the bot token and all configured assistant sessions.
    pub async fn connect(cfg: &Config, tracker: &TaskTracker) -> AppResult<ConnectedTelegram> {
        let cached =
            load_cached_bot_session(Path::new(BOT_SESSION_FILE), cfg.api_id, &cfg.bot_token);
        let had_cached = cached.is_some();
        let SpawnedClient {
            session: bot_session,
            handle: bot_handle,
            client: bot,
            updates: bot_updates,
            ..
        } = spawn_memory_client(cfg.api_id, cached.unwrap_or_default(), Some(tracker));
        let mut guard = HandlesCleanupGuard(vec![bot_handle]);

        let signed_in = if !bot.is_authorized().await? {
            bot.bot_sign_in(&cfg.bot_token, &cfg.api_hash).await?;
            true
        } else {
            false
        };
        let me = bot.get_me().await?;
        if signed_in || !had_cached {
            match export_memory_session_string(&bot_session, Some(me.id())).await {
                Ok(encoded) => {
                    if let Err(err) = save_cached_bot_session(
                        Path::new(BOT_SESSION_FILE),
                        cfg.api_id,
                        &cfg.bot_token,
                        &encoded,
                    ) {
                        warn!(error = %err, "Failed to persist bot session cache");
                    }
                }
                Err(err) => warn!(error = %err, "Failed to export bot session cache"),
            }
        }
        let bot_username = me
            .username()
            .map_or_else(|| "ferrixbeatbot".to_string(), str::to_ascii_lowercase);
        info!(bot_id = me.raw.id(), username = %bot_username, "Bot client authorized");

        let mut assistants = Vec::with_capacity(cfg.sessions.len());
        for (idx, raw_session) in cfg.sessions.iter().enumerate() {
            let (handle, assistant) =
                connect_assistant(cfg.api_id, idx, raw_session, tracker).await?;
            guard.0.push(handle);
            assistants.push(assistant);
        }

        Ok(ConnectedTelegram {
            clients: Self {
                bot,
                bot_username,
                assistants,
                handles: guard.disarm(),
                peer_refs: Arc::new(RwLock::new(HashMap::new())),
                photo_cache: Arc::new(RwLock::new(HashMap::new())),
                admin_cache: Arc::new(RwLock::new(HashMap::new())),
            },
            bot_updates,
        })
    }

    /// Remember a [`PeerRef`] seen in updates so replies and media uploads can address it.
    pub async fn remember_peer(&self, peer_ref: PeerRef) {
        if let Some(dialog_id) = peer_ref.id.bot_api_dialog_id() {
            self.cache_peer_ref(dialog_id, peer_ref).await;
        }
    }

    /// Share the bot's resolved [`PeerRef`] cache with other components without introducing crate cycles.
    pub fn bot_peer_refs(&self) -> Arc<RwLock<HashMap<i64, PeerRef>>> {
        Arc::clone(&self.peer_refs)
    }

    async fn cache_peer_ref(&self, dialog_id: i64, peer_ref: PeerRef) {
        let mut map = self.peer_refs.write().await;
        bounded_insert(&mut map, MAX_CACHED_PEERS, dialog_id, peer_ref);
    }

    /// Look up a cached [`PeerRef`] or ask Telegram to resolve the peer by Bot API dialog ID.
    pub async fn resolve_peer_ref(&self, chat_id: i64) -> AppResult<PeerRef> {
        if let Some(cached) = self.peer_refs.read().await.get(&chat_id).copied() {
            return Ok(cached);
        }
        let peer_ref = resolve_peer_with(&self.bot, chat_id).await?;
        self.cache_peer_ref(chat_id, peer_ref).await;
        Ok(peer_ref)
    }

    pub(crate) async fn get_cached_photo(&self, key: &str) -> Option<tl::types::InputMediaPhoto> {
        self.photo_cache.read().await.get(key).cloned()
    }

    pub(crate) async fn cache_photo(&self, key: String, photo: tl::types::InputMediaPhoto) {
        let mut cache = self.photo_cache.write().await;
        bounded_insert(&mut cache, MAX_CACHED_PHOTOS, key, photo);
    }

    pub(crate) async fn evict_cached_photo(&self, key: &str) {
        self.photo_cache.write().await.remove(key);
    }

    /// Check Telegram administrator rights for `user_id` inside `chat_id` (cached for 60s).
    pub async fn is_chat_admin(&self, chat_id: i64, user_id: i64) -> bool {
        let key = (chat_id, user_id);
        let now = Instant::now();
        if let Some(&(checked_at, is_admin)) = self.admin_cache.read().await.get(&key) {
            if now.duration_since(checked_at) < ADMIN_CACHE_TTL {
                return is_admin;
            }
        }
        let Ok(chat_ref) = self.resolve_peer_ref(chat_id).await else {
            return false;
        };
        let Ok(user_ref) = self.resolve_peer_ref(user_id).await else {
            return false;
        };
        match self.bot.get_permissions(chat_ref, user_ref).await {
            Ok(perms) => {
                let is_admin = perms.is_admin();
                let mut cache = self.admin_cache.write().await;
                if cache.len() >= MAX_CACHED_ADMINS && !cache.contains_key(&key) {
                    cache.retain(|_, (ts, _)| now.duration_since(*ts) < ADMIN_CACHE_TTL);
                }
                bounded_insert(&mut cache, MAX_CACHED_ADMINS, key, (now, is_admin));
                is_admin
            }
            Err(err) => {
                warn!(chat_id, user_id, error = %err, "Failed to query chat permissions");
                false
            }
        }
    }

    /// Close all MTProto sender pools gracefully on shutdown.
    pub fn shutdown(&self) {
        for handle in &self.handles {
            handle.quit();
        }
    }
}

async fn connect_assistant(
    api_id: i32,
    idx: usize,
    raw_session: &str,
    tracker: &TaskTracker,
) -> AppResult<(SenderPoolFatHandle, Client)> {
    let key = format!("SESSION_{}", idx + 1);
    let session_data =
        parse_session_string(raw_session).map_err(|err| AppError::config(&key, err.to_string()))?;
    let SpawnedClient {
        handle,
        client: assistant,
        ..
    } = spawn_memory_client(api_id, session_data, Some(tracker));

    if !assistant.is_authorized().await? {
        return Err(AppError::config(
            key,
            "assistant session is not authorized or expired",
        ));
    }
    let ame = assistant.get_me().await?;
    info!(
        assistant_index = idx + 1,
        assistant_id = ame.raw.id(),
        "Assistant session authorized"
    );
    Ok((handle, assistant))
}
