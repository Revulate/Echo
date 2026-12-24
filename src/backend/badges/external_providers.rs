//! Additional third-party global badge providers:
//! DankChat, FFZ:AP, Chatsen, Bluzyrino, Limerino, JilChat, and BadgeHQ.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;
use smallvec::SmallVec;

use crate::backend::http;

const MAX_STANDARD_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;
const MAX_LARGE_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
const MAX_BADGES_PER_USER: usize = 8;

const DANKCHAT_BADGES_URL: &str = "https://flxrs.com/api/badges";
const FFZAP_SUPPORTERS_URL: &str = "https://api.ffzap.com/v1/supporters";
const CHATSEN_BADGES_URL: &str = "https://api.chatsen.dev/badges";
const BLUZYRINO_BADGES_URL: &str =
    "https://bluzyrino-badge-registry.blu901-55.workers.dev/v1/badges";
const LIMERINO_BADGES_URL: &str = "https://api.limerino.com/v1/badges/all";
const JILCHAT_BADGES_URL: &str = "https://api.jil.chat/v1/badges";
const BADGEHQ_BADGES_URL: &str = "https://www.badgehq.xyz/api/v1/badges";
const BADGEHQ_ORIGIN: &str = "https://www.badgehq.xyz";

/// Everything one provider publishes: the images and titles of its badges by
/// badge key, and who wears them.
#[derive(Default)]
pub(super) struct ProviderBadgeBatch {
    pub urls: HashMap<String, Arc<str>>,
    pub titles: HashMap<String, Arc<str>>,
    /// Badge keys by FFZ badge id, which FFZ rooms refer to.
    pub ffz_keys_by_id: HashMap<u64, Arc<str>>,
    /// By lowercase login, for a provider that knows no user ids.
    pub by_login: HashMap<String, SmallVec<[Arc<str>; 2]>>,
    pub by_user_id: HashMap<String, SmallVec<[Arc<str>; 2]>>,
}

fn is_valid_twitch_user_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 20
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_https_url(value: &str) -> bool {
    value.len() <= 2048
        && value.starts_with("https://")
        && !value.contains('#')
        && !value.contains('@')
}

fn sanitize_key_part(value: &str) -> String {
    let mut out = String::with_capacity(value.len().min(64));
    for ch in value.trim().chars().take(64) {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() || ch == '/' || ch == ':' {
            out.push('-');
        }
    }
    if out.is_empty() {
        "badge".to_string()
    } else {
        out
    }
}

fn assign_user_badge(
    by_user_id: &mut HashMap<String, SmallVec<[Arc<str>; 2]>>,
    user_id: &str,
    badge_key: &Arc<str>,
) {
    if !is_valid_twitch_user_id(user_id) {
        return;
    }
    let entry = by_user_id.entry(user_id.to_string()).or_default();
    if entry.len() < MAX_BADGES_PER_USER && !entry.iter().any(|k| k.as_ref() == badge_key.as_ref())
    {
        entry.push(Arc::clone(badge_key));
    }
}

async fn fetch_bounded_bytes(
    client: &http::TimedClientCache,
    url: &str,
    max_bytes: usize,
    provider: &str,
) -> Result<Vec<u8>, String> {
    let resp = http::send_logged(
        http::LogCategory::Cache,
        client.get(url).header("Accept", "application/json"),
    )
    .await
    .map_err(|e| format!("{provider} badges request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("{provider} badges returned {}", resp.status()));
    }

    if let Some(len) = resp.content_length()
        && len as usize > max_bytes
    {
        return Err(format!("{provider} badges payload too large ({len} bytes)"));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("{provider} badges body read failed: {e}"))?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(format!(
            "{provider} badges payload size out of bounds ({} bytes)",
            bytes.len()
        ));
    }
    Ok(bytes.to_vec())
}

// ---------------------------------------------------------------------------
// DankChat
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DankChatBadgeEntry {
    #[serde(rename = "type", default)]
    badge_type: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    users: Vec<String>,
}

pub(super) async fn fetch_dankchat_badges(
    client: &http::TimedClientCache,
) -> Result<ProviderBadgeBatch, String> {
    let bytes = fetch_bounded_bytes(
        client,
        DANKCHAT_BADGES_URL,
        MAX_STANDARD_PAYLOAD_BYTES,
        "DankChat",
    )
    .await?;
    let entries: Vec<DankChatBadgeEntry> =
        serde_json::from_slice(&bytes).map_err(|e| format!("DankChat badges JSON error: {e}"))?;

    let mut batch = ProviderBadgeBatch::default();
    for entry in entries {
        let url = entry.url.trim();
        if !is_valid_https_url(url) || entry.badge_type.trim().is_empty() {
            continue;
        }
        let key: Arc<str> = Arc::from(format!("dankchat:{}", sanitize_key_part(&entry.badge_type)));
        batch.urls.insert(key.to_string(), Arc::from(url));
        batch
            .titles
            .insert(key.to_string(), Arc::from(entry.badge_type.trim()));
        for uid in &entry.users {
            assign_user_badge(&mut batch.by_user_id, uid.trim(), &key);
        }
    }
    Ok(batch)
}

// ---------------------------------------------------------------------------
// FFZ:AP
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct FfzApSupporter {
    #[serde(default)]
    id: String,
    #[serde(default)]
    tier: u8,
}

pub(super) async fn fetch_ffzap_badges(
    client: &http::TimedClientCache,
) -> Result<ProviderBadgeBatch, String> {
    let bytes = fetch_bounded_bytes(
        client,
        FFZAP_SUPPORTERS_URL,
        MAX_STANDARD_PAYLOAD_BYTES,
        "FFZ:AP",
    )
    .await?;
    let supporters: Vec<FfzApSupporter> =
        serde_json::from_slice(&bytes).map_err(|e| format!("FFZ:AP JSON error: {e}"))?;

    let mut batch = ProviderBadgeBatch::default();
    for supporter in supporters {
        let uid = supporter.id.trim();
        if !is_valid_twitch_user_id(uid) {
            continue;
        }
        let tier = supporter.tier.clamp(1, 3);
        let key: Arc<str> = if tier >= 3 {
            Arc::from(format!("ffzap:user-{uid}"))
        } else {
            Arc::from(format!("ffzap:tier-{tier}"))
        };
        let url = if tier >= 3 {
            format!("https://api.ffzap.com/v1/user/badge/{uid}/3")
        } else {
            format!("https://api.ffzap.com/v1/user/badge/default/{tier}/3")
        };
        let title = match tier {
            3 => "FFZ:AP Helper / Tier 3 Supporter",
            2 => "FFZ:AP Tier 2 Supporter",
            _ => "FFZ:AP Supporter",
        };
        batch.urls.insert(key.to_string(), Arc::from(url));
        batch.titles.insert(key.to_string(), Arc::from(title));
        assign_user_badge(&mut batch.by_user_id, uid, &key);
    }
    Ok(batch)
}

// ---------------------------------------------------------------------------
// Chatsen
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ChatsenBadgeEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    image_url: Option<String>,
    #[serde(default)]
    users: Vec<serde_json::Value>,
}

pub(super) async fn fetch_chatsen_badges(
    client: &http::TimedClientCache,
) -> Result<ProviderBadgeBatch, String> {
    let bytes = fetch_bounded_bytes(
        client,
        CHATSEN_BADGES_URL,
        MAX_STANDARD_PAYLOAD_BYTES,
        "Chatsen",
    )
    .await?;
    let entries: Vec<ChatsenBadgeEntry> =
        serde_json::from_slice(&bytes).map_err(|e| format!("Chatsen JSON error: {e}"))?;

    let mut batch = ProviderBadgeBatch::default();
    for entry in entries {
        let Some(url) = entry
            .image
            .as_deref()
            .or(entry.image_url.as_deref())
            .or(entry.url.as_deref())
            .map(str::trim)
            .filter(|u| is_valid_https_url(u))
        else {
            continue;
        };
        let slug = if !entry.id.trim().is_empty() {
            entry.id.trim()
        } else {
            entry.name.trim()
        };
        let key: Arc<str> = Arc::from(format!("chatsen:{}", sanitize_key_part(slug)));
        let title = if !entry.name.trim().is_empty() {
            entry.name.trim()
        } else {
            "Chatsen Badge"
        };
        batch.urls.insert(key.to_string(), Arc::from(url));
        batch.titles.insert(key.to_string(), Arc::from(title));
        for user in &entry.users {
            if let Some(uid) = user.as_str() {
                assign_user_badge(&mut batch.by_user_id, uid.trim(), &key);
            } else if let Some(uid) = user.as_u64() {
                assign_user_badge(&mut batch.by_user_id, &uid.to_string(), &key);
            }
        }
    }
    Ok(batch)
}

// ---------------------------------------------------------------------------
// Bluzyrino
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct BluzyrinoPayload {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    catalog: Vec<BluzyrinoCatalogItem>,
    #[serde(default)]
    badges: Vec<BluzyrinoAssignment>,
}

#[derive(Deserialize)]
struct BluzyrinoCatalogItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    tooltip: String,
    #[serde(default)]
    image_url_1x: String,
    #[serde(default)]
    image_url_2x: String,
    #[serde(default)]
    image_url_4x: String,
}

#[derive(Deserialize)]
struct BluzyrinoAssignment {
    #[serde(default)]
    id: String,
    #[serde(default)]
    users: Vec<String>,
}

fn is_valid_bluzyrino_url(value: &str) -> bool {
    value.len() <= 2048
        && value.starts_with("https://bluzyrino-badge-registry.blu901-55.workers.dev/badges/")
        && !value.contains('#')
        && !value.contains('@')
}

pub(super) async fn fetch_bluzyrino_badges(
    client: &http::TimedClientCache,
) -> Result<ProviderBadgeBatch, String> {
    let bytes = fetch_bounded_bytes(
        client,
        BLUZYRINO_BADGES_URL,
        MAX_STANDARD_PAYLOAD_BYTES,
        "Bluzyrino",
    )
    .await?;
    let payload: BluzyrinoPayload =
        serde_json::from_slice(&bytes).map_err(|e| format!("Bluzyrino JSON error: {e}"))?;
    if payload.version != 1 || payload.catalog.len() > 128 {
        return Err("Bluzyrino badge payload failed validation".to_string());
    }

    let mut batch = ProviderBadgeBatch::default();
    let mut keys_by_id: HashMap<String, Arc<str>> = HashMap::new();
    for item in payload.catalog {
        let best_url = [
            item.image_url_4x.trim(),
            item.image_url_2x.trim(),
            item.image_url_1x.trim(),
        ]
        .into_iter()
        .find(|u| is_valid_bluzyrino_url(u));
        let Some(url) = best_url else {
            continue;
        };
        if item.id.trim().is_empty() || item.id.len() > 64 || item.tooltip.trim().is_empty() {
            continue;
        }
        let key: Arc<str> = Arc::from(format!("bluzyrino:{}", sanitize_key_part(&item.id)));
        batch.urls.insert(key.to_string(), Arc::from(url));
        batch
            .titles
            .insert(key.to_string(), Arc::from(item.tooltip.trim()));
        keys_by_id.insert(item.id, key);
    }

    let mut total_assignments = 0usize;
    for assignment in payload.badges {
        let Some(key) = keys_by_id.get(&assignment.id) else {
            continue;
        };
        for uid in &assignment.users {
            total_assignments += 1;
            if total_assignments > 50_000 {
                break;
            }
            assign_user_badge(&mut batch.by_user_id, uid.trim(), key);
        }
    }
    Ok(batch)
}

// ---------------------------------------------------------------------------
// Limerino
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct LimerinoPayload {
    #[serde(default)]
    badges: Vec<LimerinoBadgeEntry>,
    #[serde(default)]
    users: HashMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct LimerinoBadgeEntry {
    #[serde(default)]
    id: String,
    data: Option<LimerinoBadgeData>,
}

#[derive(Deserialize)]
struct LimerinoBadgeData {
    #[serde(default)]
    id: String,
    #[serde(default)]
    tooltip: String,
    host: Option<LimerinoHost>,
}

#[derive(Deserialize)]
struct LimerinoHost {
    #[serde(default)]
    url: String,
    #[serde(default)]
    files: Vec<LimerinoFile>,
}

#[derive(Deserialize)]
struct LimerinoFile {
    #[serde(default)]
    name: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
}

fn is_valid_limerino_host(url: &str) -> bool {
    url.len() <= 512
        && (url.starts_with("https://api.limerino.com/v1/badges/art/")
            || url.starts_with("https://cdn.limerino.com/v1/badges/art/"))
        && !url.contains('?')
        && !url.contains('#')
}

pub(super) async fn fetch_limerino_badges(
    client: &http::TimedClientCache,
) -> Result<ProviderBadgeBatch, String> {
    let bytes = fetch_bounded_bytes(
        client,
        LIMERINO_BADGES_URL,
        MAX_LARGE_PAYLOAD_BYTES,
        "Limerino",
    )
    .await?;
    let payload: LimerinoPayload =
        serde_json::from_slice(&bytes).map_err(|e| format!("Limerino JSON error: {e}"))?;

    let mut batch = ProviderBadgeBatch::default();
    let mut keys_by_id: HashMap<String, Arc<str>> = HashMap::new();
    for entry in payload.badges {
        let Some(data) = entry.data else {
            continue;
        };
        if entry.id.is_empty()
            || entry.id.len() > 32
            || data.id != entry.id
            || data.tooltip.trim().is_empty()
            || data.tooltip.len() > 64
        {
            continue;
        }
        let Some(host) = data.host else {
            continue;
        };
        let host_url = host.url.trim().trim_end_matches('/');
        if !is_valid_limerino_host(host_url) {
            continue;
        }
        // Pick the highest-resolution square badge file (72 > 36 > 18).
        let chosen = [72u32, 36, 18].into_iter().find_map(|target| {
            host.files
                .iter()
                .find(|f| {
                    f.width == target
                        && f.height == target
                        && f.name.len() >= 6
                        && f.name.len() <= 7
                        && !f.name.contains('/')
                        && !f.name.contains("..")
                })
                .map(|f| f.name.as_str())
        });
        let Some(file_name) = chosen else {
            continue;
        };
        let full_url = format!("{host_url}/{file_name}");
        let key: Arc<str> = Arc::from(format!("limerino:{}", sanitize_key_part(&entry.id)));
        batch.urls.insert(key.to_string(), Arc::from(full_url));
        batch
            .titles
            .insert(key.to_string(), Arc::from(data.tooltip.trim()));
        keys_by_id.insert(entry.id, key);
    }

    for (uid, badge_ids) in payload.users {
        if !is_valid_twitch_user_id(&uid) {
            continue;
        }
        for badge_id in badge_ids.iter().take(MAX_BADGES_PER_USER) {
            if let Some(key) = keys_by_id.get(badge_id) {
                assign_user_badge(&mut batch.by_user_id, &uid, key);
            }
        }
    }
    Ok(batch)
}

// ---------------------------------------------------------------------------
// JilChat
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct JilChatBadgeEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    image_url: String,
    #[serde(default)]
    users: Vec<JilChatUser>,
}

#[derive(Deserialize)]
struct JilChatUser {
    #[serde(default)]
    twitch_id: String,
}

pub(super) async fn fetch_jilchat_badges(
    client: &http::TimedClientCache,
) -> Result<ProviderBadgeBatch, String> {
    let bytes = fetch_bounded_bytes(
        client,
        JILCHAT_BADGES_URL,
        MAX_STANDARD_PAYLOAD_BYTES,
        "JilChat",
    )
    .await?;
    let entries: Vec<JilChatBadgeEntry> =
        serde_json::from_slice(&bytes).map_err(|e| format!("JilChat JSON error: {e}"))?;

    let mut batch = ProviderBadgeBatch::default();
    for entry in entries {
        let url = entry.image_url.trim();
        if entry.id.trim().is_empty()
            || entry.id.len() > 64
            || entry.name.trim().is_empty()
            || entry.name.len() > 256
            || !is_valid_https_url(url)
        {
            continue;
        }
        let slug = if !entry.slug.trim().is_empty() {
            entry.slug.trim()
        } else {
            entry.id.trim()
        };
        let key: Arc<str> = Arc::from(format!("jilchat:{}", sanitize_key_part(slug)));
        batch.urls.insert(key.to_string(), Arc::from(url));
        batch
            .titles
            .insert(key.to_string(), Arc::from(entry.name.trim()));
        for user in &entry.users {
            assign_user_badge(&mut batch.by_user_id, user.twitch_id.trim(), &key);
        }
    }
    Ok(batch)
}

// ---------------------------------------------------------------------------
// BadgeHQ
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct BadgeHqPayload {
    #[serde(default)]
    badges: Vec<BadgeHqBadge>,
    #[serde(default)]
    users: HashMap<String, BadgeHqUser>,
}

#[derive(Deserialize)]
struct BadgeHqBadge {
    #[serde(default)]
    id: String,
    #[serde(default)]
    tooltip: String,
    #[serde(default)]
    images: HashMap<String, String>,
}

#[derive(Deserialize)]
struct BadgeHqUser {
    #[serde(default)]
    badges: Vec<String>,
}

fn resolve_badgehq_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.contains('#') {
        return None;
    }
    if trimmed.starts_with("/badges/") {
        return Some(format!("{BADGEHQ_ORIGIN}{trimmed}"));
    }
    if trimmed.starts_with("https://www.badgehq.xyz/badges/") {
        return Some(trimmed.to_string());
    }
    None
}

pub(super) async fn fetch_badgehq_badges(
    client: &http::TimedClientCache,
) -> Result<ProviderBadgeBatch, String> {
    let bytes = fetch_bounded_bytes(
        client,
        BADGEHQ_BADGES_URL,
        MAX_STANDARD_PAYLOAD_BYTES,
        "BadgeHQ",
    )
    .await?;
    let payload: BadgeHqPayload =
        serde_json::from_slice(&bytes).map_err(|e| format!("BadgeHQ JSON error: {e}"))?;

    let mut batch = ProviderBadgeBatch::default();
    let mut keys_by_id: HashMap<String, Arc<str>> = HashMap::new();
    for badge in payload.badges {
        if badge.id.trim().is_empty()
            || badge.id.len() > 64
            || badge.tooltip.trim().is_empty()
            || badge.tooltip.len() > 256
        {
            continue;
        }
        let best_url = ["3x", "2x", "1x"]
            .into_iter()
            .filter_map(|scale| badge.images.get(scale))
            .find_map(|raw| resolve_badgehq_url(raw));
        let Some(url) = best_url else {
            continue;
        };
        let key: Arc<str> = Arc::from(format!("badgehq:{}", sanitize_key_part(&badge.id)));
        batch.urls.insert(key.to_string(), Arc::from(url));
        batch
            .titles
            .insert(key.to_string(), Arc::from(badge.tooltip.trim()));
        keys_by_id.insert(badge.id, key);
    }

    for (uid, user) in payload.users {
        if !is_valid_twitch_user_id(&uid) {
            continue;
        }
        for badge_id in user.badges.iter().take(MAX_BADGES_PER_USER) {
            if let Some(key) = keys_by_id.get(badge_id) {
                assign_user_badge(&mut batch.by_user_id, &uid, key);
            }
        }
    }
    Ok(batch)
}
