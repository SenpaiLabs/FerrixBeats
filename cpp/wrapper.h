// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Opaque handle owning the ntgcalls instance and callback state.
typedef struct fb_ntg_handle fb_ntg_handle_t;

/// State values: 0=connecting, 1=connected, 2=failed, 3=timeout, 4=closed.
typedef void (*fb_connection_change_cb)(int64_t chat_id, int32_t state, void* user_data);

/// Returns NULL on allocation failure.
fb_ntg_handle_t* fb_ntg_create(void);

void fb_ntg_destroy(fb_ntg_handle_t* handle);

int32_t fb_ntg_set_connection_change_cb(
    fb_ntg_handle_t* handle,
    fb_connection_change_cb cb,
    void* user_data
);

/// Writes NUL-terminated WebRTC join JSON into `out_json`.
int32_t fb_ntg_create_call(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    char* out_json,
    size_t out_cap
);

/// Configure external capture sources before sending frames.
int32_t fb_ntg_set_external_sources(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    uint32_t sample_rate,
    uint8_t channels,
    bool has_video,
    int16_t width,
    int16_t height,
    uint8_t fps
);

/// Complete connection with Telegram's `UpdateGroupCallConnection` JSON.
int32_t fb_ntg_connect(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    const char* params_json
);

int32_t fb_ntg_send_audio(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    const uint8_t* data,
    size_t len
);

int32_t fb_ntg_send_video(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    const uint8_t* data,
    size_t len,
    uint16_t width,
    uint16_t height
);

/// Sets `*changed` to true if playback state changed.
int32_t fb_ntg_pause(fb_ntg_handle_t* handle, int64_t chat_id, bool* changed);

/// Sets `*changed` to true if playback state changed.
int32_t fb_ntg_resume(fb_ntg_handle_t* handle, int64_t chat_id, bool* changed);

int32_t fb_ntg_leave(fb_ntg_handle_t* handle, int64_t chat_id);

/// Writes NUL-terminated last error into `out_buf` and returns its length.
int32_t fb_ntg_last_error(char* out_buf, size_t out_cap);

const char* fb_ntg_version(void);

#ifdef __cplusplus
}
#endif
