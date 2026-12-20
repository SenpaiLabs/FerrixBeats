// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;

use grammers_client::update::{Article, InlineQuery};
use tracing::debug;

use crate::bot::responder::build_input_message;
use crate::contracts::TrackCandidate;
use crate::media::cookies::COOKIES_FILE;
use crate::media::files::format_duration;
use crate::media::ytdlp;
use crate::state::AppState;
use crate::ui::inline_search_buttons;

/// Build shareable inline query [`Article`] results from search candidates.
pub fn build_inline_articles(
    i18n: &crate::i18n::I18n,
    lang: &str,
    candidates: &[TrackCandidate],
    bot_username: &str,
) -> Vec<Article> {
    candidates
        .iter()
        .map(|c| {
            let dur = format_duration(c.duration_secs);
            let text = format!("{}\nDuration: {}\n{}", c.title, dur, c.webpage_url);
            let buttons = inline_search_buttons(i18n, lang, &c.webpage_url, bot_username);
            let msg = build_input_message(text, None, buttons);
            let mut article = Article::new(&c.title, msg)
                .id(&c.video_id)
                .description(format!("Duration: {dur} | {}", c.webpage_url))
                .url(&c.webpage_url);
            if let Some(ref thumb) = c.thumbnail_url {
                article = article.thumb_url(thumb);
            }
            article
        })
        .collect()
}

/// Handle live Telegram inline search (`@FerrixBeatBot <song>`).
pub async fn handle_inline_query(state: &AppState, query: InlineQuery) {
    let text = query.text().trim();
    if text.is_empty() {
        let _ = query
            .answer(Vec::<Article>::new())
            .cache_time(5)
            .send()
            .await;
        return;
    }

    let Ok(permit) = state.ytdlp_semaphore.try_acquire() else {
        debug!(
            query = text,
            "Inline search skipped: yt-dlp concurrency limit reached"
        );
        let _ = query
            .answer(Vec::<Article>::new())
            .cache_time(1)
            .send()
            .await;
        return;
    };

    let res = ytdlp::search_tracks(&state.ytdlp_bin, text, 5, Path::new(COOKIES_FILE)).await;
    drop(permit);

    match res {
        Ok(candidates) => {
            let articles = build_inline_articles(
                &state.i18n,
                &state.config.default_lang,
                &candidates,
                &state.bot_username,
            );
            if let Err(err) = query.answer(articles).cache_time(30).send().await {
                debug!(error = %err, "Failed to answer inline query");
            }
        }
        Err(err) => {
            debug!(query = text, error = %err, "Inline search failed");
            let _ = query
                .answer(Vec::<Article>::new())
                .cache_time(5)
                .send()
                .await;
        }
    }
}
