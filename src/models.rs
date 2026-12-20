// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use serde::{Deserialize, Serialize};

/// Per-chat configuration document stored in the `chats` collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSettings {
    pub chat_id: i64,
    pub language: String,
    /// Whether related-track autoplay is enabled when the queue empties.
    pub autoplay: bool,
}

/// Non-admin user authorised to run playback admin commands in a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthUser {
    pub chat_id: i64,
    pub user_id: i64,
}

/// User granted bot-wide sudo privileges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudoUser {
    pub user_id: i64,
}

/// Distinguishes blacklisted users from blacklisted chats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlacklistTargetKind {
    User,
    Chat,
}

/// Blacklisted user or chat document in the `blacklist` collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlacklistEntry {
    pub target_id: i64,
    pub kind: BlacklistTargetKind,
}

/// Single track stored inside a user's saved playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistTrack {
    pub video_id: String,
    pub title: String,
    pub duration_secs: u64,
    pub thumbnail_url: Option<String>,
    /// Canonical source URL preserved for non-YouTube tracks.
    #[serde(default)]
    pub webpage_url: Option<String>,
}

/// Saved user playlist document in the `playlists` collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub user_id: i64,
    pub name: String,
    /// Ordered tracks (capped at `playlist_limit`, default 20).
    pub tracks: Vec<PlaylistTrack>,
}

/// Cached song entry in the song cache database (`song_cache` collection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongCache {
    pub video_id: String,
    /// Whether the cached file includes video (`/vplay`) or audio only (`/play`).
    pub is_video: bool,
    /// Message ID in the private Telegram storage channel.
    pub storage_message_id: i32,
    pub file_id: String,
    pub title: String,
    pub duration_secs: u64,
}

/// Distinguishes user DMs from group chats for `/broadcast`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastTargetKind {
    User,
    Chat,
}

/// Known user or chat document in the `known_targets` collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownTarget {
    pub target_id: i64,
    pub kind: BroadcastTargetKind,
}
