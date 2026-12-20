// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use crate::bot::client::TelegramClients;
use crate::config::Config;
use crate::contracts::BotRepo;
use crate::error::{AppError, AppResult};
use crate::models::BlacklistTargetKind;

/// Permission tier required by a bot command or callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionLevel {
    /// Any non-blacklisted user.
    Everyone,
    /// Owner, sudo user, Telegram chat admin, or chat-authorised user.
    AdminOrAuth,
    /// Owner or Telegram chat admin.
    ChatAdmin,
    /// Bot owner or sudo user.
    Sudo,
    /// Bot owner only.
    Owner,
}

/// Caller identity and chat metadata used by [`check_permission`].
#[derive(Debug, Clone)]
pub struct CallerContext {
    pub chat_id: i64,
    pub user_id: i64,
    pub user_name: String,
    pub is_chat_admin: bool,
    pub is_group: bool,
}

/// Verify blacklist status and required role in one shared gate for all commands and callbacks.
pub async fn check_permission(
    cfg: &Config,
    repo: &dyn BotRepo,
    caller: &CallerContext,
    required: PermissionLevel,
) -> AppResult<()> {
    check_permission_with(cfg, repo, None, caller, required).await
}

/// Verify blacklist status and required role, querying Telegram admin rights lazily if `clients` is supplied.
pub async fn check_permission_with(
    cfg: &Config,
    repo: &dyn BotRepo,
    clients: Option<&TelegramClients>,
    caller: &CallerContext,
    required: PermissionLevel,
) -> AppResult<()> {
    let is_owner = caller.user_id == cfg.owner_id;
    if !is_owner && is_blacklisted_caller(repo, caller).await? {
        return Err(AppError::Blacklisted);
    }
    if has_required_role(repo, clients, caller, required, is_owner).await? {
        Ok(())
    } else {
        Err(AppError::PermissionDenied)
    }
}

async fn is_blacklisted_caller(repo: &dyn BotRepo, caller: &CallerContext) -> AppResult<bool> {
    if !caller.is_group {
        return repo
            .is_blacklisted(BlacklistTargetKind::User, caller.user_id)
            .await;
    }
    let (user_bl, chat_bl) = tokio::try_join!(
        repo.is_blacklisted(BlacklistTargetKind::User, caller.user_id),
        repo.is_blacklisted(BlacklistTargetKind::Chat, caller.chat_id),
    )?;
    Ok(user_bl || chat_bl)
}

async fn is_group_admin(clients: Option<&TelegramClients>, caller: &CallerContext) -> bool {
    match (caller.is_group, clients) {
        (true, Some(c)) => c.is_chat_admin(caller.chat_id, caller.user_id).await,
        _ => false,
    }
}

async fn has_required_role(
    repo: &dyn BotRepo,
    clients: Option<&TelegramClients>,
    caller: &CallerContext,
    required: PermissionLevel,
    is_owner: bool,
) -> AppResult<bool> {
    Ok(match required {
        PermissionLevel::Everyone => true,
        PermissionLevel::Owner => is_owner,
        PermissionLevel::Sudo => is_owner || repo.is_sudo_user(caller.user_id).await?,
        PermissionLevel::ChatAdmin => {
            is_owner || caller.is_chat_admin || is_group_admin(clients, caller).await
        }
        PermissionLevel::AdminOrAuth => {
            is_owner
                || caller.is_chat_admin
                || repo.is_sudo_user(caller.user_id).await?
                || repo.is_auth_user(caller.chat_id, caller.user_id).await?
                || is_group_admin(clients, caller).await
        }
    })
}

/// Resolve peer references into a [`CallerContext`]; chat admin status is resolved lazily on demand.
pub async fn build_caller_context(
    clients: &TelegramClients,
    peer_ref: Option<grammers_session::types::PeerRef>,
    sender_ref: Option<grammers_session::types::PeerRef>,
    peer_id: grammers_session::types::PeerId,
    sender_id: grammers_session::types::PeerId,
    user_name: String,
) -> Option<CallerContext> {
    if let Some(p) = peer_ref {
        clients.remember_peer(p).await;
    }
    if let Some(s) = sender_ref {
        clients.remember_peer(s).await;
    }
    let chat_id = peer_id.bot_api_dialog_id()?;
    let user_id = sender_id.bot_api_dialog_id()?;
    let is_group = !matches!(peer_id.kind(), grammers_session::types::PeerKind::User);
    Some(CallerContext {
        chat_id,
        user_id,
        user_name,
        is_chat_admin: false,
        is_group,
    })
}
