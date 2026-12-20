// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;

use tracing::debug;

use crate::bot::{render_queue_page, CallerContext, PermissionLevel};
use crate::contracts::{PlayerSnapshot, Track};
use crate::error::{AppError, AppResult};
use crate::media::cookies::COOKIES_FILE;
use crate::media::ytdlp;
use crate::player::{self, AdvanceOutcome};
use crate::state::AppState;

use super::{announce_now_playing, play_candidate_in_chat, require_caller, CommandArgs};

/// Handle `/pause`: pauses the active stream in this chat.
pub async fn handle_pause(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::AdminOrAuth).await?;
    set_chat_paused(cmd.state, cmd.caller.chat_id, true).await?;
    cmd.reply("paused", &[]).await
}

/// Handle `/resume`: resumes a paused stream in this chat.
pub async fn handle_resume(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::AdminOrAuth).await?;
    set_chat_paused(cmd.state, cmd.caller.chat_id, false).await?;
    cmd.reply("resumed", &[]).await
}

/// Handle `/skip`: skips the active track and plays the next queued item or ends the stream.
pub async fn handle_skip(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::AdminOrAuth).await?;
    match skip_in_chat(cmd.state, cmd.caller.chat_id, Some(cmd.message_id)).await? {
        AdvanceOutcome::Playing(_) => Ok(()),
        AdvanceOutcome::Ended | AdvanceOutcome::Stale => cmd.reply("stopped", &[]).await,
    }
}

/// Handle `/stop`: clears the queue, ends playback, and leaves the voice chat.
pub async fn handle_stop(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::AdminOrAuth).await?;
    stop_in_chat(cmd.state, cmd.caller.chat_id).await?;
    cmd.reply("stopped", &[]).await
}

/// Pause or resume the active player for `chat_id`.
pub(crate) async fn set_chat_paused(state: &AppState, chat_id: i64, paused: bool) -> AppResult<()> {
    let p = state.require_player(chat_id).await?;
    let deps = state.player_deps();
    if paused {
        player::pause(&p, &deps).await
    } else {
        player::resume(&p, &deps).await
    }
}

/// Skip the current track in `chat_id` and announce the next playing track if one starts.
pub(crate) async fn skip_in_chat(
    state: &AppState,
    chat_id: i64,
    reply_to: Option<i32>,
) -> AppResult<AdvanceOutcome> {
    let outcome = match state.existing_player(chat_id).await {
        Some(p) => player::skip(&p, &state.player_deps()).await?,
        None => AdvanceOutcome::Ended,
    };
    if let AdvanceOutcome::Playing(ref track) = outcome {
        announce_now_playing(state, chat_id, reply_to, track).await?;
    }
    Ok(outcome)
}

/// Stop playback, clear queue, and leave the call in `chat_id` if a player exists.
pub(crate) async fn stop_in_chat(state: &AppState, chat_id: i64) -> AppResult<()> {
    if let Some(p) = state.existing_player(chat_id).await {
        player::stop(&p, &state.player_deps()).await?;
    }
    Ok(())
}

/// Handle `/queue`: displays the current song and queued items with pagination buttons.
pub async fn handle_queue(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Everyone).await?;

    let page = cmd.args.trim().parse::<usize>().unwrap_or(1);
    let snapshot = match cmd.state.existing_player(cmd.caller.chat_id).await {
        Some(player) => player.lock().await.snapshot(),
        None => PlayerSnapshot::default(),
    };
    let settings = cmd.state.chat_settings(cmd.caller.chat_id).await?;
    let (text, buttons) = render_queue_page(&cmd.state.i18n, &settings.language, &snapshot, page);

    cmd.state
        .responder
        .send_message(cmd.caller.chat_id, Some(cmd.message_id), text, buttons)
        .await
        .map(|_| ())
}

/// Handle `/seek` and `/seekback`: jumps forward or backward by `N` seconds.
pub async fn handle_seek(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::AdminOrAuth).await?;

    let secs: u64 = cmd.args.trim().parse().map_err(|_| {
        AppError::Media("Usage: /seek <seconds> or /seekback <seconds>".to_string())
    })?;
    let forward = cmd.name != "seekback";
    let p = cmd.state.require_player(cmd.caller.chat_id).await?;
    let new_pos = player::seek(&p, &cmd.state.player_deps(), secs, forward).await?;

    let dir = if forward { "forward" } else { "backward" };
    let secs_s = secs.to_string();
    let pos_s = new_pos.to_string();
    cmd.reply(
        "seeked",
        &[
            ("direction", dir),
            ("seconds", &secs_s),
            ("position", &pos_s),
        ],
    )
    .await
}

/// Handle `/loop <count|off>`: repeats the current song `count` times or turns looping off.
pub async fn handle_loop(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::AdminOrAuth).await?;

    let arg = cmd.args.trim().to_ascii_lowercase();
    let count: u32 = if arg.is_empty() || arg == "off" || arg == "0" {
        0
    } else {
        arg.parse()
            .map_err(|_| AppError::Media("Usage: /loop <count|off>".to_string()))?
    };

    let player = cmd.state.require_player(cmd.caller.chat_id).await?;
    player.lock().await.set_loop(count)?;

    if count == 0 {
        cmd.reply("loop_off", &[]).await
    } else {
        let count_s = count.to_string();
        cmd.reply("loop_set", &[("count", &count_s)]).await
    }
}

/// Handle `/autoplay [on|off]`: toggles or displays related-track autoplay for this chat.
pub async fn handle_autoplay(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::AdminOrAuth).await?;

    let arg = cmd.args.trim().to_ascii_lowercase();
    let current = cmd.state.chat_settings(cmd.caller.chat_id).await?;

    let next = match arg.as_str() {
        "" => !current.autoplay,
        "on" | "enable" | "true" | "1" => true,
        "off" | "disable" | "false" | "0" => false,
        _ => return Err(AppError::Media("Usage: /autoplay [on|off]".to_string())),
    };

    cmd.state
        .repo
        .set_autoplay(cmd.caller.chat_id, next, &cmd.state.config.default_lang)
        .await?;
    let state_str = if next { "on" } else { "off" };
    cmd.reply("autoplay_status", &[("state", state_str)]).await
}

/// Queue a related track automatically when the queue finishes and chat `autoplay` is enabled.
pub async fn maybe_autoplay_next(state: &AppState, chat_id: i64, last_track: &Track) -> bool {
    let Ok(settings) = state.chat_settings(chat_id).await else {
        return false;
    };
    if !settings.autoplay {
        return false;
    }

    let query = format!("{} mix", last_track.title);
    let Ok(permit) = state.acquire_ytdlp_permit().await else {
        return false;
    };
    let Ok(candidates) =
        ytdlp::search_tracks(&state.ytdlp_bin, &query, 3, Path::new(COOKIES_FILE)).await
    else {
        return false;
    };
    drop(permit);

    let Some(next_candidate) = candidates.into_iter().find(|c| {
        c.video_id != last_track.video_id && c.duration_secs <= state.config.duration_limit_secs
    }) else {
        return false;
    };

    let caller = CallerContext {
        chat_id,
        user_id: last_track.requested_by_id,
        user_name: "Autoplay".to_string(),
        is_chat_admin: true,
        is_group: true,
    };

    if let Err(err) =
        play_candidate_in_chat(state, &caller, None, next_candidate, last_track.is_video).await
    {
        debug!(chat_id, error = %err, "Autoplay enqueue failed");
        return false;
    }
    true
}
