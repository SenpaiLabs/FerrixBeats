// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{AppError, AppResult};

static NEXT_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Return a process-wide unique numeric suffix so concurrent chats never collide on temp paths.
pub fn next_unique_suffix() -> u64 {
    NEXT_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

/// Return a non-empty filename stem derived from `raw` (`"track"` if sanitized string is empty).
pub fn safe_file_stem(raw: &str) -> String {
    let safe = sanitize_id(raw);
    if safe.is_empty() {
        "track".to_string()
    } else {
        safe
    }
}

/// Remove a temporary file automatically on drop unless explicitly disarmed.
pub struct TempFileGuard {
    path: PathBuf,
    disarmed: bool,
}

impl TempFileGuard {
    /// Wrap `path` for automatic removal when dropped unless disarmed.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            disarmed: false,
        }
    }

    /// Disarm cleanup so `Drop` leaves the file in place.
    pub fn disarm(&mut self) {
        self.disarmed = true;
    }

    /// Return the guarded file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Set Unix file mode bits (`0o600`, `0o755`, etc.); no-op on non-Unix platforms.
#[cfg(unix)]
pub(crate) fn set_unix_mode(path: &Path, mode: u32) -> AppResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(mode);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn set_unix_mode(_path: &Path, _mode: u32) -> AppResult<()> {
    Ok(())
}

/// Write sensitive bytes (cookies, cached bot session) with mode `0o600` on create and overwrite.
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> AppResult<()> {
    use std::io::Write;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.flush()?;
    set_unix_mode(path, 0o600)?;
    Ok(())
}

/// Insert into a bounded map, clearing it first when at capacity for a new key.
pub(crate) fn bounded_insert<K: Eq + std::hash::Hash, V>(
    map: &mut std::collections::HashMap<K, V>,
    max: usize,
    key: K,
    val: V,
) {
    if map.len() >= max && !map.contains_key(&key) {
        map.clear();
    }
    map.insert(key, val);
}

/// Read an HTTP response body up to `max_bytes` so oversized remote assets cannot exhaust RAM.
pub async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> AppResult<Vec<u8>> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(AppError::LimitExceeded(format!(
                "{label} exceeds maximum size of {max_bytes} bytes."
            )));
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AppError::LimitExceeded(format!(
                "{label} exceeds maximum size of {max_bytes} bytes."
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Enforce the configured `duration_limit_secs` cap before downloading or queueing.
pub fn validate_duration(duration_secs: u64, limit_secs: u64) -> AppResult<()> {
    if duration_secs > limit_secs {
        return Err(AppError::LimitExceeded(format!(
            "Track duration ({}) exceeds limit ({limit_secs}s).",
            format_duration(duration_secs)
        )));
    }
    Ok(())
}

/// Format seconds as `MM:SS` or `HH:MM:SS`.
pub fn format_duration(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}
