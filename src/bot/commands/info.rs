// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;
use std::sync::{Arc, Mutex};

use sysinfo::{Disks, System};

use crate::bot::PermissionLevel;
use crate::error::{AppError, AppResult};
use crate::ui::{help_buttons, language_buttons, start_buttons};

use super::play::send_state_image;
use super::{require_caller, CommandArgs};

/// Handle `/start` and `/help`: sends welcome or command overview using centralized UI keyboards.
pub async fn handle_start(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Everyone).await?;

    let settings = cmd.state.chat_settings(cmd.caller.chat_id).await?;
    let lang = &settings.language;

    if cmd.name == "help" {
        let buttons = help_buttons(&cmd.state.i18n, lang, &cmd.state.config.ui);
        return cmd
            .reply_with_lang_buttons(lang, "help_text", &[], buttons)
            .await;
    }

    let buttons = start_buttons(&cmd.state.i18n, lang, &cmd.state.config.ui);
    let caption = cmd.state.i18n.t(lang, "start_welcome", &[]);
    send_state_image(
        cmd.state,
        cmd.caller.chat_id,
        Some(cmd.message_id),
        cmd.state.config.ui.start_image.as_ref(),
        cmd.state.config.ui.default_thumb.as_ref(),
        caption,
        buttons,
    )
    .await
}

/// Handle `/ping`: verifies access and replies with latency, uptime, and optional `ping_image`.
pub async fn handle_ping(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Everyone).await?;
    let settings = cmd.state.chat_settings(cmd.caller.chat_id).await?;
    let latency_ms = cmd.received_at.elapsed().as_millis().to_string();
    let uptime = cmd.state.uptime_string();
    let caption = cmd.state.i18n.t(
        &settings.language,
        "ping_reply",
        &[("latency_ms", &latency_ms), ("uptime", &uptime)],
    );

    send_state_image(
        cmd.state,
        cmd.caller.chat_id,
        Some(cmd.message_id),
        cmd.state.config.ui.ping_image.as_ref(),
        None,
        caption,
        Vec::new(),
    )
    .await
}

/// Handle `/language`: shows inline buttons for all loaded locales in `locales/`.
pub async fn handle_language(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::ChatAdmin).await?;
    let rows = language_buttons(&cmd.state.i18n);
    cmd.reply_buttons("language_prompt", &[], rows).await
}

/// Handle `/status` (owner and sudo): reports RAM, CPU, disk space, active chats, and uptime.
pub async fn handle_status(cmd: CommandArgs<'_>) -> AppResult<()> {
    require_caller(&cmd, PermissionLevel::Sudo).await?;

    let sys = Arc::clone(&cmd.state.sys);
    let downloads_dir = cmd.state.config.downloads_dir.clone();
    let (ram_used_bytes, ram_total_bytes, cpu_pct_val, disk_free_bytes) =
        tokio::task::spawn_blocking(move || -> AppResult<(u64, u64, f32, u64)> {
            let (used, total, cpu) = sample_memory_cpu(&sys)?;
            let disk = available_disk_bytes(&downloads_dir)?;
            Ok((used, total, cpu, disk))
        })
        .await
        .map_err(|e| AppError::Media(format!("status task panicked: {e}")))??;
    let ram_used = format_bytes(ram_used_bytes);
    let ram_total = format_bytes(ram_total_bytes);
    let cpu_pct = format!("{cpu_pct_val:.1}");
    let disk_free = format_bytes(disk_free_bytes);
    let active_chats = cmd.state.active_playing_chats().await.len().to_string();
    let uptime = cmd.state.uptime_string();

    cmd.reply(
        "status_report",
        &[
            ("ram_used", &ram_used),
            ("ram_total", &ram_total),
            ("cpu_pct", &cpu_pct),
            ("disk_free", &disk_free),
            ("active_chats", &active_chats),
            ("uptime", &uptime),
        ],
    )
    .await
}

fn sample_memory_cpu(sys_lock: &Mutex<Option<System>>) -> AppResult<(u64, u64, f32)> {
    let mut guard = sys_lock
        .lock()
        .map_err(|_| AppError::Media("sysinfo state lock poisoned".to_string()))?;
    let sys = if let Some(s) = guard.as_mut() {
        s
    } else {
        let s = System::new().map_err(|e| AppError::Media(format!("sysinfo error: {e}")))?;
        guard.insert(s)
    };
    sys.refresh_memory();
    sys.refresh_cpu_usage();
    Ok((
        sys.used_memory(),
        sys.total_memory(),
        sys.global_cpu_usage(),
    ))
}

fn available_disk_bytes(downloads_dir: &Path) -> AppResult<u64> {
    let disks = Disks::new_with_refreshed_list()
        .map_err(|e| AppError::Media(format!("sysinfo disk error: {e}")))?;
    let target_dir = std::fs::canonicalize(downloads_dir)
        .or_else(|_| std::env::current_dir())
        .ok();
    Ok(target_dir
        .as_deref()
        .and_then(|dir| {
            disks
                .iter()
                .filter(|d| dir.starts_with(d.mount_point()))
                .max_by_key(|d| d.mount_point().as_os_str().len())
                .map(sysinfo::Disk::available_space)
        })
        .unwrap_or_else(|| {
            disks
                .iter()
                .map(sysinfo::Disk::available_space)
                .max()
                .unwrap_or(0)
        }))
}

/// Format byte counts using SI base-1000 units.
pub(crate) fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1000.0 && idx < UNITS.len() - 1 {
        val /= 1000.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}
