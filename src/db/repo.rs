// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use mongodb::bson::{self, doc, Document};
use mongodb::error::{ErrorKind, WriteFailure};
use mongodb::options::{FindOneAndUpdateOptions, ReturnDocument};
use mongodb::Collection;
use serde::Serialize;

use crate::contracts::{BotRepo, BoxFuture};
use crate::db::client::{collections, MongoConnections};
use crate::error::{AppError, AppResult};
use crate::models::{
    AuthUser, BlacklistEntry, BlacklistTargetKind, BroadcastTargetKind, ChatSettings, KnownTarget,
    Playlist, PlaylistTrack, SongCache, SudoUser,
};

/// MongoDB error code for a duplicate key.
const DUPLICATE_KEY: i32 = 11000;
/// How long a cached read stays valid. Writes made through this repo clear their entry at once.
const READ_CACHE_TTL: Duration = Duration::from_secs(20);
const READ_CACHE_MAX: usize = 20_000;

/// Small time-limited cache for values every command reads (blacklist, roles, chat settings).
#[derive(Debug)]
struct TtlCache<K, V> {
    ttl: Duration,
    entries: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlCache<K, V> {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, key: &K) -> Option<V> {
        let map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(key)
            .filter(|(at, _)| at.elapsed() < self.ttl)
            .map(|(_, value)| value.clone())
    }

    fn put(&self, key: K, value: V) {
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() >= READ_CACHE_MAX && !map.contains_key(&key) {
            map.retain(|_, (at, _)| at.elapsed() < self.ttl);
            // Still full of fresh entries: drop one, not all, so lookups do not all miss at once.
            if map.len() >= READ_CACHE_MAX {
                if let Some(victim) = map.keys().next().cloned() {
                    map.remove(&victim);
                }
            }
        }
        map.insert(key, (Instant::now(), value));
    }

    fn remove(&self, key: &K) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }
}

/// Which yes/no question a cached flag answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FlagKey {
    Auth(i64, i64),
    Sudo(i64),
    Blacklist(BlacklistTargetKind, i64),
}

/// True when a MongoDB error is a duplicate-key error (checked by code, not by message text).
fn is_duplicate_key(err: &mongodb::error::Error) -> bool {
    match err.kind.as_ref() {
        ErrorKind::Command(cmd) => cmd.code == DUPLICATE_KEY,
        ErrorKind::Write(WriteFailure::WriteError(write)) => write.code == DUPLICATE_KEY,
        _ => false,
    }
}

async fn upsert_set_on_insert<T: Serialize + Send + Sync>(
    coll: &Collection<T>,
    filter: Document,
    doc_value: &T,
) -> AppResult<bool> {
    let doc_value = bson::to_document(doc_value)?;
    let res = coll
        .update_one(filter, doc! { "$setOnInsert": doc_value })
        .upsert(true)
        .await?;
    Ok(res.upserted_id.is_some())
}

async fn delete_matching<T: Send + Sync>(
    coll: &Collection<T>,
    filter: Document,
) -> AppResult<bool> {
    Ok(coll.delete_one(filter).await?.deleted_count > 0)
}

async fn exists_matching<T: Send + Sync + serde::de::DeserializeOwned>(
    coll: &Collection<T>,
    filter: Document,
) -> AppResult<bool> {
    Ok(coll.find_one(filter).await?.is_some())
}

#[derive(Clone, Debug)]
pub struct MongoRepo {
    conns: MongoConnections,
    flags: Arc<TtlCache<FlagKey, bool>>,
    settings: Arc<TtlCache<i64, ChatSettings>>,
}

impl MongoRepo {
    pub fn new(conns: MongoConnections) -> Self {
        Self {
            conns,
            flags: Arc::new(TtlCache::new(READ_CACHE_TTL)),
            settings: Arc::new(TtlCache::new(READ_CACHE_TTL)),
        }
    }

    /// Answer from the cache, or run `lookup` once and remember its answer.
    async fn cached_flag(
        &self,
        key: FlagKey,
        lookup: impl Future<Output = AppResult<bool>>,
    ) -> AppResult<bool> {
        if let Some(hit) = self.flags.get(&key) {
            return Ok(hit);
        }
        let value = lookup.await?;
        self.flags.put(key, value);
        Ok(value)
    }

    fn chats(&self) -> Collection<ChatSettings> {
        self.conns.main_db.collection(collections::CHATS)
    }

    fn auth_users(&self) -> Collection<AuthUser> {
        self.conns.main_db.collection(collections::AUTH_USERS)
    }

    fn sudo_users(&self) -> Collection<SudoUser> {
        self.conns.main_db.collection(collections::SUDO_USERS)
    }

    fn blacklist(&self) -> Collection<BlacklistEntry> {
        self.conns.main_db.collection(collections::BLACKLIST)
    }

    fn known_targets(&self) -> Collection<KnownTarget> {
        self.conns.main_db.collection(collections::KNOWN_TARGETS)
    }

    fn playlists(&self) -> Collection<Playlist> {
        self.conns.main_db.collection(collections::PLAYLISTS)
    }

    fn song_cache(&self) -> Collection<SongCache> {
        self.conns.song_db.collection(collections::SONG_CACHE)
    }
}

impl BotRepo for MongoRepo {
    fn get_chat_settings<'a>(
        &'a self,
        chat_id: i64,
        default_lang: &'a str,
    ) -> BoxFuture<'a, AppResult<ChatSettings>> {
        Box::pin(async move {
            if let Some(hit) = self.settings.get(&chat_id) {
                return Ok(hit);
            }
            let found = self.chats().find_one(doc! { "chat_id": chat_id }).await?;
            let settings = found.unwrap_or_else(|| ChatSettings {
                chat_id,
                language: default_lang.to_string(),
                autoplay: false,
            });
            self.settings.put(chat_id, settings.clone());
            Ok(settings)
        })
    }

    fn set_chat_language<'a>(
        &'a self,
        chat_id: i64,
        language: &'a str,
    ) -> BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            self.chats()
                .update_one(
                    doc! { "chat_id": chat_id },
                    doc! {
                        "$set": { "language": language },
                        "$setOnInsert": { "chat_id": chat_id, "autoplay": false }
                    },
                )
                .upsert(true)
                .await?;
            self.settings.remove(&chat_id);
            Ok(())
        })
    }

    fn set_autoplay<'a>(
        &'a self,
        chat_id: i64,
        enabled: bool,
        default_lang: &'a str,
    ) -> BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            self.chats()
                .update_one(
                    doc! { "chat_id": chat_id },
                    doc! {
                        "$set": { "autoplay": enabled },
                        "$setOnInsert": { "chat_id": chat_id, "language": default_lang }
                    },
                )
                .upsert(true)
                .await?;
            self.settings.remove(&chat_id);
            Ok(())
        })
    }

    fn is_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let coll = self.auth_users();
            let lookup = exists_matching(&coll, doc! { "chat_id": chat_id, "user_id": user_id });
            self.cached_flag(FlagKey::Auth(chat_id, user_id), lookup)
                .await
        })
    }

    fn add_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let added = upsert_set_on_insert(
                &self.auth_users(),
                doc! { "chat_id": chat_id, "user_id": user_id },
                &AuthUser { chat_id, user_id },
            )
            .await?;
            self.flags.remove(&FlagKey::Auth(chat_id, user_id));
            Ok(added)
        })
    }

    fn remove_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let removed = delete_matching(
                &self.auth_users(),
                doc! { "chat_id": chat_id, "user_id": user_id },
            )
            .await?;
            self.flags.remove(&FlagKey::Auth(chat_id, user_id));
            Ok(removed)
        })
    }

    fn list_auth_users(&self, chat_id: i64) -> BoxFuture<'_, AppResult<Vec<i64>>> {
        Box::pin(async move {
            let cursor = self.auth_users().find(doc! { "chat_id": chat_id }).await?;
            let docs: Vec<AuthUser> = cursor.try_collect().await?;
            Ok(docs.into_iter().map(|entry| entry.user_id).collect())
        })
    }

    fn is_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let coll = self.sudo_users();
            let lookup = exists_matching(&coll, doc! { "user_id": user_id });
            self.cached_flag(FlagKey::Sudo(user_id), lookup).await
        })
    }

    fn add_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let added = upsert_set_on_insert(
                &self.sudo_users(),
                doc! { "user_id": user_id },
                &SudoUser { user_id },
            )
            .await?;
            self.flags.remove(&FlagKey::Sudo(user_id));
            Ok(added)
        })
    }

    fn remove_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let removed = delete_matching(&self.sudo_users(), doc! { "user_id": user_id }).await?;
            self.flags.remove(&FlagKey::Sudo(user_id));
            Ok(removed)
        })
    }

    fn list_sudo_users(&self) -> BoxFuture<'_, AppResult<Vec<i64>>> {
        Box::pin(async move {
            let cursor = self.sudo_users().find(doc! {}).await?;
            let docs: Vec<SudoUser> = cursor.try_collect().await?;
            Ok(docs.into_iter().map(|entry| entry.user_id).collect())
        })
    }

    fn is_blacklisted(
        &self,
        kind: BlacklistTargetKind,
        target_id: i64,
    ) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let kind_val = bson::to_bson(&kind)?;
            let coll = self.blacklist();
            let lookup = exists_matching(&coll, doc! { "kind": kind_val, "target_id": target_id });
            self.cached_flag(FlagKey::Blacklist(kind, target_id), lookup)
                .await
        })
    }

    fn add_blacklist(
        &self,
        kind: BlacklistTargetKind,
        target_id: i64,
    ) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let kind_val = bson::to_bson(&kind)?;
            let added = upsert_set_on_insert(
                &self.blacklist(),
                doc! { "kind": kind_val, "target_id": target_id },
                &BlacklistEntry { target_id, kind },
            )
            .await?;
            self.flags.remove(&FlagKey::Blacklist(kind, target_id));
            Ok(added)
        })
    }

    fn remove_blacklist(
        &self,
        kind: BlacklistTargetKind,
        target_id: i64,
    ) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let kind_val = bson::to_bson(&kind)?;
            let removed = delete_matching(
                &self.blacklist(),
                doc! { "kind": kind_val, "target_id": target_id },
            )
            .await?;
            self.flags.remove(&FlagKey::Blacklist(kind, target_id));
            Ok(removed)
        })
    }

    fn get_playlist<'a>(
        &'a self,
        user_id: i64,
        name: &'a str,
    ) -> BoxFuture<'a, AppResult<Option<Playlist>>> {
        Box::pin(async move {
            Ok(self
                .playlists()
                .find_one(doc! { "user_id": user_id, "name": name })
                .await?)
        })
    }

    fn list_playlists(&self, user_id: i64) -> BoxFuture<'_, AppResult<Vec<Playlist>>> {
        Box::pin(async move {
            let cursor = self.playlists().find(doc! { "user_id": user_id }).await?;
            Ok(cursor.try_collect().await?)
        })
    }

    fn add_playlist_track<'a>(
        &'a self,
        user_id: i64,
        name: &'a str,
        track: PlaylistTrack,
        max_tracks: usize,
    ) -> BoxFuture<'a, AppResult<Playlist>> {
        Box::pin(async move {
            if max_tracks == 0 {
                return Err(AppError::LimitExceeded(format!(
                    "Playlist `{name}` is full (limit 0 tracks)."
                )));
            }
            let track_bson = bson::to_bson(&track)?;
            let cap_field = format!("tracks.{}", max_tracks - 1);
            let options = FindOneAndUpdateOptions::builder()
                .upsert(true)
                .return_document(ReturnDocument::After)
                .build();
            match self
                .playlists()
                .find_one_and_update(
                    doc! { "user_id": user_id, "name": name, &cap_field: { "$exists": false } },
                    doc! {
                        "$push": { "tracks": track_bson },
                        "$setOnInsert": { "user_id": user_id, "name": name }
                    },
                )
                .with_options(options)
                .await
            {
                Ok(Some(updated)) => Ok(updated),
                Ok(None) => Err(AppError::LimitExceeded(format!(
                    "Playlist `{name}` is full (limit {max_tracks} tracks)."
                ))),
                Err(err) if is_duplicate_key(&err) => Err(AppError::LimitExceeded(format!(
                    "Playlist `{name}` is full (limit {max_tracks} tracks)."
                ))),
                Err(err) => Err(err.into()),
            }
        })
    }

    fn delete_playlist<'a>(
        &'a self,
        user_id: i64,
        name: &'a str,
    ) -> BoxFuture<'a, AppResult<bool>> {
        Box::pin(async move {
            delete_matching(&self.playlists(), doc! { "user_id": user_id, "name": name }).await
        })
    }

    fn get_cached_song<'a>(
        &'a self,
        video_id: &'a str,
        is_video: bool,
    ) -> BoxFuture<'a, AppResult<Option<SongCache>>> {
        Box::pin(async move {
            Ok(self
                .song_cache()
                .find_one(doc! { "video_id": video_id, "is_video": is_video })
                .await?)
        })
    }

    fn upsert_cached_song(&self, entry: SongCache) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            let filter = doc! { "video_id": &entry.video_id, "is_video": entry.is_video };
            let doc_value = bson::to_document(&entry)?;
            self.song_cache()
                .update_one(filter, doc! { "$set": doc_value })
                .upsert(true)
                .await?;
            Ok(())
        })
    }

    fn record_known_target(
        &self,
        target_id: i64,
        kind: BroadcastTargetKind,
    ) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            upsert_set_on_insert(
                &self.known_targets(),
                doc! { "target_id": target_id },
                &KnownTarget { target_id, kind },
            )
            .await?;
            Ok(())
        })
    }

    fn list_known_targets(
        &self,
        kind: Option<BroadcastTargetKind>,
    ) -> BoxFuture<'_, AppResult<Vec<KnownTarget>>> {
        Box::pin(async move {
            let filter = match kind {
                Some(k) => doc! { "kind": bson::to_bson(&k)? },
                None => doc! {},
            };
            let cursor = self.known_targets().find(filter).await?;
            Ok(cursor.try_collect().await?)
        })
    }

    fn remove_known_target(&self, target_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            delete_matching(&self.known_targets(), doc! { "target_id": target_id }).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_returns_puts_and_forgets_removed_keys() {
        let cache = TtlCache::new(Duration::from_secs(60));
        assert_eq!(cache.get(&1), None::<bool>);
        cache.put(1, true);
        assert_eq!(cache.get(&1), Some(true));
        cache.put(1, false);
        assert_eq!(cache.get(&1), Some(false));
        cache.remove(&1);
        assert_eq!(cache.get(&1), None);
    }

    #[test]
    fn cache_entries_expire() {
        let cache = TtlCache::new(Duration::from_millis(20));
        cache.put(1, true);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(cache.get(&1), None);
    }

    #[test]
    fn full_cache_stays_bounded_and_keeps_the_newest_key() {
        let cache = TtlCache::new(Duration::from_secs(60));
        for key in 0..(READ_CACHE_MAX as i64 + 50) {
            cache.put(key, key);
        }
        let len = cache.entries.lock().unwrap().len();
        assert_eq!(len, READ_CACHE_MAX);
        assert_eq!(
            cache.get(&(READ_CACHE_MAX as i64 + 49)),
            Some(READ_CACHE_MAX as i64 + 49)
        );
    }

    #[test]
    fn overwriting_a_key_in_a_full_cache_evicts_nothing() {
        let cache = TtlCache::new(Duration::from_secs(60));
        for key in 0..READ_CACHE_MAX as i64 {
            cache.put(key, key);
        }
        cache.put(0, -1);
        assert_eq!(cache.entries.lock().unwrap().len(), READ_CACHE_MAX);
        assert_eq!(cache.get(&0), Some(-1));
    }

    #[test]
    fn duplicate_key_errors_are_detected_by_code() {
        let dup: mongodb::error::CommandError = serde_json::from_value(serde_json::json!({
            "code": 11000, "codeName": "DuplicateKey", "errmsg": "E11000 duplicate key"
        }))
        .unwrap();
        let other: mongodb::error::CommandError = serde_json::from_value(serde_json::json!({
            "code": 13, "codeName": "Unauthorized", "errmsg": "E11000 appears only in the text"
        }))
        .unwrap();
        assert!(is_duplicate_key(&ErrorKind::Command(dup).into()));
        assert!(!is_duplicate_key(&ErrorKind::Command(other).into()));
    }
}
