//! Follow date and subscription age for user cards, from the third-party
//! service api.ivr.fi.
//!
//! Twitch returns these only to a channel's moderators or broadcaster. The
//! lookup is off until the user turns it on. A request names the viewed user
//! and the channel, and nothing about the person looking.

use super::http::LogCategory;
use super::lock_utils::MutexExt;
use crate::utils::channel_input::is_valid_twitch_login;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const LOOKUP_TTL: Duration = Duration::from_secs(5 * 60);
const FAILURE_TTL: Duration = Duration::from_secs(45);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// A lookup that never reported back is retried after this long.
const LOADING_TTL: Duration = Duration::from_secs(30);
const LOOKUP_CAPACITY: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subage {
    /// RFC 3339 time, or `None` when the user does not follow the channel.
    pub followed_at: Option<String>,
    pub subscription: SubscriptionAge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubscriptionAge {
    /// The user hides their subscription.
    Hidden,
    Active {
        tier: String,
        months: u32,
    },
    Lapsed {
        months: u32,
    },
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubageLookup {
    Loading,
    Ready(Subage),
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FetchState {
    Loading,
    Ready,
    Failed,
}

struct Entry {
    state: FetchState,
    updated_at: Instant,
    /// The last answer, which stays readable while a refresh runs or fails.
    value: Option<Subage>,
}

impl Entry {
    fn is_fresh(&self) -> bool {
        let ttl = match self.state {
            FetchState::Loading => LOADING_TTL,
            FetchState::Ready => LOOKUP_TTL,
            FetchState::Failed => FAILURE_TTL,
        };
        self.updated_at.elapsed() < ttl
    }
}

/// Channel login and user login.
type Key = (String, String);

static LOOKUPS: LazyLock<Mutex<HashMap<Key, Entry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static HTTP_CLIENT: LazyLock<super::http::ClientCache> =
    LazyLock::new(|| super::http::ClientCache::new(|| super::http::timed_client(REQUEST_TIMEOUT)));

/// `None` when the pair cannot have an answer: a name Twitch does not allow, or
/// a broadcaster in their own channel.
fn lookup_key(channel: &str, user: &str) -> Option<Key> {
    let channel = channel.trim().trim_start_matches('#').to_lowercase();
    let user = user.trim().trim_start_matches('@').to_lowercase();
    (is_valid_twitch_login(&channel) && is_valid_twitch_login(&user) && channel != user)
        .then_some((channel, user))
}

/// What is known so far; `None` when nothing was looked up.
pub fn lookup(channel: &str, user: &str) -> Option<SubageLookup> {
    let key = lookup_key(channel, user)?;
    let lookups = LOOKUPS.lock_or_recover();
    let entry = lookups.get(&key)?;
    Some(match (&entry.value, entry.state) {
        (Some(value), _) => SubageLookup::Ready(value.clone()),
        (None, FetchState::Loading) => SubageLookup::Loading,
        (None, _) => SubageLookup::Failed,
    })
}

/// Look the user up in the background unless a recent answer exists. Does
/// nothing while the setting is off.
pub fn queue_lookup(channel: &str, user: &str) {
    if !super::settings::get_user_card_subage_lookup() {
        return;
    }
    let Some(key) = lookup_key(channel, user) else {
        return;
    };
    {
        let mut lookups = LOOKUPS.lock_or_recover();
        if lookups.get(&key).is_some_and(Entry::is_fresh) {
            return;
        }
        if lookups.len() >= LOOKUP_CAPACITY {
            lookups.retain(|_, entry| entry.is_fresh());
            if lookups.len() >= LOOKUP_CAPACITY {
                lookups.clear();
            }
        }
        let value = lookups.remove(&key).and_then(|entry| entry.value);
        lookups.insert(
            key.clone(),
            Entry {
                state: FetchState::Loading,
                updated_at: Instant::now(),
                value,
            },
        );
    }

    super::bridge::get_runtime().spawn(async move {
        let answer = fetch(&key).await;
        {
            let mut lookups = LOOKUPS.lock_or_recover();
            let previous = lookups.remove(&key).and_then(|entry| entry.value);
            let state = if answer.is_some() {
                FetchState::Ready
            } else {
                FetchState::Failed
            };
            lookups.insert(
                key.clone(),
                Entry {
                    state,
                    updated_at: Instant::now(),
                    value: answer.or(previous),
                },
            );
        }
        super::twitch_api::publish_user_card_metadata_update(Some(&key.0), &key.1);
    });
}

async fn fetch((channel, user): &Key) -> Option<Subage> {
    let url = format!("https://api.ivr.fi/v2/twitch/subage/{user}/{channel}");
    let response = super::http::send_logged_quiet(LogCategory::Net, HTTP_CLIENT.get(url))
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    parse(&super::http::bounded_body(response).await)
}

fn parse(body: &str) -> Option<Subage> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Answer {
        status_hidden: bool,
        followed_at: Option<String>,
        cumulative: Option<Cumulative>,
        /// Present while the subscription is active.
        meta: Option<Meta>,
    }
    #[derive(Deserialize)]
    struct Cumulative {
        #[serde(default)]
        months: u32,
    }
    #[derive(Deserialize)]
    struct Meta {
        tier: Option<String>,
    }

    let answer: Answer = serde_json::from_str(body).ok()?;
    let months = answer.cumulative.map_or(0, |total| total.months);
    let subscription = match answer.meta {
        _ if answer.status_hidden => SubscriptionAge::Hidden,
        Some(meta) => SubscriptionAge::Active {
            tier: meta.tier.unwrap_or_default(),
            months,
        },
        None if months > 0 => SubscriptionAge::Lapsed { months },
        None => SubscriptionAge::Never,
    };
    Some(Subage {
        followed_at: answer.followed_at,
        subscription,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn answers_become_follow_date_and_subscription_age() {
        let followed = Some("2020-01-02T03:04:05Z".to_string());
        for (body, expected) in [
            (
                r#"{"user":{"login":"viewer"},"statusHidden":false,"followedAt":"2020-01-02T03:04:05Z","streak":{"months":3},"cumulative":{"months":14},"meta":{"type":"paid","tier":"1","giftMeta":null}}"#,
                Some((
                    followed.clone(),
                    SubscriptionAge::Active {
                        tier: "1".to_string(),
                        months: 14,
                    },
                )),
            ),
            (
                r#"{"statusHidden":false,"followedAt":"2020-01-02T03:04:05Z","streak":null,"cumulative":{"months":5},"meta":null}"#,
                Some((followed.clone(), SubscriptionAge::Lapsed { months: 5 })),
            ),
            (
                r#"{"statusHidden":true,"followedAt":"2020-01-02T03:04:05Z","streak":null,"cumulative":null,"meta":null}"#,
                Some((followed, SubscriptionAge::Hidden)),
            ),
            (
                r#"{"statusHidden":false,"followedAt":null,"streak":null,"cumulative":null,"meta":null}"#,
                Some((None, SubscriptionAge::Never)),
            ),
            (r#"{"statusCode":404,"error":"Not Found"}"#, None),
            ("<unreadable body: timed out>", None),
        ] {
            let parsed = parse(body).map(|age| (age.followed_at, age.subscription));
            assert_eq!(parsed, expected, "{body}");
        }
    }

    #[test]
    fn only_valid_login_pairs_are_looked_up() {
        assert_eq!(
            lookup_key("#SomeChannel", "@Viewer_1"),
            Some(("somechannel".to_string(), "viewer_1".to_string()))
        );
        for (channel, user) in [
            ("channel", "channel"),
            ("channel", "a/b"),
            ("channel", "../users"),
            ("", "viewer"),
            ("channel", ""),
        ] {
            assert_eq!(lookup_key(channel, user), None, "{channel} {user}");
        }
    }

    #[test]
    fn nothing_is_looked_up_while_the_setting_is_off() {
        assert!(!crate::backend::settings::AppSettings::default().user_card_subage_lookup);
        queue_lookup("subage_channel", "subage_viewer");
        assert_eq!(lookup("subage_channel", "subage_viewer"), None);
    }
}
