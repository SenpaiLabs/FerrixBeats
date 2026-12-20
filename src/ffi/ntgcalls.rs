// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, RwLock, RwLockWriteGuard};

use tokio::sync::broadcast;

use crate::contracts::CallEvent;
use crate::error::{AppError, AppResult};
use crate::ffi::bindings;
use crate::media::ffmpeg::{PCM_CHANNELS, PCM_SAMPLE_RATE, VIDEO_FPS, VIDEO_HEIGHT, VIDEO_WIDTH};

struct CallbackState {
    tx: broadcast::Sender<CallEvent>,
}

/// Safe RAII wrapper around the C++ `fb_ntg_handle_t` opaque pointer.
pub struct NtgCall {
    handle: NonNull<bindings::fb_ntg_handle_t>,
    _callbacks: Box<CallbackState>,
    events_tx: broadcast::Sender<CallEvent>,
    chat_rwlocks: Mutex<HashMap<i64, Arc<RwLock<()>>>>,
}

// SAFETY: Callbacks are written once in `NtgCall::new()` before `&self` can be shared, `NTgCalls`
// synchronizes its per-chat connection map internally, and `chat_rwlocks` prevents concurrent
// `send_audio`/`send_video` calls from overlapping `set_external_sources`, `leave`, or `Drop`
// on the same `chat_id`.
unsafe impl Send for NtgCall {}
// SAFETY: Shared `&NtgCall` access after construction is thread-safe across chats via `NTgCalls`
// internal synchronization, per-chat `chat_rwlocks`, and thread-local `ntg_last_error()`.
unsafe impl Sync for NtgCall {}

extern "C" fn connection_change_cb(chat_id: i64, state_code: i32, user_data: *mut c_void) {
    if user_data.is_null() || state_code < 2 {
        return;
    }
    // SAFETY: `user_data` points to `Box<CallbackState>` owned by `NtgCall`, which outlives `fb_ntg_destroy`.
    let state = unsafe { &*(user_data as *const CallbackState) };
    let _ = state.tx.send(CallEvent::ConnectionClosed {
        chat_id,
        state: state_code,
    });
}

impl NtgCall {
    /// Allocate and initialize a new `ntgcalls` instance with registered callbacks.
    pub fn new() -> AppResult<Self> {
        // SAFETY: `fb_ntg_create` takes no arguments and returns either null or a valid heap handle.
        let raw = unsafe { bindings::fb_ntg_create() };
        let ptr = NonNull::new(raw)
            .ok_or_else(|| AppError::Ffi("failed to create ntgcalls instance".to_string()))?;

        let (events_tx, _) = broadcast::channel(64);
        let callbacks = Box::new(CallbackState {
            tx: events_tx.clone(),
        });
        // Construct `NtgCall` first so `Drop` frees `ptr` if callback registration fails.
        let ntg = Self {
            handle: ptr,
            _callbacks: callbacks,
            events_tx,
            chat_rwlocks: Mutex::new(HashMap::new()),
        };
        let user_data = (&*ntg._callbacks as *const CallbackState)
            .cast_mut()
            .cast::<c_void>();

        // SAFETY: `ptr` is valid and `ntg._callbacks` stays pinned on heap until after `fb_ntg_destroy`.
        check_rc(unsafe {
            bindings::fb_ntg_set_connection_change_cb(
                ptr.as_ptr(),
                Some(connection_change_cb),
                user_data,
            )
        })?;
        Ok(ntg)
    }

    #[inline]
    fn handle_ptr(&self) -> *mut bindings::fb_ntg_handle_t {
        self.handle.as_ptr()
    }

    fn chat_rwlock(&self, chat_id: i64) -> AppResult<Arc<RwLock<()>>> {
        let mut map = self
            .chat_rwlocks
            .lock()
            .map_err(|_| AppError::Ffi("ntgcalls chat lock map poisoned".to_string()))?;
        Ok(Arc::clone(
            map.entry(chat_id)
                .or_insert_with(|| Arc::new(RwLock::new(()))),
        ))
    }

    /// Return the static version string reported by `ntgcalls`.
    pub fn version(&self) -> String {
        // SAFETY: `fb_ntg_version` returns a static NUL-terminated ASCII string from `ntgcalls`.
        let ptr = unsafe { bindings::fb_ntg_version() };
        if ptr.is_null() {
            return "unknown".to_string();
        }
        // SAFETY: Checked non-null; static C string remains valid for process lifetime.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    /// Generate WebRTC join params JSON for `chat_id`.
    pub fn create_call(&self, chat_id: i64) -> AppResult<String> {
        let mut buf = vec![0u8; 32 * 1024];
        // SAFETY: `self.handle_ptr()` is valid and `buf` is writable for `buf.len()` bytes.
        let rc = unsafe {
            bindings::fb_ntg_create_call(
                self.handle_ptr(),
                chat_id,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
            )
        };
        check_rc(rc)?;
        let cstr = CStr::from_bytes_until_nul(&buf)
            .map_err(|_| AppError::Ffi("unterminated JSON from create_call".to_string()))?;
        Ok(cstr.to_string_lossy().into_owned())
    }

    /// Configure external audio/video sources for `chat_id`.
    pub fn set_external_sources(&self, chat_id: i64, has_video: bool) -> AppResult<()> {
        let rw = self.chat_rwlock(chat_id)?;
        let _write = rw
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: `self.handle_ptr()` is valid and per-chat `write` prevents concurrent frame sends.
        let rc = unsafe {
            bindings::fb_ntg_set_external_sources(
                self.handle_ptr(),
                chat_id,
                PCM_SAMPLE_RATE,
                PCM_CHANNELS,
                has_video,
                VIDEO_WIDTH,
                VIDEO_HEIGHT,
                VIDEO_FPS,
            )
        };
        check_rc(rc)
    }

    /// Complete WebRTC connection with Telegram's `UpdateGroupCallConnection` transport JSON.
    pub fn connect(&self, chat_id: i64, params_json: &str) -> AppResult<()> {
        let c_params = CString::new(params_json)
            .map_err(|_| AppError::Ffi("params JSON contained interior NUL".to_string()))?;
        // SAFETY: `self.handle_ptr()` and `c_params.as_ptr()` remain valid for the FFI call.
        let rc = unsafe { bindings::fb_ntg_connect(self.handle_ptr(), chat_id, c_params.as_ptr()) };
        check_rc(rc)
    }

    /// Send one raw PCM audio frame to `chat_id`, skipping without blocking if lifecycle changes run.
    pub fn send_audio(&self, chat_id: i64, pcm: &[u8]) -> AppResult<()> {
        let rw = self.chat_rwlock(chat_id)?;
        let Ok(_read) = rw.try_read() else {
            return Ok(());
        };
        // SAFETY: `pcm.as_ptr()` is valid for `pcm.len()` bytes while `fb_ntg_send_audio` runs.
        let rc = unsafe {
            bindings::fb_ntg_send_audio(self.handle_ptr(), chat_id, pcm.as_ptr(), pcm.len())
        };
        check_rc(rc)
    }

    /// Send one raw YUV420p video frame to `chat_id`, skipping without blocking if lifecycle changes run.
    pub fn send_video(&self, chat_id: i64, yuv: &[u8]) -> AppResult<()> {
        let rw = self.chat_rwlock(chat_id)?;
        let Ok(_read) = rw.try_read() else {
            return Ok(());
        };
        // SAFETY: `yuv.as_ptr()` is valid for `yuv.len()` bytes while `fb_ntg_send_video` runs.
        let rc = unsafe {
            bindings::fb_ntg_send_video(
                self.handle_ptr(),
                chat_id,
                yuv.as_ptr(),
                yuv.len(),
                VIDEO_WIDTH as u16,
                VIDEO_HEIGHT as u16,
            )
        };
        check_rc(rc)
    }

    pub fn pause(&self, chat_id: i64) -> AppResult<bool> {
        let mut changed = false;
        // SAFETY: `self.handle_ptr()` and `&mut changed` are valid non-null pointers.
        let rc = unsafe { bindings::fb_ntg_pause(self.handle_ptr(), chat_id, &mut changed) };
        check_rc(rc)?;
        Ok(changed)
    }

    pub fn resume(&self, chat_id: i64) -> AppResult<bool> {
        let mut changed = false;
        // SAFETY: `self.handle_ptr()` and `&mut changed` are valid non-null pointers.
        let rc = unsafe { bindings::fb_ntg_resume(self.handle_ptr(), chat_id, &mut changed) };
        check_rc(rc)?;
        Ok(changed)
    }

    pub fn leave(&self, chat_id: i64) -> AppResult<()> {
        let rw = self.chat_rwlock(chat_id)?;
        let _write = rw
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: `self.handle_ptr()` is valid and per-chat `write` prevents concurrent frame sends.
        let rc = unsafe { bindings::fb_ntg_leave(self.handle_ptr(), chat_id) };
        if let Ok(mut map) = self.chat_rwlocks.lock() {
            if map
                .get(&chat_id)
                .is_some_and(|entry| Arc::strong_count(entry) <= 2)
            {
                map.remove(&chat_id);
            }
        }
        check_rc(rc)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CallEvent> {
        self.events_tx.subscribe()
    }
}

impl Drop for NtgCall {
    fn drop(&mut self) {
        let locks: Vec<Arc<RwLock<()>>> = match self.chat_rwlocks.lock() {
            Ok(mut map) => map.drain().map(|(_, v)| v).collect(),
            Err(poisoned) => poisoned.into_inner().drain().map(|(_, v)| v).collect(),
        };
        let _guards: Vec<RwLockWriteGuard<'_, ()>> = locks
            .iter()
            .map(|rw| {
                rw.write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            })
            .collect();
        // SAFETY: `self.handle` was created by `fb_ntg_create`, all per-chat locks are write-locked,
        // and `_callbacks` drops after `drop` finishes.
        unsafe { bindings::fb_ntg_destroy(self.handle.as_ptr()) };
    }
}

fn check_rc(code: i32) -> AppResult<()> {
    if code == 0 {
        return Ok(());
    }
    let mut buf = vec![0u8; 512];
    // SAFETY: `buf` is valid writable memory of `buf.len()` bytes.
    let len = unsafe { bindings::fb_ntg_last_error(buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
    let msg = if len > 0 {
        CStr::from_bytes_until_nul(&buf).map_or_else(
            |_| format!("ntgcalls error code {code}"),
            |s| s.to_string_lossy().into_owned(),
        )
    } else {
        format!("ntgcalls error code {code}")
    };
    Err(AppError::Ffi(msg))
}
