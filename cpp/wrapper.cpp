// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

#include "wrapper.h"
#include "ntgcalls.h"

#include <cstring>
#include <new>

#if defined(__linux__) && defined(__GLIBC__)
#if __GLIBC__ > 2 || (__GLIBC__ == 2 && __GLIBC_MINOR__ >= 34)
#include <resolv.h>
// Compatibility shims for prebuilt libntgcalls.a built against glibc < 2.34 internal resolver symbols.
extern "C" int __dn_expand(
    const unsigned char* msg,
    const unsigned char* eom,
    const unsigned char* src,
    char* dst,
    int dstsiz
) {
    return dn_expand(msg, eom, src, dst, dstsiz);
}

extern "C" int __res_nquery(
    res_state statp,
    const char* dname,
    int class_id,
    int type_id,
    unsigned char* answer,
    int anslen
) {
    return res_nquery(statp, dname, class_id, type_id, answer, anslen);
}
#endif
#endif

struct fb_ntg_handle {
    ntg_instance* inner;
    fb_connection_change_cb conn_change_cb;
    void* conn_change_data;
};

static void on_connection_change_trampoline(
    ntg_instance* /*unused*/,
    int64_t chat_id,
    ntg_connection_info info,
    void* user_data
) {
    auto* self = static_cast<fb_ntg_handle*>(user_data);
    if (self != nullptr && self->conn_change_cb != nullptr) {
        self->conn_change_cb(chat_id, static_cast<int32_t>(info.state), self->conn_change_data);
    }
}

extern "C" {

fb_ntg_handle_t* fb_ntg_create(void) {
    ntg_instance* inner = ntg_instance_create();
    if (inner == nullptr) {
        return nullptr;
    }
    auto* handle = new (std::nothrow) fb_ntg_handle{
        inner,
        nullptr,
        nullptr,
    };
    if (handle == nullptr) {
        ntg_instance_destroy(inner);
        return nullptr;
    }
    return handle;
}

void fb_ntg_destroy(fb_ntg_handle_t* handle) {
    if (handle == nullptr) {
        return;
    }
    if (handle->inner != nullptr) {
        ntg_instance_destroy(handle->inner);
        handle->inner = nullptr;
    }
    delete handle;
}

int32_t fb_ntg_set_connection_change_cb(
    fb_ntg_handle_t* handle,
    fb_connection_change_cb cb,
    void* user_data
) {
    if (handle == nullptr || handle->inner == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }
    handle->conn_change_cb = cb;
    handle->conn_change_data = user_data;
    return static_cast<int32_t>(
        ntg_on_connection_change_callback(handle->inner, on_connection_change_trampoline, handle)
    );
}

int32_t fb_ntg_create_call(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    char* out_json,
    size_t out_cap
) {
    if (handle == nullptr || handle->inner == nullptr || out_json == nullptr || out_cap == 0) {
        return NTG_ERR_NULL_POINTER;
    }
    char* raw_out = nullptr;
    ntg_result res = ntg_create_call(handle->inner, chat_id, &raw_out);
    if (res != NTG_OK) {
        if (raw_out != nullptr) {
            ntg_string_free(raw_out);
        }
        return static_cast<int32_t>(res);
    }
    if (raw_out == nullptr) {
        out_json[0] = '\0';
        return NTG_OK;
    }
    std::strncpy(out_json, raw_out, out_cap - 1);
    out_json[out_cap - 1] = '\0';
    ntg_string_free(raw_out);
    return NTG_OK;
}

int32_t fb_ntg_set_external_sources(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    uint32_t sample_rate,
    uint8_t channels,
    bool has_video,
    int16_t width,
    int16_t height,
    uint8_t fps
) {
    if (handle == nullptr || handle->inner == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }

    char empty_input[] = "";
    ntg_audio_description audio{
        NTG_MEDIA_SOURCE_EXTERNAL,
        sample_rate,
        channels,
        empty_input,
        true,
    };

    ntg_video_description video{
        NTG_MEDIA_SOURCE_EXTERNAL,
        width,
        height,
        fps,
        empty_input,
        true,
    };

    ntg_media_description media{
        &audio,
        nullptr,
        has_video ? &video : nullptr,
        nullptr,
    };

    return static_cast<int32_t>(
        ntg_set_stream_sources(handle->inner, chat_id, NTG_STREAM_MODE_CAPTURE, media)
    );
}

int32_t fb_ntg_connect(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    const char* params_json
) {
    if (handle == nullptr || handle->inner == nullptr || params_json == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }
    return static_cast<int32_t>(ntg_connect(handle->inner, chat_id, params_json, false));
}

int32_t fb_ntg_send_audio(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    const uint8_t* data,
    size_t len
) {
    if (handle == nullptr || handle->inner == nullptr || data == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }
    ntg_frame_data frame_data{0, NTG_VIDEO_ROTATION_VIDEO_ROTATION_0, 0, 0};
    return static_cast<int32_t>(
        ntg_send_external_frame(
            handle->inner,
            chat_id,
            NTG_STREAM_DEVICE_MICROPHONE,
            data,
            len,
            frame_data
        )
    );
}

int32_t fb_ntg_send_video(
    fb_ntg_handle_t* handle,
    int64_t chat_id,
    const uint8_t* data,
    size_t len,
    uint16_t width,
    uint16_t height
) {
    if (handle == nullptr || handle->inner == nullptr || data == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }
    ntg_frame_data frame_data{0, NTG_VIDEO_ROTATION_VIDEO_ROTATION_0, width, height};
    return static_cast<int32_t>(
        ntg_send_external_frame(
            handle->inner,
            chat_id,
            NTG_STREAM_DEVICE_CAMERA,
            data,
            len,
            frame_data
        )
    );
}

int32_t fb_ntg_pause(fb_ntg_handle_t* handle, int64_t chat_id, bool* changed) {
    if (handle == nullptr || handle->inner == nullptr || changed == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }
    return static_cast<int32_t>(ntg_pause(handle->inner, chat_id, changed));
}

int32_t fb_ntg_resume(fb_ntg_handle_t* handle, int64_t chat_id, bool* changed) {
    if (handle == nullptr || handle->inner == nullptr || changed == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }
    return static_cast<int32_t>(ntg_resume(handle->inner, chat_id, changed));
}

int32_t fb_ntg_leave(fb_ntg_handle_t* handle, int64_t chat_id) {
    if (handle == nullptr || handle->inner == nullptr) {
        return NTG_ERR_NULL_POINTER;
    }
    return static_cast<int32_t>(ntg_stop(handle->inner, chat_id));
}

int32_t fb_ntg_last_error(char* out_buf, size_t out_cap) {
    if (out_buf == nullptr || out_cap == 0) {
        return 0;
    }
    const char* err = ntg_last_error();
    if (err == nullptr) {
        out_buf[0] = '\0';
        return 0;
    }
    std::strncpy(out_buf, err, out_cap - 1);
    out_buf[out_cap - 1] = '\0';
    return static_cast<int32_t>(std::strlen(out_buf));
}

const char* fb_ntg_version(void) {
    return ntg_get_version();
}

} // extern "C"
