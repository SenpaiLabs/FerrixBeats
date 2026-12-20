// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::sync::Arc;

use grammers_client::Client;
use grammers_session::types::{PeerKind, PeerRef};
use grammers_tl_types as tl;
use tokio::sync::{broadcast, Mutex, OwnedMutexGuard, RwLock};
use tracing::{debug, warn};

use crate::bot::client::resolve_peer_with;
use crate::contracts::{BoxFuture, CallBackend, CallEvent};
use crate::error::{AppError, AppResult};
use crate::ffi::auto_join::{
    ensure_peer_via_dialogs_fallback, extract_connection_params, fetch_call_with_fallback,
    is_assistant_joinable_error, is_invite_permission_error, is_peer_resolution_error,
    join_assistant_to_chat, select_assistant_index, NegativeScanCache, MAX_ASSISTANT_PEERS,
};
use crate::ffi::ntgcalls::NtgCall;
use crate::media::files::bounded_insert;

struct ActiveCall {
    input_call: tl::enums::InputGroupCall,
    has_video: bool,
}

/// Live Telegram + `ntgcalls` backend driving group voice chats through assistant user accounts.
pub struct TelegramNtgBackend {
    ntg: Arc<NtgCall>,
    bot: Option<Client>,
    bot_peer_refs: Option<Arc<RwLock<HashMap<i64, PeerRef>>>>,
    assistants: Vec<Client>,
    peer_refs: RwLock<HashMap<(usize, i64), PeerRef>>,
    neg_dialog_cache: NegativeScanCache,
    calls: Mutex<HashMap<i64, ActiveCall>>,
    chat_locks: Mutex<HashMap<i64, Arc<Mutex<()>>>>,
}

impl TelegramNtgBackend {
    /// Create a live backend bound to the configured assistant MTProto clients (and optional bot client for auto-join).
    pub fn new(bot: Option<Client>, assistants: Vec<Client>) -> AppResult<Self> {
        if assistants.is_empty() {
            return Err(AppError::config(
                "SESSION_1",
                "at least one assistant session is required",
            ));
        }
        Ok(Self {
            ntg: Arc::new(NtgCall::new()?),
            bot,
            bot_peer_refs: None,
            assistants,
            peer_refs: RwLock::new(HashMap::new()),
            neg_dialog_cache: NegativeScanCache::default(),
            calls: Mutex::new(HashMap::new()),
            chat_locks: Mutex::new(HashMap::new()),
        })
    }

    /// Attach a shared bot [`PeerRef`] cache so auto-join can look up private supergroups without cold access hashes.
    pub fn with_bot_peer_refs(mut self, refs: Arc<RwLock<HashMap<i64, PeerRef>>>) -> Self {
        self.bot_peer_refs = Some(refs);
        self
    }

    fn select_assistant(&self, chat_id: i64) -> (usize, &Client) {
        let idx = select_assistant_index(chat_id, self.assistants.len());
        (idx, &self.assistants[idx])
    }

    async fn cache_assistant_peer(&self, assistant_idx: usize, chat_id: i64, peer_ref: PeerRef) {
        {
            let mut map = self.peer_refs.write().await;
            bounded_insert(
                &mut map,
                MAX_ASSISTANT_PEERS,
                (assistant_idx, chat_id),
                peer_ref,
            );
        }
        self.neg_dialog_cache.clear(chat_id).await;
    }

    async fn clear_and_auto_join(
        &self,
        assistant_idx: usize,
        assistant: &Client,
        chat_id: i64,
    ) -> AppResult<()> {
        self.peer_refs
            .write()
            .await
            .remove(&(assistant_idx, chat_id));
        self.auto_join_assistant(assistant_idx, assistant, chat_id)
            .await
    }

    async fn has_peer_in_dialogs(
        &self,
        assistant_idx: usize,
        assistant: &Client,
        chat_id: i64,
    ) -> AppResult<bool> {
        Ok(self
            .find_peer_in_dialogs(assistant_idx, assistant, chat_id)
            .await?
            .is_some())
    }

    async fn resolve_assistant_peer(
        &self,
        assistant_idx: usize,
        assistant: &Client,
        chat_id: i64,
        allow_dialog_scan: bool,
    ) -> AppResult<PeerRef> {
        if let Some(cached) = self
            .peer_refs
            .read()
            .await
            .get(&(assistant_idx, chat_id))
            .copied()
        {
            return Ok(cached);
        }
        match resolve_peer_with(assistant, chat_id).await {
            Ok(peer_ref) => {
                self.cache_assistant_peer(assistant_idx, chat_id, peer_ref)
                    .await;
                Ok(peer_ref)
            }
            Err(err) if allow_dialog_scan && is_peer_resolution_error(&err) => {
                if let Some(peer_ref) = self
                    .find_peer_in_dialogs(assistant_idx, assistant, chat_id)
                    .await?
                {
                    return Ok(peer_ref);
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    async fn find_peer_in_dialogs(
        &self,
        assistant_idx: usize,
        assistant: &Client,
        target_chat_id: i64,
    ) -> AppResult<Option<PeerRef>> {
        let mut dialogs = assistant.iter_dialogs();
        while let Some(dialog) = dialogs.next().await? {
            if let Some(dialog_id) = dialog.peer_id().bot_api_dialog_id() {
                let peer_ref = dialog.peer_ref();
                self.cache_assistant_peer(assistant_idx, dialog_id, peer_ref)
                    .await;
                if dialog_id == target_chat_id {
                    return Ok(Some(peer_ref));
                }
            }
        }
        Ok(None)
    }

    async fn auto_join_assistant(
        &self,
        assistant_idx: usize,
        assistant: &Client,
        chat_id: i64,
    ) -> AppResult<()> {
        match join_assistant_to_chat(
            self.bot.as_ref(),
            self.bot_peer_refs.as_deref(),
            assistant,
            chat_id,
        )
        .await?
        {
            Some(peer_ref) => {
                self.cache_assistant_peer(assistant_idx, chat_id, peer_ref)
                    .await;
            }
            None => {
                let _ = self
                    .find_peer_in_dialogs(assistant_idx, assistant, chat_id)
                    .await;
            }
        }
        Ok(())
    }

    async fn chat_lock(&self, chat_id: i64) -> Arc<Mutex<()>> {
        let mut guard = self.chat_locks.lock().await;
        Arc::clone(
            guard
                .entry(chat_id)
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    async fn fetch_input_group_call(
        assistant: &Client,
        chat_ref: PeerRef,
    ) -> AppResult<tl::enums::InputGroupCall> {
        let res = match chat_ref.id.kind() {
            PeerKind::Channel => {
                assistant
                    .invoke(&tl::functions::channels::GetFullChannel {
                        channel: chat_ref.into(),
                    })
                    .await?
            }
            PeerKind::Chat => {
                assistant
                    .invoke(&tl::functions::messages::GetFullChat {
                        chat_id: chat_ref.into(),
                    })
                    .await?
            }
            PeerKind::User => {
                return Err(AppError::Ffi(
                    "voice chat streaming requires a group or channel".to_string(),
                ))
            }
        };

        let tl::enums::messages::ChatFull::Full(full) = res;
        let call = match full.full_chat {
            tl::enums::ChatFull::ChannelFull(ch) => ch.call,
            tl::enums::ChatFull::Full(ch) => ch.call,
            _ => return Err(AppError::Ffi("unexpected full chat response".to_string())),
        };
        call.ok_or_else(|| AppError::Ffi("no active voice chat found in this group".to_string()))
    }

    async fn try_fetch_call(
        &self,
        assistant_idx: usize,
        assistant: &Client,
        chat_id: i64,
    ) -> AppResult<tl::enums::InputGroupCall> {
        let chat_ref = self
            .resolve_assistant_peer(assistant_idx, assistant, chat_id, false)
            .await?;
        Self::fetch_input_group_call(assistant, chat_ref).await
    }

    async fn establish_call_session(
        &self,
        assistant: &Client,
        guard: OwnedMutexGuard<()>,
        chat_id: i64,
        has_video: bool,
        input_call: &tl::enums::InputGroupCall,
    ) -> AppResult<OwnedMutexGuard<()>> {
        let (guard, join_res) =
            run_ntg_guarded(&self.ntg, guard, move |ntg| ntg.create_call(chat_id)).await?;
        let join_json = join_res?;

        let (guard, src_res) = run_ntg_guarded(&self.ntg, guard, move |ntg| {
            ntg.set_external_sources(chat_id, has_video)
        })
        .await?;
        if let Err(err) = src_res {
            let _ = run_ntg_guarded(&self.ntg, guard, move |ntg| ntg.leave(chat_id)).await;
            return Err(err);
        }

        let (guard, updates) = join_group_call_rpc(
            assistant, &self.ntg, guard, chat_id, has_video, input_call, join_json,
        )
        .await?;

        let connect_params = extract_connection_params(updates);
        let (guard, conn_res) = run_ntg_guarded(&self.ntg, guard, move |ntg| {
            ntg.connect(chat_id, &connect_params)
        })
        .await?;
        if let Err(err) = conn_res {
            let _ = run_ntg_guarded(&self.ntg, guard, move |ntg| ntg.leave(chat_id)).await;
            let _ = assistant
                .invoke(&tl::functions::phone::LeaveGroupCall {
                    call: input_call.clone(),
                    source: 0,
                })
                .await;
            return Err(err);
        }
        Ok(guard)
    }

    async fn connect_new_call(
        &self,
        assistant_idx: usize,
        assistant: &Client,
        guard: OwnedMutexGuard<()>,
        chat_id: i64,
        has_video: bool,
    ) -> AppResult<(OwnedMutexGuard<()>, tl::enums::InputGroupCall)> {
        let (input_call, auto_joined) = fetch_call_with_fallback(
            chat_id,
            &self.neg_dialog_cache,
            || self.try_fetch_call(assistant_idx, assistant, chat_id),
            || self.clear_and_auto_join(assistant_idx, assistant, chat_id),
            || self.has_peer_in_dialogs(assistant_idx, assistant, chat_id),
        )
        .await?;

        // Re-check / establish under the per-chat OwnedMutexGuard; on joinable error retry once.
        match self
            .establish_call_session(assistant, guard, chat_id, has_video, &input_call)
            .await
        {
            Ok(guard) => {
                self.neg_dialog_cache.clear(chat_id).await;
                Ok((guard, input_call))
            }
            Err(err) if !auto_joined && is_assistant_joinable_error(&err) => {
                let lock = self.chat_lock(chat_id).await;
                let guard = lock.lock_owned().await;
                if let Err(join_err) = self
                    .clear_and_auto_join(assistant_idx, assistant, chat_id)
                    .await
                {
                    if is_invite_permission_error(&join_err) {
                        ensure_peer_via_dialogs_fallback(
                            chat_id,
                            &self.neg_dialog_cache,
                            join_err,
                            || self.has_peer_in_dialogs(assistant_idx, assistant, chat_id),
                        )
                        .await?;
                    } else {
                        return Err(join_err);
                    }
                }
                let guard = self
                    .establish_call_session(assistant, guard, chat_id, has_video, &input_call)
                    .await?;
                self.neg_dialog_cache.clear(chat_id).await;
                Ok((guard, input_call))
            }
            Err(err) => Err(err),
        }
    }
}

async fn run_ntg_guarded<T: Send + 'static>(
    ntg: &Arc<NtgCall>,
    guard: OwnedMutexGuard<()>,
    f: impl FnOnce(&NtgCall) -> AppResult<T> + Send + 'static,
) -> AppResult<(OwnedMutexGuard<()>, AppResult<T>)> {
    let ntg = Arc::clone(ntg);
    tokio::task::spawn_blocking(move || {
        let res = f(&ntg);
        (guard, res)
    })
    .await
    .map_err(|e| AppError::Ffi(format!("ntgcalls blocking task failed: {e}")))
}

async fn join_group_call_rpc(
    assistant: &Client,
    ntg: &Arc<NtgCall>,
    guard: OwnedMutexGuard<()>,
    chat_id: i64,
    has_video: bool,
    input_call: &tl::enums::InputGroupCall,
    join_json: String,
) -> AppResult<(OwnedMutexGuard<()>, tl::enums::Updates)> {
    match assistant
        .invoke(&tl::functions::phone::JoinGroupCall {
            muted: false,
            video_stopped: !has_video,
            call: input_call.clone(),
            join_as: tl::enums::InputPeer::PeerSelf,
            invite_hash: None,
            public_key: None,
            block: None,
            params: tl::enums::DataJson::Json(tl::types::DataJson { data: join_json }),
        })
        .await
    {
        Ok(updates) => Ok((guard, updates)),
        Err(err) => {
            let _ = run_ntg_guarded(ntg, guard, move |n| n.leave(chat_id)).await;
            Err(err.into())
        }
    }
}

impl CallBackend for TelegramNtgBackend {
    fn join_call(&self, chat_id: i64, has_video: bool) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            let lock = self.chat_lock(chat_id).await;
            let chat_guard = lock.lock_owned().await;

            let existing = {
                let mut calls = self.calls.lock().await;
                if let Some(active) = calls.get_mut(&chat_id) {
                    let prev_video = active.has_video;
                    active.has_video = has_video;
                    Some((active.input_call.clone(), prev_video))
                } else {
                    None
                }
            };
            if let Some((input_call, prev_video)) = existing {
                let (_chat_guard, src_res) = run_ntg_guarded(&self.ntg, chat_guard, move |ntg| {
                    ntg.set_external_sources(chat_id, has_video)
                })
                .await?;
                src_res?;
                if prev_video != has_video {
                    let (_, assistant) = self.select_assistant(chat_id);
                    if let Err(err) = assistant
                        .invoke(&tl::functions::phone::EditGroupCallParticipant {
                            call: input_call,
                            participant: tl::enums::InputPeer::PeerSelf,
                            muted: Some(false),
                            volume: None,
                            raise_hand: None,
                            video_stopped: Some(!has_video),
                            video_paused: Some(!has_video),
                            presentation_paused: None,
                        })
                        .await
                    {
                        warn!(chat_id, has_video, error = %err, "Failed to update group call video state");
                    }
                }
                return Ok(());
            }

            let (assistant_idx, assistant) = self.select_assistant(chat_id);
            let (_chat_guard, input_call) = self
                .connect_new_call(assistant_idx, assistant, chat_guard, chat_id, has_video)
                .await?;
            self.calls.lock().await.insert(
                chat_id,
                ActiveCall {
                    input_call,
                    has_video,
                },
            );
            debug!(chat_id, has_video, "Joined group voice chat via ntgcalls");
            Ok(())
        })
    }

    fn send_audio(&self, chat_id: i64, pcm: &[u8]) -> AppResult<()> {
        self.ntg.send_audio(chat_id, pcm)
    }

    fn send_video(&self, chat_id: i64, yuv: &[u8]) -> AppResult<()> {
        self.ntg.send_video(chat_id, yuv)
    }

    fn pause(&self, chat_id: i64) -> AppResult<bool> {
        self.ntg.pause(chat_id)
    }

    fn resume(&self, chat_id: i64) -> AppResult<bool> {
        self.ntg.resume(chat_id)
    }

    fn leave(&self, chat_id: i64) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            let lock = self.chat_lock(chat_id).await;
            let chat_guard = lock.lock_owned().await;

            let (chat_guard, _) =
                run_ntg_guarded(&self.ntg, chat_guard, move |ntg| ntg.leave(chat_id)).await?;
            let removed = self.calls.lock().await.remove(&chat_id);
            if let Some(active) = removed {
                let (_, assistant) = self.select_assistant(chat_id);
                if let Err(err) = assistant
                    .invoke(&tl::functions::phone::LeaveGroupCall {
                        call: active.input_call,
                        source: 0,
                    })
                    .await
                {
                    warn!(chat_id, error = %err, "Failed to invoke phone.leaveGroupCall");
                }
            }
            drop(chat_guard);
            let mut locks = self.chat_locks.lock().await;
            if locks
                .get(&chat_id)
                .is_some_and(|l| Arc::strong_count(l) <= 1)
            {
                locks.remove(&chat_id);
            }
            Ok(())
        })
    }

    fn participant_count(&self, chat_id: i64) -> BoxFuture<'_, Option<usize>> {
        Box::pin(async move {
            let call = self
                .calls
                .lock()
                .await
                .get(&chat_id)
                .map(|c| c.input_call.clone())?;
            let (_, assistant) = self.select_assistant(chat_id);
            let res = assistant
                .invoke(&tl::functions::phone::GetGroupParticipants {
                    call,
                    ids: Vec::new(),
                    sources: Vec::new(),
                    offset: String::new(),
                    limit: 20,
                })
                .await
                .ok()?;
            let tl::enums::phone::GroupParticipants::Participants(p) = res;
            // Exclude the assistant account itself from non-bot listener count when present.
            let others = p
                .participants
                .iter()
                .filter(|part| {
                    let tl::enums::GroupCallParticipant::Participant(item) = part;
                    !item.is_self
                })
                .count();
            Some(others)
        })
    }

    fn assistant_leave_chat(&self, chat_id: i64) -> BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            let (assistant_idx, assistant) = self.select_assistant(chat_id);
            let chat_ref = self
                .resolve_assistant_peer(assistant_idx, assistant, chat_id, true)
                .await?;
            assistant.delete_dialog(chat_ref).await?;
            self.peer_refs
                .write()
                .await
                .remove(&(assistant_idx, chat_id));
            Ok(())
        })
    }

    fn subscribe_events(&self) -> broadcast::Receiver<CallEvent> {
        self.ntg.subscribe()
    }

    fn version(&self) -> String {
        self.ntg.version()
    }
}
