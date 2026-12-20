// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use crate::config::UiConfig;
use crate::i18n::I18n;

/// Action kind for an inline keyboard button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineBtnKind {
    Callback(String),
    Url(String),
    SwitchInlineCurrentChat(String),
}

/// Platform-independent inline button descriptor built inside `src/ui.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineBtn {
    pub text: String,
    pub kind: InlineBtnKind,
}

impl InlineBtn {
    /// Create a callback button from a [`UiAction`].
    pub(crate) fn action(text: impl Into<String>, action: UiAction) -> Self {
        Self {
            text: text.into(),
            kind: InlineBtnKind::Callback(action.encode()),
        }
    }

    /// Create an external URL button.
    pub(crate) fn url(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: InlineBtnKind::Url(url.into()),
        }
    }

    /// Create a switch-to-inline button in the current chat.
    pub(crate) fn switch_inline(text: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: InlineBtnKind::SwitchInlineCurrentChat(query.into()),
        }
    }
}

/// Typed inline callback actions shared across `src/ui` builders and `src/bot/callbacks.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    Close,
    QueuePage(usize),
    SetLanguage(String),
    PlayerPause,
    PlayerResume,
    PlayerReplay,
    PlayerSkip,
    PlayerStop,
}

impl UiAction {
    /// Encode action into Telegram callback payload bytes/string.
    pub fn encode(&self) -> String {
        match self {
            Self::Close => "ui:close".to_string(),
            Self::QueuePage(page) => format!("queue:page:{page}"),
            Self::SetLanguage(code) => format!("lang:{code}"),
            Self::PlayerPause => "player:pause".to_string(),
            Self::PlayerResume => "player:resume".to_string(),
            Self::PlayerReplay => "player:replay".to_string(),
            Self::PlayerSkip => "player:skip".to_string(),
            Self::PlayerStop => "player:stop".to_string(),
        }
    }

    /// Parse a callback query payload produced by [`UiAction::encode`].
    pub fn parse(data: &str) -> Option<Self> {
        if data == "ui:close" {
            return Some(Self::Close);
        }
        if let Some(page_str) = data.strip_prefix("queue:page:") {
            let page = page_str.parse::<usize>().ok()?;
            return Some(Self::QueuePage(page.max(1)));
        }
        if let Some(code) = data.strip_prefix("lang:") {
            if !code.is_empty() {
                return Some(Self::SetLanguage(code.to_string()));
            }
            return None;
        }
        match data {
            "player:pause" => Some(Self::PlayerPause),
            "player:resume" => Some(Self::PlayerResume),
            "player:replay" => Some(Self::PlayerReplay),
            "player:skip" => Some(Self::PlayerSkip),
            "player:stop" => Some(Self::PlayerStop),
            _ => None,
        }
    }
}

/// Shared Close button used across keyboards.
pub fn close_button(i18n: &I18n, lang: &str) -> InlineBtn {
    InlineBtn::action(i18n.t(lang, "btn_close", &[]), UiAction::Close)
}

/// Normalize `@username` or `https://...` Telegram links for URL buttons.
pub fn normalize_telegram_link(raw: &str) -> String {
    if let Some(username) = raw.strip_prefix('@') {
        format!("https://t.me/{username}")
    } else {
        raw.to_string()
    }
}

/// Shared support, updates, and optional `source_code` rows for `/start` and `/help`.
pub(crate) fn support_and_source_rows(
    i18n: &I18n,
    lang: &str,
    ui: &UiConfig,
) -> Vec<Vec<InlineBtn>> {
    let mut rows = Vec::new();
    let mut support_row = Vec::new();
    if !ui.support_channel.is_empty() {
        support_row.push(InlineBtn::url(
            i18n.t(lang, "btn_support_channel", &[]),
            normalize_telegram_link(&ui.support_channel),
        ));
    }
    if !ui.support_chat.is_empty() {
        support_row.push(InlineBtn::url(
            i18n.t(lang, "btn_support_chat", &[]),
            normalize_telegram_link(&ui.support_chat),
        ));
    }
    if !support_row.is_empty() {
        rows.push(support_row);
    }
    if !ui.source_code.is_empty() {
        rows.push(vec![InlineBtn::url(
            i18n.t(lang, "btn_source_code", &[]),
            &ui.source_code,
        )]);
    }
    rows
}

/// Build the `/start` inline keyboard from `[ui]` links in config.
pub fn start_buttons(i18n: &I18n, lang: &str, ui: &UiConfig) -> Vec<Vec<InlineBtn>> {
    support_and_source_rows(i18n, lang, ui)
}

/// Build the `/help` inline keyboard with support links, optional source code link, and Close.
pub fn help_buttons(i18n: &I18n, lang: &str, ui: &UiConfig) -> Vec<Vec<InlineBtn>> {
    let mut rows = support_and_source_rows(i18n, lang, ui);
    rows.push(vec![close_button(i18n, lang)]);
    rows
}

/// Build inline search result action buttons (`Open Link`, `Search Again`).
pub fn inline_search_buttons(
    i18n: &I18n,
    lang: &str,
    webpage_url: &str,
    bot_username: &str,
) -> Vec<Vec<InlineBtn>> {
    vec![vec![
        InlineBtn::url(i18n.t(lang, "btn_open_link", &[]), webpage_url),
        InlineBtn::switch_inline(
            i18n.t(lang, "btn_search_again", &[]),
            format!("@{bot_username} "),
        ),
    ]]
}

/// Build the 2-column language selector keyboard from all loaded locales.
pub fn language_buttons(i18n: &I18n) -> Vec<Vec<InlineBtn>> {
    i18n.available_languages()
        .chunks(2)
        .map(|pair| {
            pair.iter()
                .map(|(code, name)| {
                    InlineBtn::action((*name).to_string(), UiAction::SetLanguage((*code).into()))
                })
                .collect()
        })
        .collect()
}

/// Build the compact 5-symbol Now Playing playback control row.
pub fn player_controls() -> Vec<Vec<InlineBtn>> {
    vec![vec![
        InlineBtn::action("II", UiAction::PlayerPause),
        InlineBtn::action("▷", UiAction::PlayerResume),
        InlineBtn::action("↺", UiAction::PlayerReplay),
        InlineBtn::action("‣‣I", UiAction::PlayerSkip),
        InlineBtn::action("▢", UiAction::PlayerStop),
    ]]
}

/// Build localized queue pagination (`Prev` / `Next`) and `Close` buttons.
pub fn queue_page_buttons(
    i18n: &I18n,
    lang: &str,
    page: usize,
    total_pages: usize,
) -> Vec<Vec<InlineBtn>> {
    let mut nav = Vec::new();
    if page > 1 {
        nav.push(InlineBtn::action(
            i18n.t(lang, "btn_prev", &[]),
            UiAction::QueuePage(page - 1),
        ));
    }
    if page < total_pages {
        nav.push(InlineBtn::action(
            i18n.t(lang, "btn_next", &[]),
            UiAction::QueuePage(page + 1),
        ));
    }
    let mut rows = Vec::new();
    if !nav.is_empty() {
        rows.push(nav);
    }
    rows.push(vec![close_button(i18n, lang)]);
    rows
}
