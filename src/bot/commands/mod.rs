// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

pub mod admin;
pub mod controls;
pub mod info;
pub mod play;
pub mod playlist;

use std::time::Instant;

use crate::bot::client::TelegramClients;
use crate::bot::replied_media::RepliedMedia;
use crate::bot::{
    check_permission_with, send_localized_reply, send_localized_with_lang, CallerContext,
    PermissionLevel,
};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::ui::InlineBtn;

pub use play::{
    announce_now_playing, enqueue_track_and_announce, play_candidate_in_chat, probe_and_play,
};

/// Parsed command context passed to every command module.
pub struct CommandArgs<'a> {
    pub state: &'a AppState,
    pub clients: Option<&'a TelegramClients>,
    pub caller: CallerContext,
    pub message_id: i32,
    pub name: &'a str,
    pub args: &'a str,
    pub replied_media: Option<RepliedMedia>,
    pub received_at: Instant,
}

impl CommandArgs<'_> {
    pub async fn reply(&self, key: &str, vars: &[(&str, &str)]) -> AppResult<()> {
        self.reply_buttons(key, vars, Vec::new()).await
    }

    pub async fn reply_buttons(
        &self,
        key: &str,
        vars: &[(&str, &str)],
        buttons: Vec<Vec<InlineBtn>>,
    ) -> AppResult<()> {
        send_localized_reply(
            self.state.responder.as_ref(),
            &self.state.i18n,
            self.state.repo.as_ref(),
            &self.state.config.default_lang,
            self.caller.chat_id,
            Some(self.message_id),
            key,
            vars,
            buttons,
        )
        .await
    }

    pub async fn reply_with_lang_buttons(
        &self,
        lang: &str,
        key: &str,
        vars: &[(&str, &str)],
        buttons: Vec<Vec<InlineBtn>>,
    ) -> AppResult<()> {
        send_localized_with_lang(
            self.state.responder.as_ref(),
            &self.state.i18n,
            lang,
            self.caller.chat_id,
            Some(self.message_id),
            key,
            vars,
            buttons,
        )
        .await
    }
}

pub fn parse_numeric_user_id(raw: &str) -> AppResult<i64> {
    raw.trim()
        .parse()
        .map_err(|_| AppError::Media("Provide a numeric Telegram user ID.".to_string()))
}

pub(super) fn join_or_none<T: ToString>(items: impl IntoIterator<Item = T>) -> String {
    let joined: Vec<String> = items.into_iter().map(|i| i.to_string()).collect();
    if joined.is_empty() {
        "(none)".to_string()
    } else {
        joined.join("\n")
    }
}

pub async fn require_caller(cmd: &CommandArgs<'_>, level: PermissionLevel) -> AppResult<()> {
    check_permission_with(
        &cmd.state.config,
        cmd.state.repo.as_ref(),
        cmd.clients,
        &cmd.caller,
        level,
    )
    .await
}

pub(super) async fn reply_user_id_change(
    cmd: &CommandArgs<'_>,
    user_id: i64,
    key: &str,
) -> AppResult<()> {
    let uid_s = user_id.to_string();
    cmd.reply(key, &[("user_id", &uid_s)]).await
}

/// Route a parsed slash command to its handler.
pub async fn execute(cmd: CommandArgs<'_>) -> AppResult<()> {
    match cmd.name {
        "ping" => info::handle_ping(cmd).await,
        "start" | "help" => info::handle_start(cmd).await,
        "language" => info::handle_language(cmd).await,
        "status" => info::handle_status(cmd).await,
        "play" | "vplay" => play::handle(cmd).await,
        "queue" => controls::handle_queue(cmd).await,
        "pause" => controls::handle_pause(cmd).await,
        "resume" => controls::handle_resume(cmd).await,
        "skip" => controls::handle_skip(cmd).await,
        "seek" | "seekback" => controls::handle_seek(cmd).await,
        "stop" => controls::handle_stop(cmd).await,
        "loop" => controls::handle_loop(cmd).await,
        "autoplay" => controls::handle_autoplay(cmd).await,
        "playlist" => playlist::handle(cmd).await,
        "auth" | "unauth" | "authusers" => admin::handle_auth(cmd).await,
        "blacklist" | "unblacklist" => admin::handle_blacklist(cmd).await,
        "activevc" => admin::handle_active_calls(cmd).await,
        "addsudo" | "delsudo" | "sudolist" => admin::handle_sudo(cmd).await,
        "broadcast" => admin::handle_broadcast(cmd).await,
        "restart" => admin::handle_restart(cmd).await,
        "eval" => admin::handle_eval(cmd).await,
        _ => Ok(()),
    }
}
