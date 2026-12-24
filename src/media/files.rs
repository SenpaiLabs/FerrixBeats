// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sysinfo::Disks;

use crate::error::{AppError, AppResult};

static NEXT_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Process-wide unique suffix to avoid temp-file collisions across concurrent chats.
pub fn next_unique_suffix() -> u64 {
    NEXT_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

/// Non-empty sanitized filename stem (falls back to `"track"`).
pub fn safe_file_stem(raw: &str) -> String {
    let safe = sanitize_id(raw);
    if safe.is_empty() {
        "track".to_string()
    } else {
        safe
    }
}

/// Deletes a temporary file on drop unless disarmed.
pub struct TempFileGuard {
    path: PathBuf,
    disarmed: bool,
}

impl TempFileGuard {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            disarmed: false,
        }
    }

    pub fn disarm(&mut self) {
        self.disarmed = true;
    }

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

/// Apply Unix permission bits; no-op on non-Unix platforms.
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

/// Write sensitive bytes with mode `0o600` on create and overwrite.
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

/// Insert into a bounded map. When it is full, one arbitrary entry makes room; wiping the whole
/// map would make every caller look everything up again at the same moment.
pub(crate) fn bounded_insert<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut std::collections::HashMap<K, V>,
    max: usize,
    key: K,
    val: V,
) {
    if map.len() >= max && !map.contains_key(&key) {
        if let Some(victim) = map.keys().next().cloned() {
            map.remove(&victim);
        }
    }
    map.insert(key, val);
}

/// The bot's HTTP client: no request may wait longer than 10 s to connect.
pub fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default()
}

/// Read an HTTP body capped at `max_bytes`.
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

/// Free bytes on the disk that holds `downloads_dir` (largest disk if it cannot be matched).
pub(crate) fn available_disk_bytes(downloads_dir: &Path) -> AppResult<u64> {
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

pub fn validate_duration(duration_secs: u64, limit_secs: u64) -> AppResult<()> {
    if duration_secs > limit_secs {
        return Err(AppError::LimitExceeded(format!(
            "Track duration ({}) exceeds limit ({limit_secs}s).",
            format_duration(duration_secs)
        )));
    }
    Ok(())
}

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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::bounded_insert;

    #[test]
    fn full_map_makes_room_for_one_key_only() {
        let mut map = HashMap::new();
        for key in 0..3 {
            bounded_insert(&mut map, 3, key, key);
        }
        bounded_insert(&mut map, 3, 99, 99);
        assert_eq!(map.len(), 3, "one entry evicted, not the whole map");
        assert_eq!(map.get(&99), Some(&99));
    }

    #[test]
    fn overwriting_an_existing_key_evicts_nothing() {
        let mut map = HashMap::new();
        for key in 0..3 {
            bounded_insert(&mut map, 3, key, key);
        }
        bounded_insert(&mut map, 3, 1, 100);
        assert_eq!(map.len(), 3);
        assert_eq!(map.get(&1), Some(&100));
        assert!(map.contains_key(&0) && map.contains_key(&2));
    }
}
