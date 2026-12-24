//! The cheermotes each channel accepts, from Twitch's `GET /helix/bits/cheermotes`.
//!
//! A channel's set is fetched the first time one of its rows was sent with
//! Bits. Until it arrives, and while signed out, the cheer words stay plain
//! text; the rows that wait for it are parsed again once it is here. After a
//! failed fetch, a later cheer, a reload of the channel or a sign-in asks again.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use echo_core::channel_identity::normalize_channel_key;
use echo_core::cheermote::{CHEERMOTE_EMOTE_TYPE, CheermoteSet, CheermoteTier};
use echo_core::slot::MessageSlot;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde::Deserialize;

use crate::backend::emotes::{Emote, EmoteProvider};
use crate::backend::twitch_api::{HelixAuthExt, TWITCH_HTTP_CLIENT, send_helix_idempotent};

/// How long a channel waits after a failed fetch, or one made while signed
/// out, before the next cheer asks again.
const RETRY_DELAY: Duration = Duration::from_secs(60);
const MAX_CHANNELS: usize = 64;
/// Size of a 1x cheermote image.
const BASE_SIZE: u32 = 28;

static CHEERMOTES: LazyLock<Mutex<ChannelSets>> =
    LazyLock::new(|| Mutex::new(ChannelSets::default()));
static VERSION: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
struct ChannelSets {
    channels: FxHashMap<String, ChannelSet>,
    /// Counts lookups, to tell which channel was used least recently.
    clock: u64,
}

#[derive(Default)]
struct ChannelSet {
    set: Option<Arc<CheermoteSet>>,
    loading: bool,
    retry_at: Option<Instant>,
    last_used: u64,
}

impl ChannelSets {
    fn get(&mut self, channel: &str) -> Option<Arc<CheermoteSet>> {
        self.clock += 1;
        let entry = self.channels.get_mut(channel)?;
        entry.last_used = self.clock;
        entry.set.clone()
    }

    /// Whether the caller must fetch the set of `channel`, which is then marked
    /// as loading. Making room for it drops the channel used least recently.
    fn begin_load(&mut self, channel: &str, now: Instant) -> bool {
        if let Some(entry) = self.channels.get_mut(channel) {
            if entry.loading || entry.retry_at.is_some_and(|retry_at| now < retry_at) {
                return false;
            }
            entry.loading = true;
            return true;
        }
        if self.channels.len() >= MAX_CHANNELS {
            let Some(oldest) = self
                .channels
                .iter()
                .filter(|(_, entry)| !entry.loading)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(channel, _)| channel.clone())
            else {
                return false;
            };
            self.channels.remove(&oldest);
        }
        self.channels.insert(
            channel.to_string(),
            ChannelSet {
                loading: true,
                last_used: self.clock,
                ..Default::default()
            },
        );
        true
    }

    /// Let the next load of `channel` fetch at once, however recently one
    /// failed. Returns whether the channel ever needed its set.
    fn allow_retry(&mut self, channel: &str) -> bool {
        let Some(entry) = self.channels.get_mut(channel) else {
            return false;
        };
        entry.retry_at = None;
        true
    }

    /// The channels that needed their set and never got one, which may then be
    /// fetched at once.
    fn allow_retry_without_set(&mut self) -> Vec<String> {
        self.channels
            .iter_mut()
            .filter(|(_, entry)| entry.set.is_none())
            .map(|(channel, entry)| {
                entry.retry_at = None;
                channel.clone()
            })
            .collect()
    }

    /// Store the outcome of a fetch; a failed one keeps the set the channel
    /// had. Returns whether rows can look different now.
    fn finish_load(&mut self, channel: &str, set: Option<CheermoteSet>, now: Instant) -> bool {
        let known = self.channels.values().find_map(|entry| entry.set.clone());
        // The channel may have been closed meanwhile.
        let Some(entry) = self.channels.get_mut(channel) else {
            return false;
        };
        entry.loading = false;
        let Some(mut set) = set else {
            entry.retry_at = Some(now + RETRY_DELAY);
            return false;
        };
        entry.retry_at = None;
        if entry.set.as_deref() == Some(&set) {
            return false;
        }
        if let Some(known) = known {
            set.share_prefixes(&known);
        }
        entry.set = Some(Arc::new(set));
        true
    }
}

/// Replace the cheer words in the slots of a message sent with `bits`, by the
/// set of `channel`, the channel whose emotes the message uses.
pub(crate) fn apply(slots: Vec<MessageSlot>, channel: &str, bits: u32) -> Vec<MessageSlot> {
    if bits == 0 {
        return slots;
    }
    let channel = normalize_channel_key(channel);
    if channel.is_empty() {
        return slots;
    }
    let set = CHEERMOTES.lock().get(&channel);
    match set {
        Some(set) => set.apply(slots, bits),
        None => {
            load(channel);
            slots
        }
    }
}

/// Fetch the set of `channel` again if it was ever needed, also when the last
/// fetch has only just failed.
pub(crate) fn refresh(channel: &str) {
    let channel = normalize_channel_key(channel);
    let needed = CHEERMOTES.lock().allow_retry(&channel);
    if needed {
        load(channel);
    }
}

/// Fetch the sets that rows wait for but could not be had before the sign-in.
pub(crate) fn retry_after_sign_in() {
    let waiting = CHEERMOTES.lock().allow_retry_without_set();
    for channel in waiting {
        load(channel);
    }
}

/// Drop the set of a channel that was closed.
pub(crate) fn forget_channel(channel: &str) {
    CHEERMOTES
        .lock()
        .channels
        .remove(&normalize_channel_key(channel));
}

/// Changes whenever a set arrives, so a parse that ran meanwhile can tell.
pub(crate) fn version() -> u32 {
    VERSION.load(Ordering::Acquire)
}

fn load(channel: String) {
    if crate::bench::network_lanes_suppressed()
        || crate::bench::ui_fixture::is_fixture_channel(&channel)
        || !CHEERMOTES.lock().begin_load(&channel, Instant::now())
    {
        return;
    }
    crate::backend::bridge::get_runtime().spawn(async move {
        let set = match fetch(&channel).await {
            Ok(set) => Some(set),
            Err(error) => {
                crate::log_emotes!(debug, "No cheermotes for {}: {}", channel, error);
                None
            }
        };
        let changed = CHEERMOTES.lock().finish_load(&channel, set, Instant::now());
        if changed {
            VERSION.fetch_add(1, Ordering::AcqRel);
            tokio::task::spawn_blocking(move || {
                crate::backend::irc::retokenize_cheers(&channel);
            });
        }
    });
}

async fn fetch(channel: &str) -> Result<CheermoteSet, String> {
    // Rows from the disk cache are parsed before the saved login is checked.
    crate::backend::badges::wait_for_auth_initialization_bounded().await;
    let auth = crate::backend::auth::capture_authenticated_resource_fence()
        .ok_or_else(|| "not signed in".to_string())?;
    let broadcaster_id = crate::backend::twitch_api::get_user_id_cached(channel)
        .await
        .map_err(|error| format!("channel lookup failed: {error}"))?;
    let url = format!(
        "https://api.twitch.tv/helix/bits/cheermotes?broadcaster_id={}",
        urlencoding::encode(&broadcaster_id)
    );
    let response = send_helix_idempotent(auth.access_token(), |token| {
        TWITCH_HTTP_CLIENT.get(url.clone()).helix_auth(token)
    })
    .await
    .map_err(|error| format!("request failed: {}", error.without_url()))?;
    if !response.status().is_success() {
        return Err(format!("Twitch returned {}", response.status()));
    }
    response
        .json::<CheermotesResponse>()
        .await
        .map(cheermote_set)
        .map_err(|error| format!("invalid response: {}", error.without_url()))
}

#[derive(Deserialize)]
struct CheermotesResponse {
    data: Vec<CheermoteJson>,
}

#[derive(Deserialize)]
struct CheermoteJson {
    prefix: String,
    #[serde(default)]
    tiers: Vec<TierJson>,
}

#[derive(Deserialize)]
struct TierJson {
    min_bits: u32,
    #[serde(default)]
    color: String,
    #[serde(default)]
    images: ImagesJson,
}

#[derive(Default, Deserialize)]
struct ImagesJson {
    #[serde(default)]
    dark: ThemeImagesJson,
}

/// The static images are not read: an animation that must not play shows its
/// first frame, as every other emote does.
#[derive(Default, Deserialize)]
struct ThemeImagesJson {
    #[serde(default)]
    animated: ScaledImagesJson,
}

#[derive(Default, Deserialize)]
struct ScaledImagesJson {
    #[serde(rename = "1")]
    one: Option<Arc<str>>,
    #[serde(rename = "2")]
    two: Option<Arc<str>>,
    #[serde(rename = "4")]
    four: Option<Arc<str>>,
}

fn cheermote_set(response: CheermotesResponse) -> CheermoteSet {
    let mut set = CheermoteSet::default();
    for cheermote in response.data {
        let tiers = cheermote
            .tiers
            .into_iter()
            .filter_map(|tier| cheermote_tier(&cheermote.prefix, tier))
            .collect();
        set.insert(&cheermote.prefix, tiers);
    }
    set
}

fn cheermote_tier(prefix: &str, tier: TierJson) -> Option<CheermoteTier> {
    let https = |url: Option<Arc<str>>| url.filter(|url| url.starts_with("https://"));
    let images = tier.images.dark.animated;
    let (one, two, four) = (https(images.one), https(images.two), https(images.four));
    let url = [&two, &one, &four].into_iter().flatten().next()?.clone();
    Some(CheermoteTier {
        min_bits: tier.min_bits,
        color: tier.color.into(),
        emote: Arc::new(Emote {
            // Not an emote id: nothing may look it up, or build an image URL or
            // a display rule from it.
            id: Arc::from(""),
            name: format!("{prefix}{}", tier.min_bits).into(),
            url,
            provider: EmoteProvider::Twitch,
            channel: None,
            original_name: None,
            creator_name: None,
            twitch_owner_login: None,
            twitch_owner_id: None,
            twitch_emote_type: Some(Arc::from(CHEERMOTE_EMOTE_TYPE)),
            url_1x: one,
            url_2x: two,
            url_4x: four,
            zero_width: false,
            is_animated: true,
            width: Some(BASE_SIZE),
            height: Some(BASE_SIZE),
            modifier_flags: 0,
            modifier_placement: Default::default(),
            modifier_source: Default::default(),
        }),
    })
}

/// Give `channel` a set with the prefix `Cheer`, as if it had been fetched.
#[cfg(test)]
pub(crate) fn install_test_set(channel: &str) {
    let response = serde_json::from_str(tests::RESPONSE).expect("the fixture should parse");
    let mut sets = CHEERMOTES.lock();
    sets.channels.remove(channel);
    sets.begin_load(channel, Instant::now());
    sets.finish_load(channel, Some(cheermote_set(response)), Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// Shaped like Twitch's documented example, with one tier that has no
    /// usable image.
    pub(super) const RESPONSE: &str = r##"{"data":[{
        "prefix":"Cheer",
        "tiers":[
            {"min_bits":1,"id":"1","color":"#979797","can_cheer":true,"images":{
                "dark":{"animated":{"1":"https://img.example/1/1.gif","1.5":"https://img.example/1/1.5.gif",
                    "2":"https://img.example/1/2.gif","4":"https://img.example/1/4.gif"},
                    "static":{"1":"https://img.example/1/1.png"}},
                "light":{"animated":{},"static":{}}}},
            {"min_bits":100,"id":"100","color":"#9c3ee8","images":{
                "dark":{"animated":{"1":"https://img.example/100/1.gif"}}}},
            {"min_bits":1000,"id":"1000","color":"#1db2a5","images":{
                "dark":{"animated":{"1":"http://img.example/1000/1.gif"}}}}
        ],
        "type":"global_first_party","order":1,"is_charitable":false}]}"##;

    fn parse(response: &str) -> CheermoteSet {
        cheermote_set(serde_json::from_str(response).expect("the response should parse"))
    }

    #[test]
    fn a_response_becomes_tiers_with_every_image_size() {
        let slots = parse(RESPONSE).apply(vec![MessageSlot::text("Cheer5 cheer5000")], 5005);
        let [MessageSlot::Cheermote(small), MessageSlot::Cheermote(large)] = slots.as_slice()
        else {
            panic!("expected two cheermotes, got {slots:?}");
        };
        assert_eq!(small.color.as_ref(), "#979797");
        assert_eq!(small.emote.url.as_ref(), "https://img.example/1/2.gif");
        assert_eq!(
            small.emote.url_4x.as_deref(),
            Some("https://img.example/1/4.gif")
        );
        // The tier from 1000 has no https image, so the one below stands in.
        assert_eq!(large.color.as_ref(), "#9c3ee8");
        assert_eq!(large.emote.url.as_ref(), "https://img.example/100/1.gif");
    }

    #[test]
    fn a_channel_is_fetched_once_and_retried_after_a_failure() {
        let now = Instant::now();
        let mut sets = ChannelSets::default();
        assert!(sets.begin_load("luna", now));
        assert!(!sets.begin_load("luna", now), "already loading");
        assert!(!sets.finish_load("luna", None, now));
        assert!(!sets.begin_load("luna", now), "just failed");
        assert!(sets.begin_load("luna", now + RETRY_DELAY));
        assert!(sets.finish_load("luna", Some(parse(RESPONSE)), now));
        assert!(sets.get("luna").is_some());

        assert!(sets.begin_load("luna", now), "a reload");
        assert!(!sets.finish_load("luna", Some(parse(RESPONSE)), now));
        assert!(sets.begin_load("luna", now));
        assert!(!sets.finish_load("luna", None, now));
        assert!(sets.get("luna").is_some(), "a failed reload keeps the set");

        sets.channels.remove("luna");
        assert!(!sets.finish_load("luna", Some(parse(RESPONSE)), now));
        assert!(sets.channels.is_empty(), "closed while loading");
    }

    #[test]
    fn a_reload_asks_again_right_after_a_failure() {
        let now = Instant::now();
        let mut sets = ChannelSets::default();
        assert!(!sets.allow_retry("luna"), "never needed");
        assert!(sets.begin_load("luna", now));
        assert!(!sets.finish_load("luna", None, now));
        assert!(!sets.begin_load("luna", now), "just failed");
        assert!(sets.allow_retry("luna"));
        assert!(sets.begin_load("luna", now));

        assert!(sets.allow_retry("luna"));
        assert!(!sets.begin_load("luna", now), "already loading");
    }

    #[test]
    fn a_sign_in_asks_again_for_the_channels_without_a_set() {
        let now = Instant::now();
        let mut sets = ChannelSets::default();
        for (channel, set) in [("luna", None), ("sol", Some(parse(RESPONSE)))] {
            assert!(sets.begin_load(channel, now));
            sets.finish_load(channel, set, now);
        }
        assert_eq!(sets.allow_retry_without_set(), ["luna"]);
        assert!(sets.begin_load("luna", now));
    }

    #[test]
    fn the_least_recently_used_channel_makes_room() {
        let now = Instant::now();
        let mut sets = ChannelSets::default();
        for index in 0..MAX_CHANNELS {
            let channel = format!("c{index}");
            assert!(sets.begin_load(&channel, now));
            sets.finish_load(&channel, Some(CheermoteSet::default()), now);
            sets.get(&channel);
        }
        sets.get("c0");
        assert!(sets.begin_load("new", now));
        assert_eq!(sets.channels.len(), MAX_CHANNELS);
        assert!(sets.channels.contains_key("c0"));
        assert!(!sets.channels.contains_key("c1"));
    }
}
