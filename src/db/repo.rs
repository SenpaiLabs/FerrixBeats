// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use futures_util::TryStreamExt;
use mongodb::bson::{self, doc, Document};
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

/// MongoDB-backed implementation of [`BotRepo`].
#[derive(Clone, Debug)]
pub struct MongoRepo {
    conns: MongoConnections,
}

impl MongoRepo {
    /// Wrap established main and song cache MongoDB connections.
    pub fn new(conns: MongoConnections) -> Self {
        Self { conns }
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
            let found = self.chats().find_one(doc! { "chat_id": chat_id }).await?;
            Ok(found.unwrap_or_else(|| ChatSettings {
                chat_id,
                language: default_lang.to_string(),
                autoplay: false,
            }))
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
            Ok(())
        })
    }

    fn is_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            exists_matching(
                &self.auth_users(),
                doc! { "chat_id": chat_id, "user_id": user_id },
            )
            .await
        })
    }

    fn add_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            upsert_set_on_insert(
                &self.auth_users(),
                doc! { "chat_id": chat_id, "user_id": user_id },
                &AuthUser { chat_id, user_id },
            )
            .await
        })
    }

    fn remove_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            delete_matching(
                &self.auth_users(),
                doc! { "chat_id": chat_id, "user_id": user_id },
            )
            .await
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
        Box::pin(
            async move { exists_matching(&self.sudo_users(), doc! { "user_id": user_id }).await },
        )
    }

    fn add_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            upsert_set_on_insert(
                &self.sudo_users(),
                doc! { "user_id": user_id },
                &SudoUser { user_id },
            )
            .await
        })
    }

    fn remove_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(
            async move { delete_matching(&self.sudo_users(), doc! { "user_id": user_id }).await },
        )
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
            exists_matching(
                &self.blacklist(),
                doc! { "kind": kind_val, "target_id": target_id },
            )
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
            upsert_set_on_insert(
                &self.blacklist(),
                doc! { "kind": kind_val, "target_id": target_id },
                &BlacklistEntry { target_id, kind },
            )
            .await
        })
    }

    fn remove_blacklist(
        &self,
        kind: BlacklistTargetKind,
        target_id: i64,
    ) -> BoxFuture<'_, AppResult<bool>> {
        Box::pin(async move {
            let kind_val = bson::to_bson(&kind)?;
            delete_matching(
                &self.blacklist(),
                doc! { "kind": kind_val, "target_id": target_id },
            )
            .await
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
                Err(err) if err.to_string().contains("E11000") => Err(AppError::LimitExceeded(
                    format!("Playlist `{name}` is full (limit {max_tracks} tracks)."),
                )),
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
