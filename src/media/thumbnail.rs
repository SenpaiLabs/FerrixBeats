// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use reqwest::Client as HttpClient;
use url::Url;

use crate::config::MediaSource;
use crate::error::{AppError, AppResult};
use crate::media::files::{bounded_insert, next_unique_suffix, read_bounded_bytes, safe_file_stem};

const MAX_REMOTE_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_CACHED_REMOTE_IMAGES: usize = 16;
const NEGATIVE_IMAGE_TTL: Duration = Duration::from_secs(300);
const UI_IMAGE_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) enum CachedRemoteImage {
    Hit(Vec<u8>),
    Miss(Instant),
}

pub(crate) static REMOTE_IMAGE_CACHE: OnceLock<Mutex<HashMap<String, CachedRemoteImage>>> =
    OnceLock::new();

/// Detect a Telegram-accepted photo extension or re-encode (e.g. WebP) to PNG.
pub fn normalize_telegram_photo(bytes: Vec<u8>) -> Option<(&'static str, Vec<u8>)> {
    match image::guess_format(&bytes).ok()? {
        ImageFormat::Jpeg => Some(("jpg", bytes)),
        ImageFormat::Png => Some(("png", bytes)),
        _ => {
            let img = image::load_from_memory(&bytes).ok()?;
            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, ImageFormat::Png).ok()?;
            Some(("png", out.into_inner()))
        }
    }
}

/// Fetch image bytes from a [`MediaSource`], resolving `ibb.co` HTML viewer pages and caching static URLs.
pub async fn fetch_media_source_bytes(http: &HttpClient, source: &MediaSource) -> Option<Vec<u8>> {
    match source {
        MediaSource::Local(path) => tokio::fs::read(path).await.ok(),
        MediaSource::Url(url) => fetch_url_image_cached(http, url.as_str()).await,
    }
}

/// Extract a direct `og:image` or `twitter:image` URL from viewer HTML such as `ibb.co` pages.
pub fn extract_og_image_url(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel_start) = lower[search_from..].find("<meta") {
        let abs_start = search_from + rel_start;
        let rel_end = lower[abs_start..].find('>')?;
        let tag_lower = &lower[abs_start..abs_start + rel_end];
        let tag_raw = &html[abs_start..abs_start + rel_end];
        if tag_lower.contains("og:image") || tag_lower.contains("twitter:image") {
            if let Some(url) = extract_attr_value(tag_raw, tag_lower, "content") {
                if let Ok(parsed) = Url::parse(&url) {
                    if parsed.scheme() == "http" || parsed.scheme() == "https" {
                        return Some(parsed.to_string());
                    }
                }
            }
        }
        search_from = abs_start + rel_end + 1;
    }
    None
}

fn extract_attr_value(tag_raw: &str, tag_lower: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!("{attr}={quote}");
        if let Some(pos) = tag_lower.find(&pat) {
            let val_start = pos + pat.len();
            if let Some(end) = tag_raw[val_start..].find(quote) {
                return Some(tag_raw[val_start..val_start + end].replace("&amp;", "&"));
            }
        }
    }
    None
}

pub(crate) async fn fetch_url_image_cached(http: &HttpClient, url: &str) -> Option<Vec<u8>> {
    let cache = REMOTE_IMAGE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        match guard.get(url) {
            Some(CachedRemoteImage::Hit(bytes)) => return Some(bytes.clone()),
            Some(CachedRemoteImage::Miss(at)) if at.elapsed() < NEGATIVE_IMAGE_TTL => return None,
            _ => {}
        }
    }

    let res = fetch_image_bytes(http, url).await;
    if let Ok(mut guard) = cache.lock() {
        let entry = match &res {
            Some(bytes) => CachedRemoteImage::Hit(bytes.clone()),
            None => CachedRemoteImage::Miss(Instant::now()),
        };
        bounded_insert(&mut guard, MAX_CACHED_REMOTE_IMAGES, url.to_string(), entry);
    }
    res
}

async fn fetch_image_bytes(http: &HttpClient, url: &str) -> Option<Vec<u8>> {
    let raw = fetch_bounded_url(http, url).await?;
    if image::guess_format(&raw).is_ok() {
        return Some(raw);
    }
    let html = std::str::from_utf8(&raw).ok()?;
    let direct_url = extract_og_image_url(html)?;
    let resolved = fetch_bounded_url(http, &direct_url).await?;
    image::guess_format(&resolved).ok()?;
    Some(resolved)
}

async fn fetch_bounded_url(http: &HttpClient, url: &str) -> Option<Vec<u8>> {
    let resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, "Mozilla/5.0")
        .timeout(UI_IMAGE_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    read_bounded_bytes(resp, MAX_REMOTE_IMAGE_BYTES, "image")
        .await
        .ok()
}

/// Generate a 1280x720 PNG thumbnail inside `downloads_dir` using track art, `default_thumb`, or gradient fallback.
pub async fn generate_thumbnail_png(
    http: &HttpClient,
    thumb_url: Option<&str>,
    default_thumb: Option<&MediaSource>,
    downloads_dir: &Path,
    video_id: &str,
) -> AppResult<PathBuf> {
    let mut fetched = match thumb_url {
        Some(url) => fetch_image_bytes(http, url).await,
        None => None,
    };
    if fetched.is_none() {
        if let Some(default_src) = default_thumb {
            fetched = fetch_media_source_bytes(http, default_src)
                .await
                .filter(|b| image::guess_format(b).is_ok());
        }
    }

    let stem = safe_file_stem(video_id);
    let out_path = downloads_dir.join(format!("thumb_{stem}_{}.png", next_unique_suffix()));
    let out_clone = out_path.clone();

    tokio::task::spawn_blocking(move || render_card_png(fetched.as_deref(), &out_clone))
        .await
        .map_err(|e| AppError::Media(format!("thumbnail task failed: {e}")))??;

    Ok(out_path)
}

fn render_card_png(fetched: Option<&[u8]>, out_path: &Path) -> AppResult<()> {
    let mut canvas: RgbaImage = match fetched.and_then(|bytes| image::load_from_memory(bytes).ok())
    {
        Some(img) => img
            .resize_to_fill(1280, 720, FilterType::Triangle)
            .to_rgba8(),
        None => gradient_background(),
    };

    // Darken bottom overlay strip so foreground card contrast remains readable.
    for y in 620..720 {
        for x in 0..1280 {
            let p = canvas.get_pixel_mut(x, y);
            p.0[0] /= 3;
            p.0[1] /= 3;
            p.0[2] /= 3;
        }
    }

    DynamicImage::ImageRgba8(canvas)
        .save_with_format(out_path, ImageFormat::Png)
        .map_err(|e| AppError::Media(format!("failed to write PNG thumbnail: {e}")))
}

fn gradient_background() -> RgbaImage {
    let mut bg = RgbaImage::new(1280, 720);
    for (x, y, px) in bg.enumerate_pixels_mut() {
        let r = (24 + (x * 40 / 1280)) as u8;
        let g = (20 + (y * 30 / 720)) as u8;
        let b = (48 + ((x + y) * 70 / 2000)) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    bg
}
