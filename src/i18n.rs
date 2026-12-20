// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::{AppError, AppResult};

/// Loaded translation tables keyed by language code (`"en"`, `"hi"`, ...).
#[derive(Debug, Clone)]
pub struct I18n {
    pub(crate) locales: HashMap<String, HashMap<String, String>>,
    fallback_lang: String,
}

impl I18n {
    /// Load every `*.json` file in `dir`, requiring `"en"` (or `fallback_lang`) to exist.
    pub fn load(dir: &Path, fallback_lang: &str) -> AppResult<Self> {
        let mut locales = HashMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let raw = fs::read_to_string(&path)?;
            let map: HashMap<String, String> = serde_json::from_str(&raw)?;
            locales.insert(stem.to_string(), map);
        }

        if !locales.contains_key("en") {
            return Err(AppError::Locale(format!(
                "missing required fallback locale `en.json` in `{}`",
                dir.display()
            )));
        }
        let fallback = if locales.contains_key(fallback_lang) {
            fallback_lang.to_string()
        } else {
            "en".to_string()
        };

        Ok(Self {
            locales,
            fallback_lang: fallback,
        })
    }

    /// Translate `key` for `lang`, falling back to configured default and English, then format `{name}` placeholders.
    pub fn t(&self, lang: &str, key: &str, vars: &[(&str, &str)]) -> String {
        let template = self
            .locales
            .get(lang)
            .and_then(|m| m.get(key))
            .or_else(|| {
                self.locales
                    .get(&self.fallback_lang)
                    .and_then(|m| m.get(key))
            })
            .or_else(|| self.locales.get("en").and_then(|m| m.get(key)))
            .map(String::as_str)
            .unwrap_or(key);

        render_template(template, vars)
    }

    /// Return sorted `(code, display_name)` pairs for every loaded locale.
    pub fn available_languages(&self) -> Vec<(&str, &str)> {
        let mut langs: Vec<(&str, &str)> = self
            .locales
            .iter()
            .map(|(code, map)| {
                let name = map.get("_lang_name").map(String::as_str).unwrap_or(code);
                (code.as_str(), name)
            })
            .collect();
        langs.sort_by(|a, b| a.0.cmp(b.0));
        langs
    }

    /// Check whether a locale code exists.
    pub fn has_language(&self, lang: &str) -> bool {
        self.locales.contains_key(lang)
    }
}

// Single-pass substitution prevents replacement values from re-expanding.
pub(crate) fn render_template(template: &str, vars: &[(&str, &str)]) -> String {
    if vars.is_empty() || !template.contains('{') {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 1..];
        if let Some(end) = after_open.find('}') {
            let name = &after_open[..end];
            if let Some((_, val)) = vars.iter().find(|(k, _)| *k == name) {
                out.push_str(val);
            } else {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
            rest = &after_open[end + 1..];
        } else {
            out.push('{');
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}
