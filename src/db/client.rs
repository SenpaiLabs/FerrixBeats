// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use mongodb::bson::doc;
use mongodb::options::{ClientOptions, IndexOptions};
use mongodb::{Client, Database, IndexModel};
use tracing::info;

use crate::error::AppResult;
use crate::models::{
    AuthUser, BlacklistEntry, ChatSettings, KnownTarget, Playlist, SongCache, SudoUser,
};

/// Collection names used in the main database and song cache database.
pub mod collections {
    pub const CHATS: &str = "chats";
    pub const AUTH_USERS: &str = "auth_users";
    pub const SUDO_USERS: &str = "sudo_users";
    pub const BLACKLIST: &str = "blacklist";
    pub const PLAYLISTS: &str = "playlists";
    pub const KNOWN_TARGETS: &str = "known_targets";
    pub const SONG_CACHE: &str = "song_cache";
}

/// Active connections to the primary MongoDB database and song cache database.
#[derive(Clone, Debug)]
pub struct MongoConnections {
    /// Main database holding chat settings, permissions, playlists, blacklist, and broadcast targets.
    pub main_db: Database,
    /// Dedicated database holding the cached song metadata index.
    pub song_db: Database,
}

/// Named index definition used to create and verify MongoDB indexes.
#[derive(Debug, Clone)]
pub struct IndexSpec {
    pub collection: &'static str,
    pub keys: mongodb::bson::Document,
    pub unique: bool,
}

impl MongoConnections {
    /// Connect to both MongoDB clusters/databases, ping them, and ensure indexes exist.
    pub async fn connect(mongo_url: &str, song_mongo_url: &str) -> AppResult<Self> {
        let main_db = connect_database(mongo_url, "ferrix_beats").await?;
        let song_db = connect_database(song_mongo_url, "ferrix_beats_songs").await?;

        let conns = Self { main_db, song_db };
        conns.ensure_indexes().await?;
        info!("Connected to MongoDB main and song cache databases and verified indexes");
        Ok(conns)
    }

    async fn ensure_indexes(&self) -> AppResult<()> {
        for spec in main_index_specs() {
            create_collection_index(&self.main_db, spec).await?;
        }
        for spec in song_index_specs() {
            create_collection_index(&self.song_db, spec).await?;
        }
        Ok(())
    }
}

async fn connect_database(uri: &str, fallback_db: &str) -> AppResult<Database> {
    let mut opts = ClientOptions::parse(uri).await?;
    opts.app_name = Some("ferrix-beats".to_string());
    let db_name = opts
        .default_database
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback_db.to_string());
    let client = Client::with_options(opts)?;
    let db = client.database(&db_name);
    db.run_command(doc! { "ping": 1 }).await?;
    Ok(db)
}

async fn create_collection_index(db: &Database, spec: IndexSpec) -> AppResult<()> {
    let options = IndexOptions::builder().unique(spec.unique).build();
    let model = IndexModel::builder()
        .keys(spec.keys)
        .options(options)
        .build();
    macro_rules! ensure_idx {
        ($($name:path => $ty:ty),+ $(,)?) => {
            match spec.collection {
                $($name => { db.collection::<$ty>(spec.collection).create_index(model).await?; })+
                _ => {}
            }
        };
    }
    ensure_idx!(
        collections::CHATS => ChatSettings,
        collections::AUTH_USERS => AuthUser,
        collections::SUDO_USERS => SudoUser,
        collections::BLACKLIST => BlacklistEntry,
        collections::PLAYLISTS => Playlist,
        collections::KNOWN_TARGETS => KnownTarget,
        collections::SONG_CACHE => SongCache,
    );
    Ok(())
}

/// Return index specifications for the main database.
pub fn main_index_specs() -> Vec<IndexSpec> {
    vec![
        IndexSpec {
            collection: collections::CHATS,
            keys: doc! { "chat_id": 1 },
            unique: true,
        },
        IndexSpec {
            collection: collections::AUTH_USERS,
            keys: doc! { "chat_id": 1, "user_id": 1 },
            unique: true,
        },
        IndexSpec {
            collection: collections::SUDO_USERS,
            keys: doc! { "user_id": 1 },
            unique: true,
        },
        IndexSpec {
            collection: collections::BLACKLIST,
            keys: doc! { "kind": 1, "target_id": 1 },
            unique: true,
        },
        IndexSpec {
            collection: collections::BLACKLIST,
            keys: doc! { "target_id": 1 },
            unique: false,
        },
        IndexSpec {
            collection: collections::PLAYLISTS,
            keys: doc! { "user_id": 1, "name": 1 },
            unique: true,
        },
        IndexSpec {
            collection: collections::KNOWN_TARGETS,
            keys: doc! { "target_id": 1 },
            unique: true,
        },
        IndexSpec {
            collection: collections::KNOWN_TARGETS,
            keys: doc! { "kind": 1 },
            unique: false,
        },
    ]
}

/// Return index specifications for the song cache database.
pub fn song_index_specs() -> Vec<IndexSpec> {
    vec![IndexSpec {
        collection: collections::SONG_CACHE,
        keys: doc! { "video_id": 1, "is_video": 1 },
        unique: true,
    }]
}
