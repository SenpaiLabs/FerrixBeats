// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::time::sleep;
use tracing::warn;

use crate::bot::PermissionLevel;
use crate::error::{AppError, AppResult};
use crate::media::cookies::{refresh_cookies, COOKIES_FILE};
use crate::models::{BlacklistTargetKind, BroadcastTargetKind};

use super::{
    join_or_none, parse_numeric_user_id, reply_user_id_change, require_caller, CommandArgs,
};

/// Shared list/add/remove handler for chat-scoped `auth` and global `sudo` commands.
async fn handle_user_list_cmd(
    cmd: CommandArgs<'_>,
    level: PermissionLevel,
    list_cmd: &str,
    add_cmd: &str,
    remove_cmd: &str,
    keys: (&str, &str, &str),
    chat_scoped: bool,
) -> AppResult<()> {
    require_caller(&cmd, level).await?;
    let chat_id = cmd.caller.chat_id;
    if cmd.name == list_cmd {
        let users = if chat_scoped {
            cmd.state.repo.list_auth_users(chat_id).await?
        } else {
            cmd.state.repo.list_sudo_users().await?
        };
        let items = join_or_none(&users);
        return cmd.reply(keys.0, &[("items", &items)]).await;
    }
    if cmd.name == add_cmd || cmd.name == remove_cmd {
        let user_id = parse_numeric_user_id(cmd.args)?;
        let key = match (chat_scoped, cmd.name == add_cmd) {
            (true, true) => {
                cmd.state.repo.add_auth_user(chat_id, user_id).await?;
                keys.1
            }
            (true, false) => {
                cmd.state.repo.remove_auth_user(chat_id, user_id).await?;
                keys.2
            }
            (false, true) => {
                cmd.state.repo.add_sudo_user(user_id).await?;
                keys.1
            }
            (false, false) => {
                cmd.state.repo.remove_sudo_user(user_id).await?;
                keys.2
            }
        };
        return reply_user_id_change(&cmd, user_id, key).await;
    }
    Ok(())
}

/// Handle `/auth`, `/unauth`, and `/authusers`: manages non-admin authorised users per chat.
pub async fn handle_auth(cmd: CommandArgs<'_>) -> AppResult<()> {
    handle_user_list_cmd(
        cmd,
        PermissionLevel::ChatAdmin,
        "authusers",
        "auth",
        "unauth",
        ("auth_list", "auth_added", "auth_removed"),
        true,
    )
    .await
}

/// Handle `/addsudo`, `/delsudo`, and `/sudolist` (owner only).
pub async fn handle_sudo(cmd: CommandArgs<'_>) -> AppResult<()> {
    handle_user_list_cmd(
        cmd,
        PermissionLevel::Owner,
        "sudolist",
        "addsudo",
        "delsudo",
        ("sudo_list", "sudo_added", "sudo_removed"),
        false,
    )
    .await
}

/// Handle `/blacklist` and `/unblacklist`: blocks or unblocks a user ID or chat ID.
pub async fn handle_blacklist(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Sudo).await?;

    let (kind, target_id) = parse_blacklist_target(cmd.args)?;
    let key = if cmd.name == "blacklist" {
        cmd.state.repo.add_blacklist(kind, target_id).await?;
        "blacklist_added"
    } else {
        cmd.state.repo.remove_blacklist(kind, target_id).await?;
        "blacklist_removed"
    };

    let kind_s = match kind {
        BlacklistTargetKind::User => "user",
        BlacklistTargetKind::Chat => "chat",
    };
    let id_s = target_id.to_string();
    cmd.reply(key, &[("kind", kind_s), ("target_id", &id_s)])
        .await
}

fn parse_blacklist_target(args: &str) -> AppResult<(BlacklistTargetKind, i64)> {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let (explicit_kind, id_str) = match tokens.as_slice() {
        [id_str] => (None, *id_str),
        [kind_str, id_str] => {
            let kind = match kind_str.to_ascii_lowercase().as_str() {
                "user" | "u" => BlacklistTargetKind::User,
                "chat" | "group" | "c" => BlacklistTargetKind::Chat,
                _ => {
                    return Err(AppError::Media(
                        "Usage: /blacklist [user|chat] <id>".to_string(),
                    ))
                }
            };
            (Some(kind), *id_str)
        }
        _ => {
            return Err(AppError::Media(
                "Usage: /blacklist [user|chat] <id>".to_string(),
            ))
        }
    };
    let id = parse_numeric_user_id(id_str)?;
    let kind = explicit_kind.unwrap_or(if id < 0 {
        BlacklistTargetKind::Chat
    } else {
        BlacklistTargetKind::User
    });
    Ok((kind, id))
}

/// Handle `/activevc`: lists every chat currently streaming from in-memory player state.
pub async fn handle_active_calls(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Sudo).await?;

    let active = cmd.state.active_playing_chats().await;
    let count_s = active.len().to_string();
    let items = join_or_none(
        active
            .iter()
            .map(|(chat_id, title)| format!("- {chat_id}: {title}")),
    );

    cmd.reply("active_vc_list", &[("count", &count_s), ("items", &items)])
        .await
}

const BROADCAST_DELAY: Duration = Duration::from_millis(50);

enum BroadcastMode {
    Both,
    GroupsOnly,
    UsersOnly,
}

enum DeliveryOutcome {
    Sent,
    Failed,
    RemovedDead,
}

fn parse_broadcast_args(args: &str) -> AppResult<(BroadcastMode, &str)> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Err(AppError::Media(
            "Usage: /broadcast [both|groups|users] <message>".to_string(),
        ));
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let rest = parts.next().map_or("", str::trim);
    match first.to_ascii_lowercase().as_str() {
        "both" if !rest.is_empty() => Ok((BroadcastMode::Both, rest)),
        "groups" | "group" if !rest.is_empty() => Ok((BroadcastMode::GroupsOnly, rest)),
        "users" | "user" if !rest.is_empty() => Ok((BroadcastMode::UsersOnly, rest)),
        _ => Ok((BroadcastMode::Both, trimmed)),
    }
}

/// Handle `/broadcast` (owner and sudo): throttled delivery with typed RPC flood-wait backoff and dead-chat cleanup.
pub async fn handle_broadcast(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Sudo).await?;

    let (mode, body) = parse_broadcast_args(cmd.args)?;
    let filter = match mode {
        BroadcastMode::Both => None,
        BroadcastMode::GroupsOnly => Some(BroadcastTargetKind::Chat),
        BroadcastMode::UsersOnly => Some(BroadcastTargetKind::User),
    };

    let targets = cmd.state.repo.list_known_targets(filter).await?;
    let (mut sent, mut failed, mut removed) = (0usize, 0usize, 0usize);
    for target in targets {
        match deliver_to_target(&cmd, target.target_id, body).await {
            DeliveryOutcome::Sent => sent += 1,
            DeliveryOutcome::Failed => failed += 1,
            DeliveryOutcome::RemovedDead => {
                failed += 1;
                removed += 1;
            }
        }
        sleep(BROADCAST_DELAY).await;
    }

    let (sent_s, failed_s, removed_s) = (sent.to_string(), failed.to_string(), removed.to_string());
    cmd.reply(
        "broadcast_done",
        &[
            ("sent", &sent_s),
            ("failed", &failed_s),
            ("removed", &removed_s),
        ],
    )
    .await
}

async fn deliver_to_target(cmd: &CommandArgs<'_>, target_id: i64, body: &str) -> DeliveryOutcome {
    let err = match send_once(cmd, target_id, body).await {
        Ok(()) => return DeliveryOutcome::Sent,
        Err(err) => err,
    };

    if let Some(wait_secs) = err.flood_wait_secs().map(|s| u64::from(s).min(300)) {
        sleep(Duration::from_secs(wait_secs)).await;
        return if send_once(cmd, target_id, body).await.is_ok() {
            DeliveryOutcome::Sent
        } else {
            DeliveryOutcome::Failed
        };
    }

    if is_dead_target(&err)
        && cmd
            .state
            .repo
            .remove_known_target(target_id)
            .await
            .unwrap_or(false)
    {
        return DeliveryOutcome::RemovedDead;
    }
    DeliveryOutcome::Failed
}

async fn send_once(cmd: &CommandArgs<'_>, target_id: i64, body: &str) -> AppResult<()> {
    cmd.state
        .responder
        .send_message(target_id, None, body.to_string(), Vec::new())
        .await
        .map(|_| ())
}

fn is_dead_target(err: &AppError) -> bool {
    let AppError::TelegramRpc(rpc) = err else {
        return false;
    };
    [
        "USER_IS_BLOCKED",
        "PEER_ID_INVALID",
        "CHANNEL_PRIVATE",
        "CHAT_WRITE_FORBIDDEN",
        "INPUT_USER_DEACTIVATED",
        "CHAT_ID_INVALID",
    ]
    .into_iter()
    .any(|code| rpc.is(code))
}

/// Handle `/eval` (owner only, disabled unless `config.enable_eval` is explicitly `true`).
pub async fn handle_eval(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Owner).await?;

    if !cmd.state.config.enable_eval {
        return cmd.reply("eval_disabled", &[]).await;
    }

    // Read-only runtime inspector without shell execution so command injection is impossible.
    let expr = cmd.args.trim().to_ascii_lowercase();
    let output = match expr.as_str() {
        "players" => {
            let active = cmd.state.active_playing_chats().await;
            format!("active_players={} {:?}", active.len(), active)
        }
        "call" | "version" => format!("ntgcalls={}", cmd.state.call_backend.version()),
        "uptime" => format!("uptime={}", cmd.state.uptime_string()),
        "config" => format!("{:?}", cmd.state.config),
        _ => "Available eval probes: players, call, uptime, config".to_string(),
    };

    cmd.state
        .responder
        .send_message(cmd.caller.chat_id, Some(cmd.message_id), output, Vec::new())
        .await
        .map(|_| ())
}

/// Handle `/restart` (owner and sudo): stops all active streams, refreshes cookies, then initiates clean restart.
pub async fn handle_restart(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Sudo).await?;

    cmd.reply("restarting", &[]).await?;

    if let Err(err) = refresh_cookies(
        cmd.state.config.cookie_url.as_ref(),
        &cmd.state.http,
        Path::new(COOKIES_FILE),
    )
    .await
    {
        warn!(error = %err, "Failed to refresh cookies during restart");
    }

    cmd.state.restart_requested.store(true, Ordering::Release);
    cmd.state.shutdown.cancel();
    Ok(())
}
