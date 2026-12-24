//! Twitch pinned-chat retrieval.
//!
//! Twitch exposes at most one moderator-pinned message per channel through
//! `GET /helix/chat/pins`.  This module keeps a small, account-fenced cache so
//! rendering a split never performs Helix work or repeatedly probes a missing
//! moderator scope. `commands/helix.rs` sends pin changes and then calls
//! [`reload`].

use crate::backend::lock_utils::MutexExt;
use crate::backend::twitch_api::{HelixAuthExt, TWITCH_HTTP_CLIENT, send_helix_idempotent};
use dashmap::DashMap;
use serde::Deserialize;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const SUCCESS_TTL: Duration = Duration::from_secs(60);
const FAILURE_BACKOFF: Duration = Duration::from_secs(5 * 60);
const TRANSIENT_BACKOFF: Duration = Duration::from_secs(45);
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_CACHED_CHANNELS: usize = 256;
const MAX_IN_FLIGHT_REFRESHES: usize = 8;
const MAX_PENDING_REFRESHES: usize = MAX_CACHED_CHANNELS;

/// A moderator-pinned Twitch chat message suitable for a compact chat header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedChatMessage {
    pub message_id: String,
    pub sender_login: String,
    pub sender_name: String,
    pub text: String,
    pub ends_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone)]
struct CachedPinnedChat {
    auth_generation: u64,
    message: Option<Arc<PinnedChatMessage>>,
    /// When the request behind `message` started. An older request that
    /// finishes later does not replace it.
    requested_at: Instant,
    refresh_after: Instant,
}

static PINNED_CHAT_CACHE: LazyLock<DashMap<String, CachedPinnedChat>> = LazyLock::new(DashMap::new);
static PINNED_CHAT_REFRESHES: LazyLock<Mutex<PinnedChatRefreshQueue>> =
    LazyLock::new(|| Mutex::new(PinnedChatRefreshQueue::default()));
static PINNED_CHAT_VERSION: AtomicU64 = AtomicU64::new(0);
static PINNED_CHAT_AUTH_GENERATION: AtomicU64 = AtomicU64::new(u64::MAX);

type PinnedChatRefreshKey = (u64, String);

/// The cache is bounded, so the refresh scheduler must remain bounded too.
/// Pending entries retain only an account generation and normalized channel;
/// the current credential resource is recaptured when a slot becomes free.
#[derive(Default)]
struct PinnedChatRefreshQueue {
    in_flight: HashSet<PinnedChatRefreshKey>,
    pending: VecDeque<PinnedChatRefreshKey>,
    pending_keys: HashSet<PinnedChatRefreshKey>,
}

impl PinnedChatRefreshQueue {
    fn discard_stale_pending(&mut self, auth_generation: u64) {
        self.pending
            .retain(|(generation, _)| *generation == auth_generation);
        self.pending_keys
            .retain(|(generation, _)| *generation == auth_generation);
    }

    fn reserve_or_queue(&mut self, key: PinnedChatRefreshKey) -> bool {
        self.discard_stale_pending(key.0);
        if self.in_flight.contains(&key) || self.pending_keys.contains(&key) {
            return false;
        }

        if self.in_flight.len() < MAX_IN_FLIGHT_REFRESHES {
            self.in_flight.insert(key);
            return true;
        }

        if self.pending.len() < MAX_PENDING_REFRESHES {
            self.pending_keys.insert(key.clone());
            self.pending.push_back(key);
        }
        false
    }

    fn release_and_promote(
        &mut self,
        completed: PinnedChatRefreshKey,
    ) -> Option<PinnedChatRefreshKey> {
        self.in_flight.remove(&completed);
        let auth_generation = crate::backend::auth::credential_generation();
        self.discard_stale_pending(auth_generation);

        while let Some(key) = self.pending.pop_front() {
            self.pending_keys.remove(&key);
            if key.0 != auth_generation {
                continue;
            }
            self.in_flight.insert(key.clone());
            return Some(key);
        }
        None
    }
}

#[derive(Deserialize)]
struct HelixPinnedChatResponse {
    #[serde(default)]
    data: Vec<HelixPinnedChatMessage>,
}

#[derive(Deserialize)]
struct HelixPinnedChatMessage {
    #[serde(default)]
    message_id: String,
    #[serde(default)]
    sender_user_login: String,
    #[serde(default)]
    sender_user_name: String,
    /// Null when Twitch no longer has the message's content.
    #[serde(default)]
    message: Option<HelixPinnedChatBody>,
    #[serde(default)]
    ends_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
}

#[derive(Default, Deserialize)]
struct HelixPinnedChatBody {
    #[serde(default)]
    text: String,
}

/// Version of the visible pin cache. Retained split headers use this to avoid
/// re-rendering for unrelated backend traffic while still waking when a pin
/// changes.
pub fn version() -> u64 {
    let auth_generation = crate::backend::auth::credential_generation();
    let observed_generation = PINNED_CHAT_AUTH_GENERATION.swap(auth_generation, Ordering::AcqRel);
    if observed_generation != auth_generation {
        PINNED_CHAT_VERSION.fetch_add(1, Ordering::AcqRel) + 1
    } else {
        PINNED_CHAT_VERSION.load(Ordering::Acquire)
    }
}

/// Return the last-good pinned message for a channel without blocking.
pub fn get_cached(channel: &str) -> Option<Arc<PinnedChatMessage>> {
    let channel = normalize_channel(channel)?;
    let auth_generation = crate::backend::auth::credential_generation();
    PINNED_CHAT_CACHE
        .get(&channel)
        .filter(|entry| entry.auth_generation == auth_generation)
        .and_then(|entry| entry.message.clone())
}

/// Queue an account-fenced refresh if the channel's cached result has expired.
///
/// Anonymous or unauthenticated sessions intentionally do nothing. A 401/403
/// is cached as a quiet absence for a longer backoff; viewing chat must not
/// produce error toasts or repeatedly probe unavailable moderation authority.
pub fn queue_refresh(channel: &str) {
    if crate::bench::ui_fixture::is_enabled() {
        return;
    }
    let Some(channel) = normalize_channel(channel) else {
        return;
    };
    if crate::backend::whispers::is_whispers_channel(&channel) {
        return;
    }
    let Some(resource) = crate::backend::auth::capture_authenticated_user_resource() else {
        return;
    };
    let auth_generation = resource.generation();

    if !refresh_is_due(&channel, auth_generation) {
        return;
    }
    let key = (auth_generation, channel.clone());
    if !PINNED_CHAT_REFRESHES
        .lock_or_recover()
        .reserve_or_queue(key)
    {
        return;
    }

    spawn_refresh(channel, resource);
}

fn refresh_is_due(channel: &str, auth_generation: u64) -> bool {
    let now = Instant::now();
    !PINNED_CHAT_CACHE
        .get(channel)
        .is_some_and(|entry| entry.auth_generation == auth_generation && now < entry.refresh_after)
}

/// Load the channel's pin now, whatever the cache holds, after Echo changed it.
pub fn reload(channel: &str) {
    let Some(channel) = normalize_channel(channel) else {
        return;
    };
    let Some(resource) = crate::backend::auth::capture_authenticated_user_resource() else {
        return;
    };
    crate::backend::bridge::RUNTIME.spawn(load_and_publish(channel, resource));
}

/// Ask Twitch for the channel's pin, bypassing the cache. An expired session is
/// renewed, which makes `resource` stale: see `AuthenticatedUserResource::renewed`.
pub(crate) async fn fetch_current(
    channel: &str,
    resource: &crate::backend::auth::AuthenticatedUserResource,
) -> Result<Option<PinnedChatMessage>, String> {
    let channel = normalize_channel(channel).ok_or("No channel is selected.")?;
    let pinned = async {
        let broadcaster_id = broadcaster_id(&channel, resource).await?;
        let response = send_helix_idempotent(&resource.access_token, |token| {
            pin_request(&broadcaster_id, &resource.user_id, token)
        })
        .await;
        read_pin(response).await
    };
    pinned.await.map_err(current_pin_error)
}

/// Why the user's own request for the current pin failed.
fn current_pin_error(error: PinnedChatFetchError) -> String {
    let reason = match error {
        PinnedChatFetchError::Rejected {
            status: reqwest::StatusCode::FORBIDDEN,
            ..
        } => return "Only the broadcaster and moderators can see the pinned message.".to_string(),
        PinnedChatFetchError::Rejected { status, body } => {
            match crate::backend::auth::missing_scope_advice(status.as_u16(), &body) {
                Some(advice) => advice.to_string(),
                None => format!("Twitch did not accept this login ({status}): {body}"),
            }
        }
        PinnedChatFetchError::Transient(error) => error,
    };
    format!("Could not load the pinned message: {reason}")
}

fn spawn_refresh(channel: String, resource: crate::backend::auth::AuthenticatedUserResource) {
    let auth_generation = resource.generation();
    crate::backend::bridge::RUNTIME.spawn(async move {
        let _in_flight = PinnedChatInFlightGuard((auth_generation, channel.clone()));
        load_and_publish(channel, resource).await;
    });
}

async fn broadcaster_id(
    channel: &str,
    resource: &crate::backend::auth::AuthenticatedUserResource,
) -> Result<String, PinnedChatFetchError> {
    if let Some(id) = crate::backend::twitch_api::get_cached_channel_id(channel) {
        return Ok(id);
    }
    let id = crate::backend::twitch_api::get_user_id_helix(channel, &resource.access_token)
        .await
        .map_err(|error| {
            PinnedChatFetchError::Transient(format!("channel lookup failed: {error}"))
        })?;
    crate::backend::twitch_api::cache_channel_id(channel, &id);
    Ok(id)
}

/// The background load. It is sent once and without the request log: most
/// viewers are not moderators, so a rejection is the ordinary answer here.
async fn fetch_channel_pin(
    channel: &str,
    resource: &crate::backend::auth::AuthenticatedUserResource,
) -> Result<Option<PinnedChatMessage>, PinnedChatFetchError> {
    let broadcaster_id = broadcaster_id(channel, resource).await?;
    let response = pin_request(&broadcaster_id, &resource.user_id, &resource.access_token)
        .send()
        .await;
    read_pin(response).await
}

async fn load_and_publish(
    channel: String,
    resource: crate::backend::auth::AuthenticatedUserResource,
) {
    if !resource.is_current() {
        return;
    }
    let auth_generation = resource.generation();
    let requested_at = Instant::now();
    let outcome = fetch_channel_pin(&channel, &resource).await;
    let backoff = match &outcome {
        Ok(_) => SUCCESS_TTL,
        Err(PinnedChatFetchError::Rejected { .. }) => FAILURE_BACKOFF,
        Err(PinnedChatFetchError::Transient(error)) => {
            crate::log_net!(debug, "Pinned chat refresh failed for {channel}: {error}");
            TRANSIENT_BACKOFF
        }
    };

    let published = resource.commit_if_current(|| {
        let cached = PINNED_CHAT_CACHE
            .get(&channel)
            .filter(|entry| entry.auth_generation == auth_generation)
            .map(|entry| entry.value().clone());
        if cached
            .as_ref()
            .is_some_and(|entry| entry.requested_at > requested_at)
        {
            return false;
        }
        let previous = cached.as_ref().and_then(|entry| entry.message.clone());
        let message = match outcome {
            Ok(message) => message.map(Arc::new),
            Err(PinnedChatFetchError::Rejected { .. }) => None,
            Err(PinnedChatFetchError::Transient(_)) => previous,
        };
        let changed = cached.is_none_or(|entry| entry.message != message);
        PINNED_CHAT_CACHE.insert(
            channel.clone(),
            CachedPinnedChat {
                auth_generation,
                message,
                requested_at,
                refresh_after: Instant::now() + backoff,
            },
        );
        trim_cache();
        changed
    });
    if published == Some(true) {
        PINNED_CHAT_VERSION.fetch_add(1, Ordering::AcqRel);
        crate::managers::frame_rate_controller::record_activity();
        crate::managers::frame_rate_controller::wakeup();
    }
}

struct PinnedChatInFlightGuard(PinnedChatRefreshKey);

impl Drop for PinnedChatInFlightGuard {
    fn drop(&mut self) {
        let mut completed = Some(self.0.clone());
        while let Some(next) = completed.take().and_then(|key| {
            PINNED_CHAT_REFRESHES
                .lock_or_recover()
                .release_and_promote(key)
        }) {
            let Some(resource) = crate::backend::auth::capture_authenticated_user_resource() else {
                completed = Some(next);
                continue;
            };
            if resource.generation() != next.0 || !refresh_is_due(&next.1, next.0) {
                completed = Some(next);
                continue;
            }

            spawn_refresh(next.1, resource);
            break;
        }
    }
}

fn normalize_channel(channel: &str) -> Option<String> {
    let channel = echo_core::channel_identity::normalize_channel_key(channel.trim());
    (!channel.is_empty()).then_some(channel)
}

fn trim_cache() {
    if PINNED_CHAT_CACHE.len() <= MAX_CACHED_CHANNELS {
        return;
    }
    let stale_key = PINNED_CHAT_CACHE
        .iter()
        .min_by_key(|entry| entry.refresh_after)
        .map(|entry| entry.key().clone());
    if let Some(key) = stale_key {
        PINNED_CHAT_CACHE.remove(&key);
    }
}

enum PinnedChatFetchError {
    /// A 401 or 403, with Twitch's explanation.
    Rejected {
        status: reqwest::StatusCode,
        body: String,
    },
    Transient(String),
}

fn pin_request(
    broadcaster_id: &str,
    moderator_id: &str,
    access_token: &str,
) -> reqwest::RequestBuilder {
    TWITCH_HTTP_CLIENT
        .get(format!(
            "https://api.twitch.tv/helix/chat/pins?broadcaster_id={}&moderator_id={}",
            urlencoding::encode(broadcaster_id),
            urlencoding::encode(moderator_id),
        ))
        .helix_auth(access_token)
}

async fn read_pin(
    response: reqwest::Result<reqwest::Response>,
) -> Result<Option<PinnedChatMessage>, PinnedChatFetchError> {
    let response = response.map_err(|error| {
        PinnedChatFetchError::Transient(format!(
            "request failed: {}",
            crate::backend::http::error_kind(&error)
        ))
    })?;
    let status = response.status();
    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        let body = crate::backend::http::error_body(response).await;
        return Err(PinnedChatFetchError::Rejected { status, body });
    }
    if !status.is_success() {
        return Err(PinnedChatFetchError::Transient(format!(
            "Twitch returned {status}"
        )));
    }

    let payload: HelixPinnedChatResponse = read_bounded_json(response).await?;
    Ok(payload.data.into_iter().next().and_then(pinned_message))
}

fn pinned_message(message: HelixPinnedChatMessage) -> Option<PinnedChatMessage> {
    let message_id = message.message_id.trim().to_string();
    if message_id.is_empty() {
        return None;
    }
    let sender_login = message.sender_user_login.trim().to_string();
    let sender_name = message.sender_user_name.trim().to_string();
    Some(PinnedChatMessage {
        message_id,
        sender_name: if sender_name.is_empty() {
            sender_login.clone()
        } else {
            sender_name
        },
        sender_login,
        text: message.message.unwrap_or_default().text.trim().to_string(),
        ends_at: message.ends_at.filter(|value| !value.trim().is_empty()),
        updated_at: message.updated_at.filter(|value| !value.trim().is_empty()),
    })
}

async fn read_bounded_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
) -> Result<T, PinnedChatFetchError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(PinnedChatFetchError::Transient(format!(
            "response exceeded {} KiB",
            MAX_RESPONSE_BYTES / 1024
        )));
    }

    let mut body = Vec::with_capacity(
        response
            .content_length()
            .and_then(|length| usize::try_from(length).ok())
            .unwrap_or_default()
            .min(MAX_RESPONSE_BYTES),
    );
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| PinnedChatFetchError::Transient(format!("body read failed: {error}")))?
    {
        if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
            return Err(PinnedChatFetchError::Transient(format!(
                "response exceeded {} KiB",
                MAX_RESPONSE_BYTES / 1024
            )));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map_err(|error| PinnedChatFetchError::Transient(format!("invalid response: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn pinned(message: serde_json::Value) -> PinnedChatMessage {
        let payload = serde_json::json!({ "data": [{
            "message_id": "m1",
            "broadcaster_id": "1",
            "sender_user_id": "2",
            "sender_user_login": "alice",
            "sender_user_name": "Alice",
            "pinned_by_user_id": "3",
            "message": message,
            "starts_at": "2026-12-01T00:00:00Z",
            "ends_at": null,
            "updated_at": "2026-12-01T00:00:00Z",
        }]});
        let response: HelixPinnedChatResponse =
            serde_json::from_value(payload).expect("valid payload");
        response
            .data
            .into_iter()
            .next()
            .and_then(pinned_message)
            .expect("a pin")
    }

    #[test]
    fn a_pin_keeps_its_sender_and_survives_missing_content() {
        let pin = pinned(serde_json::json!({ "text": "read the rules", "fragments": [] }));
        assert_eq!(pin.sender_login, "alice");
        assert_eq!(pin.sender_name, "Alice");
        assert_eq!(pin.text, "read the rules");
        assert_eq!(pin.ends_at, None);
        assert_eq!(pinned(serde_json::Value::Null).text, "");
    }

    #[test]
    fn only_a_forbidden_lookup_is_reported_as_missing_moderator_rights() {
        let rejected = |status, body: &str| {
            current_pin_error(PinnedChatFetchError::Rejected {
                status,
                body: body.to_string(),
            })
        };
        let role = rejected(reqwest::StatusCode::FORBIDDEN, "");
        assert!(role.contains("moderators"));

        let expired = rejected(reqwest::StatusCode::UNAUTHORIZED, "Invalid OAuth token");
        assert!(!expired.contains("moderators"));
        assert!(expired.contains("Invalid OAuth token"));

        let scope = rejected(
            reqwest::StatusCode::UNAUTHORIZED,
            "Missing scope: moderator:manage:chat_messages",
        );
        assert!(!scope.contains("moderators"));
        assert!(scope.contains("sign back in"));
    }
}
