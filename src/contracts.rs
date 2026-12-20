// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use tokio::sync::broadcast;

use crate::error::AppResult;
use crate::models::{
    BlacklistTargetKind, BroadcastTargetKind, ChatSettings, KnownTarget, Playlist, PlaylistTrack,
    SongCache,
};
use crate::ui::InlineBtn;

/// Heap-allocated future alias for object-safe async traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Repository boundary; all database queries live exclusively in the `db` module.
pub trait BotRepo: Send + Sync {
    fn get_chat_settings<'a>(
        &'a self,
        chat_id: i64,
        default_lang: &'a str,
    ) -> BoxFuture<'a, AppResult<ChatSettings>>;

    fn set_chat_language<'a>(
        &'a self,
        chat_id: i64,
        language: &'a str,
    ) -> BoxFuture<'a, AppResult<()>>;

    fn set_autoplay<'a>(
        &'a self,
        chat_id: i64,
        enabled: bool,
        default_lang: &'a str,
    ) -> BoxFuture<'a, AppResult<()>>;

    fn is_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>>;
    fn add_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>>;
    fn remove_auth_user(&self, chat_id: i64, user_id: i64) -> BoxFuture<'_, AppResult<bool>>;
    fn list_auth_users(&self, chat_id: i64) -> BoxFuture<'_, AppResult<Vec<i64>>>;

    fn is_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>>;
    fn add_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>>;
    fn remove_sudo_user(&self, user_id: i64) -> BoxFuture<'_, AppResult<bool>>;
    fn list_sudo_users(&self) -> BoxFuture<'_, AppResult<Vec<i64>>>;

    fn is_blacklisted(
        &self,
        kind: BlacklistTargetKind,
        target_id: i64,
    ) -> BoxFuture<'_, AppResult<bool>>;
    fn add_blacklist(
        &self,
        kind: BlacklistTargetKind,
        target_id: i64,
    ) -> BoxFuture<'_, AppResult<bool>>;
    fn remove_blacklist(
        &self,
        kind: BlacklistTargetKind,
        target_id: i64,
    ) -> BoxFuture<'_, AppResult<bool>>;

    fn get_playlist<'a>(
        &'a self,
        user_id: i64,
        name: &'a str,
    ) -> BoxFuture<'a, AppResult<Option<Playlist>>>;
    fn list_playlists(&self, user_id: i64) -> BoxFuture<'_, AppResult<Vec<Playlist>>>;
    fn add_playlist_track<'a>(
        &'a self,
        user_id: i64,
        name: &'a str,
        track: PlaylistTrack,
        max_tracks: usize,
    ) -> BoxFuture<'a, AppResult<Playlist>>;
    fn delete_playlist<'a>(&'a self, user_id: i64, name: &'a str)
        -> BoxFuture<'a, AppResult<bool>>;

    fn get_cached_song<'a>(
        &'a self,
        video_id: &'a str,
        is_video: bool,
    ) -> BoxFuture<'a, AppResult<Option<SongCache>>>;
    fn upsert_cached_song(&self, entry: SongCache) -> BoxFuture<'_, AppResult<()>>;

    fn record_known_target(
        &self,
        target_id: i64,
        kind: BroadcastTargetKind,
    ) -> BoxFuture<'_, AppResult<()>>;
    fn list_known_targets(
        &self,
        kind: Option<BroadcastTargetKind>,
    ) -> BoxFuture<'_, AppResult<Vec<KnownTarget>>>;
    fn remove_known_target(&self, target_id: i64) -> BoxFuture<'_, AppResult<bool>>;
}

/// Fully resolved media track placed in a chat queue or active playback session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub duration_secs: u64,
    pub thumbnail_url: Option<String>,
    pub webpage_url: Option<String>,
    pub local_path: PathBuf,
    pub requested_by_id: i64,
    pub requested_by_name: String,
    pub is_video: bool,
}

/// Metadata candidate returned by `yt-dlp` before downloading the media file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackCandidate {
    pub video_id: String,
    pub title: String,
    pub duration_secs: u64,
    pub thumbnail_url: Option<String>,
    pub webpage_url: String,
}

/// Read-only snapshot of a chat player for `/queue` and `/activevc`.
#[derive(Debug, Clone, Default)]
pub struct PlayerSnapshot {
    pub current: Option<Track>,
    pub paused: bool,
    pub position_secs: u64,
    pub loop_remaining: u32,
    pub queued: Vec<Track>,
}

/// Telegram storage channel interface used by the song cache pipeline.
pub trait StorageChannel: Send + Sync {
    /// Download a previously cached media message from `storage_id` into `dest`.
    fn download_cached_message<'a>(
        &'a self,
        storage_id: i64,
        message_id: i32,
        dest: &'a Path,
    ) -> BoxFuture<'a, AppResult<()>>;

    /// Upload a freshly downloaded media file to `storage_id`, returning `(message_id, file_id)`.
    fn upload_cached_file<'a>(
        &'a self,
        storage_id: i64,
        file_path: &'a Path,
        title: &'a str,
        duration_secs: u64,
        is_video: bool,
    ) -> BoxFuture<'a, AppResult<(i32, String)>>;
}

/// Events emitted by the call backend (e.g. WebRTC connection failure).
#[derive(Debug, Clone)]
pub enum CallEvent {
    /// Underlying connection transitioned to closed/failed/timeout (`state >= 2`).
    ConnectionClosed { chat_id: i64, state: i32 },
}

/// Safe voice call backend interface implemented by real `ntgcalls` FFI and `FakeCallBackend`.
pub trait CallBackend: Send + Sync {
    /// Join or update stream sources for `chat_id`.
    fn join_call(&self, chat_id: i64, has_video: bool) -> BoxFuture<'_, AppResult<()>>;

    /// Send one chunk of raw 48 kHz stereo 16-bit PCM audio to `chat_id`.
    fn send_audio(&self, chat_id: i64, pcm: &[u8]) -> AppResult<()>;

    /// Send one raw 720p YUV420p video frame to `chat_id`.
    fn send_video(&self, chat_id: i64, yuv: &[u8]) -> AppResult<()>;

    fn pause(&self, chat_id: i64) -> AppResult<bool>;

    fn resume(&self, chat_id: i64) -> AppResult<bool>;

    fn leave(&self, chat_id: i64) -> BoxFuture<'_, AppResult<()>>;

    /// Return non-bot participants in `chat_id`'s voice chat, or `None` if unavailable.
    fn participant_count(&self, chat_id: i64) -> BoxFuture<'_, Option<usize>>;

    /// Have the assistant user account leave `chat_id` after idle timeout (`auto_leave`).
    fn assistant_leave_chat(&self, chat_id: i64) -> BoxFuture<'_, AppResult<()>>;

    fn subscribe_events(&self) -> broadcast::Receiver<CallEvent>;

    fn version(&self) -> String;
}

/// Abstraction over Telegram message delivery so handlers and callbacks test without live MTProto.
pub trait ChatResponder: Send + Sync {
    fn send_message(
        &self,
        chat_id: i64,
        reply_to: Option<i32>,
        text: String,
        buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'_, AppResult<i32>>;

    /// Send a previously cached Telegram photo handle for `cache_key`; returns `Ok(false)` on miss.
    fn try_send_cached_photo<'a>(
        &'a self,
        _chat_id: i64,
        _reply_to: Option<i32>,
        _cache_key: &'a str,
        _caption: String,
        _buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'a, AppResult<bool>> {
        Box::pin(std::future::ready(Ok(false)))
    }

    /// Upload and send `image_path`, caching the Telegram photo handle under `cache_key` when `Some`.
    fn send_photo_cached(
        &self,
        chat_id: i64,
        reply_to: Option<i32>,
        cache_key: Option<String>,
        image_path: PathBuf,
        caption: String,
        buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'_, AppResult<()>>;

    fn edit_message(
        &self,
        chat_id: i64,
        message_id: i32,
        text: String,
        buttons: Vec<Vec<InlineBtn>>,
    ) -> BoxFuture<'_, AppResult<()>>;

    fn delete_message(&self, chat_id: i64, message_id: i32) -> BoxFuture<'_, AppResult<()>>;
}
