// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use grammers_session::storages::MemorySession;
use grammers_session::types::{DcOption, PeerId, PeerInfo, UpdatesState};
use grammers_session::{Session, SessionData};

use crate::error::{AppError, AppResult};

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SerializableSessionData {
    home_dc: i32,
    dc_options: HashMap<i32, DcOption>,
    peer_infos: HashMap<PeerId, PeerInfo>,
    updates_state: UpdatesState,
}

impl From<&SessionData> for SerializableSessionData {
    fn from(data: &SessionData) -> Self {
        Self {
            home_dc: data.home_dc,
            dc_options: data.dc_options.clone(),
            peer_infos: data.peer_infos.clone(),
            updates_state: data.updates_state.clone(),
        }
    }
}

impl From<SerializableSessionData> for SessionData {
    fn from(data: SerializableSessionData) -> Self {
        Self {
            home_dc: data.home_dc,
            dc_options: data.dc_options,
            peer_infos: data.peer_infos,
            updates_state: data.updates_state,
        }
    }
}

/// Decode a session string from JSON, base64 JSON, Telethon v1, or Pyrogram v1/v2.
pub fn parse_session_string(raw: &str) -> AppResult<SessionData> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Telegram("empty session string".to_string()));
    }
    if trimmed.starts_with('{') {
        return parse_json_session(trimmed);
    }

    // Telethon StringSession prefixes base64url payload with version byte '1'.
    if let Some(payload) = trimmed.strip_prefix('1') {
        if let Ok(bytes) = decode_b64_any(payload) {
            if let Ok(data) = parse_telethon_bytes(&bytes) {
                return Ok(data);
            }
        }
    }

    let bytes = decode_b64_any(trimmed)
        .map_err(|_| AppError::Telegram("unrecognized session string encoding".to_string()))?;
    if let Ok(text) = std::str::from_utf8(&bytes) {
        if text.trim_start().starts_with('{') {
            return parse_json_session(text);
        }
    }
    parse_pyrogram_bytes(&bytes)
}

/// Encode [`SessionData`] into base64url JSON accepted by [`parse_session_string`].
pub fn encode_session_string(data: &SessionData) -> AppResult<String> {
    let json = serde_json::to_vec(&SerializableSessionData::from(data))?;
    Ok(URL_SAFE_NO_PAD.encode(&json))
}

/// Export a [`MemorySession`] into a session string for `SESSION_1`..`SESSION_3`.
pub async fn export_memory_session_string(
    session: &MemorySession,
    self_peer: Option<PeerId>,
) -> AppResult<String> {
    let home_dc = session
        .home_dc_id()
        .map_err(|err| AppError::Telegram(err.to_string()))?;
    let mut dc_options = HashMap::new();
    for dc_id in (1..=5).chain(std::iter::once(home_dc)) {
        if let Some(opt) = session
            .dc_option(dc_id)
            .map_err(|err| AppError::Telegram(err.to_string()))?
        {
            dc_options.insert(dc_id, opt);
        }
    }

    let mut peer_infos = HashMap::new();
    if let Some(peer_id) = self_peer {
        if let Some(info) = session
            .peer(peer_id)
            .await
            .map_err(|err| AppError::Telegram(err.to_string()))?
        {
            peer_infos.insert(peer_id, info);
        }
    }

    let updates_state = session
        .updates_state()
        .await
        .map_err(|err| AppError::Telegram(err.to_string()))?;

    encode_session_string(&SessionData {
        home_dc,
        dc_options,
        peer_infos,
        updates_state,
    })
}

fn parse_json_session(text: &str) -> AppResult<SessionData> {
    let parsed: SerializableSessionData = serde_json::from_str(text)?;
    Ok(parsed.into())
}

fn decode_b64_any(input: &str) -> Result<Vec<u8>, base64::DecodeError> {
    URL_SAFE_NO_PAD
        .decode(input)
        .or_else(|_| URL_SAFE.decode(input))
        .or_else(|_| STANDARD.decode(input))
}

// Telethon StringSession v1 layout: 1B dc_id | 4B IPv4 or 16B IPv6 | 2B port | 256B auth_key.
fn parse_telethon_bytes(bytes: &[u8]) -> AppResult<SessionData> {
    let (dc_id, ip_len) = match bytes.len() {
        263 => (i32::from(bytes[0]), 4usize),
        275 => (i32::from(bytes[0]), 16usize),
        _ => {
            return Err(AppError::Telegram(
                "invalid Telethon session byte length".to_string(),
            ))
        }
    };
    let port_off = 1 + ip_len;
    let port = u16::from_be_bytes([bytes[port_off], bytes[port_off + 1]]);
    let auth_key: [u8; 256] = bytes[port_off + 2..]
        .try_into()
        .map_err(|_| AppError::Telegram("invalid Telethon auth key size".to_string()))?;

    let mut data = SessionData {
        home_dc: dc_id,
        ..SessionData::default()
    };
    if let Some(opt) = data.dc_options.get_mut(&dc_id) {
        opt.auth_key = Some(auth_key);
        if ip_len == 4 {
            let ip = Ipv4Addr::new(bytes[1], bytes[2], bytes[3], bytes[4]);
            opt.ipv4 = SocketAddrV4::new(ip, port);
        } else {
            let octets: [u8; 16] = bytes[1..17]
                .try_into()
                .map_err(|_| AppError::Telegram("invalid Telethon IPv6 length".to_string()))?;
            opt.ipv6 = SocketAddrV6::new(Ipv6Addr::from(octets), port, 0, 0);
        }
    }
    Ok(data)
}

// Pyrogram v2: 1B dc_id | 4B api_id | 1B test_mode | 256B auth_key | 8B user_id | 1B is_bot (271B); v1 omitted api_id (267B).
fn parse_pyrogram_bytes(bytes: &[u8]) -> AppResult<SessionData> {
    let (dc_id, key_start) = match bytes.len() {
        271 => (i32::from(bytes[0]), 6usize),
        267 => (i32::from(bytes[0]), 2usize),
        _ => {
            return Err(AppError::Telegram(
                "invalid Pyrogram or serialized session length".to_string(),
            ))
        }
    };
    let auth_key: [u8; 256] = bytes[key_start..key_start + 256]
        .try_into()
        .map_err(|_| AppError::Telegram("invalid Pyrogram auth key size".to_string()))?;

    let mut data = SessionData {
        home_dc: dc_id,
        ..SessionData::default()
    };
    let opt = data
        .dc_options
        .get_mut(&dc_id)
        .ok_or_else(|| AppError::Telegram(format!("unknown DC id {dc_id}")))?;
    opt.auth_key = Some(auth_key);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_session_round_trips() {
        let data = SessionData {
            home_dc: 4,
            ..SessionData::default()
        };
        let parsed = parse_session_string(&encode_session_string(&data).unwrap()).unwrap();
        assert_eq!(parsed.home_dc, 4);
        assert_eq!(parsed.dc_options.len(), data.dc_options.len());
    }

    #[test]
    fn telethon_string_sets_dc_address_and_key() {
        let mut bytes = vec![2, 149, 154, 167, 51, 0x01, 0xBB];
        bytes.extend([7u8; 256]);
        let raw = format!("1{}", URL_SAFE.encode(&bytes));
        let parsed = parse_session_string(&raw).unwrap();
        assert_eq!(parsed.home_dc, 2);
        let opt = &parsed.dc_options[&2];
        assert_eq!(opt.auth_key, Some([7u8; 256]));
        assert_eq!(
            opt.ipv4,
            SocketAddrV4::new(Ipv4Addr::new(149, 154, 167, 51), 443)
        );
    }

    #[test]
    fn pyrogram_v2_string_sets_dc_and_key() {
        let mut bytes = vec![3u8, 0, 0, 0, 1, 0];
        bytes.extend([9u8; 256]);
        bytes.extend([0u8; 9]);
        assert_eq!(bytes.len(), 271);
        let parsed = parse_session_string(&URL_SAFE_NO_PAD.encode(&bytes)).unwrap();
        assert_eq!(parsed.home_dc, 3);
        assert_eq!(parsed.dc_options[&3].auth_key, Some([9u8; 256]));
    }

    #[test]
    fn junk_sessions_are_rejected() {
        for raw in ["", "   ", "!!!", "AAAA", "{not json"] {
            assert!(parse_session_string(raw).is_err(), "{raw:?}");
        }
    }
}
