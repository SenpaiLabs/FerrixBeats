// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSettings {
    pub chat_id: i64,
    pub language: String,
    /// Enables related-track autoplay when the queue empties.
    pub autoplay: bool,
}

/// Non-admin authorised to run playback admin commands in a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthUser {
    pub chat_id: i64,
    pub user_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudoUser {
    pub user_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlacklistTargetKind {
    User,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlacklistEntry {
    pub target_id: i64,
    pub kind: BlacklistTargetKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistTrack {
    pub video_id: String,
    pub title: String,
    pub duration_secs: u64,
    pub thumbnail_url: Option<String>,
    /// Canonical source URL for non-YouTube tracks.
    #[serde(default)]
    pub webpage_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub user_id: i64,
    pub name: String,
    /// Ordered tracks (capped at `playlist_limit`).
    pub tracks: Vec<PlaylistTrack>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongCache {
    pub video_id: String,
    /// `true` for `/vplay`, `false` for `/play`.
    pub is_video: bool,
    /// Message ID in the `STORAGE_ID` channel.
    pub storage_message_id: i32,
    pub file_id: String,
    pub title: String,
    pub duration_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastTargetKind {
    User,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownTarget {
    pub target_id: i64,
    pub kind: BroadcastTargetKind,
}
