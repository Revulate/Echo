//! Loading the third-party global badges, each provider on its own: one that
//! is slow or down does not hold back or drop what the others provide.

use super::external_providers::{self, ProviderBadgeBatch};
use super::{
    ExternalBadgeProvider, TWITCH_BADGE_CACHE, TwitchBadgeCache, external_badge_provider_for_key,
    ingest_bttv_badges, ingest_ffz_badges, notify_all_badge_decorations_changed,
};
use crate::backend::lock_utils::MutexExt;
use crate::backend::settings;
use dashmap::DashMap;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a load waits for every provider before it publishes the ones that
/// answered. Each publication rebuilds the chat rows, so the rest follow
/// together instead of one by one.
const EARLY_PUBLISH_AFTER: Duration = Duration::from_secs(1);
/// Waits before a failed provider is asked again; the last one repeats.
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(10 * 60),
    Duration::from_secs(30 * 60),
];
/// One retry loop serves every failed provider.
static RETRY_RUNNING: AtomicBool = AtomicBool::new(false);

/// A host that serves global badge assignments, in the order their badges
/// follow a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum ExternalSource {
    Ffz,
    Bttv,
    DankChat,
    FfzAp,
    Chatsen,
    Bluzyrino,
    Limerino,
    JilChat,
    BadgeHq,
}

#[derive(Default)]
struct SourceState {
    loading: bool,
    /// The last load failed, and none has succeeded since.
    failed: bool,
    fetched_at: Option<Instant>,
}

/// What has been loaded from which provider. The badges themselves live only
/// in the cache's lookup maps.
#[derive(Default)]
pub(super) struct ExternalSources(Mutex<HashMap<ExternalSource, SourceState>>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Claim {
    /// Providers not loaded yet, or longer ago than the cache lifetime.
    Due,
    /// Providers whose last load failed.
    Failed,
}

impl ExternalSource {
    const ALL: [Self; 9] = [
        Self::Ffz,
        Self::Bttv,
        Self::DankChat,
        Self::FfzAp,
        Self::Chatsen,
        Self::Bluzyrino,
        Self::Limerino,
        Self::JilChat,
        Self::BadgeHq,
    ];

    fn is_enabled(self) -> bool {
        match self {
            Self::Ffz => settings::get_show_ffz_badges() || settings::get_show_ffz_bot_badges(),
            Self::Bttv => settings::get_show_bttv_badges(),
            Self::DankChat => settings::get_show_dankchat_badges(),
            Self::FfzAp => settings::get_show_ffzap_badges(),
            Self::Chatsen => settings::get_show_chatsen_badges(),
            Self::Bluzyrino => settings::get_show_bluzyrino_badges(),
            Self::Limerino => settings::get_show_limerino_badges(),
            Self::JilChat => settings::get_show_jilchat_badges(),
            Self::BadgeHq => settings::get_show_badgehq_badges(),
        }
    }

    /// The provider a badge key came from. `None` for BTTV Pro, which is
    /// looked up per user and not part of any provider's list.
    fn of_key(badge_key: &str) -> Option<Self> {
        Some(match external_badge_provider_for_key(badge_key)? {
            ExternalBadgeProvider::Ffz | ExternalBadgeProvider::FfzBot => Self::Ffz,
            ExternalBadgeProvider::Bttv => Self::Bttv,
            ExternalBadgeProvider::BttvPro => return None,
            ExternalBadgeProvider::DankChat => Self::DankChat,
            ExternalBadgeProvider::FfzAp => Self::FfzAp,
            ExternalBadgeProvider::Chatsen => Self::Chatsen,
            ExternalBadgeProvider::Bluzyrino => Self::Bluzyrino,
            ExternalBadgeProvider::Limerino => Self::Limerino,
            ExternalBadgeProvider::JilChat => Self::JilChat,
            ExternalBadgeProvider::BadgeHq => Self::BadgeHq,
        })
    }

    async fn fetch(self, cache: &TwitchBadgeCache) -> Result<ProviderBadgeBatch, String> {
        let client = &cache.client;
        match self {
            Self::Ffz => cache.fetch_ffz_badges().await.map(ingest_ffz_badges),
            Self::Bttv => cache.fetch_bttv_badges().await.map(ingest_bttv_badges),
            Self::DankChat => external_providers::fetch_dankchat_badges(client).await,
            Self::FfzAp => external_providers::fetch_ffzap_badges(client).await,
            Self::Chatsen => external_providers::fetch_chatsen_badges(client).await,
            Self::Bluzyrino => external_providers::fetch_bluzyrino_badges(client).await,
            Self::Limerino => external_providers::fetch_limerino_badges(client).await,
            Self::JilChat => external_providers::fetch_jilchat_badges(client).await,
            Self::BadgeHq => external_providers::fetch_badgehq_badges(client).await,
        }
    }
}

impl ExternalSources {
    /// Take the providers of `enabled` that `claim` asks for and that no other
    /// load is fetching. Each must be reported to [`Self::finish`].
    fn claim(
        &self,
        claim: Claim,
        enabled: impl IntoIterator<Item = ExternalSource>,
        ttl: Duration,
    ) -> Vec<ExternalSource> {
        let mut states = self.0.lock_or_recover();
        enabled
            .into_iter()
            .filter(|source| {
                let state = states.entry(*source).or_default();
                let wanted = match claim {
                    Claim::Due => state.fetched_at.is_none_or(|at| at.elapsed() >= ttl),
                    Claim::Failed => state.failed,
                };
                let claimed = wanted && !state.loading;
                state.loading |= claimed;
                claimed
            })
            .collect()
    }

    fn finish(&self, source: ExternalSource, loaded: bool) {
        let mut states = self.0.lock_or_recover();
        let state = states.entry(source).or_default();
        state.loading = false;
        state.failed = !loaded;
        if loaded {
            state.fetched_at = Some(Instant::now());
        }
    }

    fn any_failed(&self, enabled: impl IntoIterator<Item = ExternalSource>) -> bool {
        let states = self.0.lock_or_recover();
        enabled
            .into_iter()
            .any(|source| states.get(&source).is_some_and(|state| state.failed))
    }
}

fn enabled_sources() -> impl Iterator<Item = ExternalSource> {
    ExternalSource::ALL
        .into_iter()
        .filter(|source| source.is_enabled())
}

/// Load the badges of the enabled third-party providers that are not loaded
/// yet, in the background: at startup, and when a provider is switched on.
/// Providers that fail are asked again later.
pub fn request_external_badge_refresh() {
    crate::backend::bridge::RUNTIME.spawn(async {
        TWITCH_BADGE_CACHE.load_external_badges(Claim::Due).await;
        ensure_retry_loop();
    });
}

fn ensure_retry_loop() {
    let sources = &TWITCH_BADGE_CACHE.external_sources;
    if !sources.any_failed(enabled_sources()) || RETRY_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::backend::bridge::RUNTIME.spawn(async move {
        let mut delays = RETRY_DELAYS.into_iter();
        let mut delay = Duration::ZERO;
        while sources.any_failed(enabled_sources()) {
            delay = delays.next().unwrap_or(delay);
            tokio::time::sleep(delay).await;
            if crate::backend::is_shutdown_started() {
                return;
            }
            TWITCH_BADGE_CACHE.load_external_badges(Claim::Failed).await;
        }
        RETRY_RUNNING.store(false, Ordering::Release);
        // A load that failed since the last check saw this loop as running.
        ensure_retry_loop();
    });
}

impl TwitchBadgeCache {
    async fn load_external_badges(&self, claim: Claim) {
        let claimed = self
            .external_sources
            .claim(claim, enabled_sources(), self.ttl);
        let fetches = claimed
            .into_iter()
            .map(|source| async move { (source, source.fetch(self).await) })
            .collect::<FuturesUnordered<_>>();
        self.publish_as_loaded(fetches, || notify_all_badge_decorations_changed())
            .await;
    }

    /// Publish what `fetches` return: once when all are done, or what is there
    /// after [`EARLY_PUBLISH_AFTER`] and the rest at the end. `on_change` runs
    /// after each publication that changed a badge.
    async fn publish_as_loaded(
        &self,
        mut fetches: impl futures_util::Stream<
            Item = (ExternalSource, Result<ProviderBadgeBatch, String>),
        > + Unpin,
        on_change: impl Fn(),
    ) {
        let early = tokio::time::sleep(EARLY_PUBLISH_AFTER);
        tokio::pin!(early);
        let mut early_done = false;
        let mut loaded = Vec::new();
        loop {
            tokio::select! {
                fetched = fetches.next() => match fetched {
                    Some((source, Ok(batch))) => {
                        self.external_sources.finish(source, true);
                        loaded.push((source, batch));
                    }
                    Some((source, Err(error))) => {
                        self.external_sources.finish(source, false);
                        crate::log_cache!(warn, "External badge provider failed: {}", error);
                    }
                    None => break,
                },
                () = &mut early, if !early_done => {
                    early_done = true;
                    if self.publish_external_badges(std::mem::take(&mut loaded)) {
                        on_change();
                    }
                }
            }
        }
        if self.publish_external_badges(loaded) {
            on_change();
        }
    }

    /// Replace everything the providers in `loaded` published before with
    /// their new badges. Badges of other providers, and BTTV Pro, stay as they
    /// are. Returns whether anything a row shows changed.
    fn publish_external_badges(
        &self,
        mut loaded: Vec<(ExternalSource, ProviderBadgeBatch)>,
    ) -> bool {
        if loaded.is_empty() {
            return false;
        }
        loaded.sort_by_key(|(source, _)| *source);
        let refreshed: SmallVec<[ExternalSource; 9]> =
            loaded.iter().map(|(source, _)| *source).collect();
        let mut merged = ProviderBadgeBatch::default();
        for (_, batch) in loaded {
            merged.urls.extend(batch.urls);
            merged.titles.extend(batch.titles);
            merged.ffz_keys_by_id.extend(batch.ffz_keys_by_id);
            for (assignments, added) in [
                (&mut merged.by_login, batch.by_login),
                (&mut merged.by_user_id, batch.by_user_id),
            ] {
                for (user, keys) in added {
                    push_unique_keys(assignments.entry(user).or_default(), keys);
                }
            }
        }

        let mut changed = replace_values(&self.external_badge_urls, merged.urls, &refreshed);
        changed |= replace_values(&self.external_badge_titles, merged.titles, &refreshed);
        changed |= replace_assignments(&self.external_by_login, merged.by_login, &refreshed);
        changed |= replace_assignments(&self.external_by_user_id, merged.by_user_id, &refreshed);
        if refreshed.contains(&ExternalSource::Ffz) {
            self.ffz_badge_keys_by_id
                .retain(|badge_id, _| merged.ffz_keys_by_id.contains_key(badge_id));
            for (badge_id, badge_key) in merged.ffz_keys_by_id {
                let previous = self
                    .ffz_badge_keys_by_id
                    .insert(badge_id, Arc::clone(&badge_key));
                changed |= previous.is_none_or(|previous| previous != badge_key);
            }
        }
        crate::log_cache!(
            info,
            "Loaded external badges: providers={:?}, login_users={}, id_users={}, badges={}",
            refreshed,
            self.external_by_login.len(),
            self.external_by_user_id.len(),
            self.external_badge_urls.len()
        );
        changed
    }
}

fn is_refreshed(badge_key: &str, refreshed: &[ExternalSource]) -> bool {
    ExternalSource::of_key(badge_key).is_some_and(|source| refreshed.contains(&source))
}

fn push_unique_keys(keys: &mut SmallVec<[Arc<str>; 2]>, added: impl IntoIterator<Item = Arc<str>>) {
    for key in added {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
}

/// Make `next` the only entries of the `refreshed` providers in `map`, which
/// is keyed by badge. Returns whether that changed anything.
fn replace_values(
    map: &DashMap<String, Arc<str>>,
    next: HashMap<String, Arc<str>>,
    refreshed: &[ExternalSource],
) -> bool {
    let mut changed = false;
    map.retain(|key, _| {
        let keep = next.contains_key(key) || !is_refreshed(key, refreshed);
        changed |= !keep;
        keep
    });
    for (key, value) in next {
        let current = map.get(&key).is_some_and(|current| *current == value);
        if !current {
            map.insert(key, value);
            changed = true;
        }
    }
    changed
}

/// Make `next` the only badges users have from the `refreshed` providers, and
/// keep each user's badges in provider order. Returns whether that changed
/// anything.
fn replace_assignments(
    map: &DashMap<String, SmallVec<[Arc<str>; 2]>>,
    mut next: HashMap<String, SmallVec<[Arc<str>; 2]>>,
    refreshed: &[ExternalSource],
) -> bool {
    let mut changed = false;
    let mut replace = |keys: &mut SmallVec<[Arc<str>; 2]>, added: SmallVec<[Arc<str>; 2]>| {
        let mut merged: SmallVec<[Arc<str>; 2]> = keys
            .iter()
            .filter(|key| !is_refreshed(key, refreshed))
            .cloned()
            .collect();
        push_unique_keys(&mut merged, added);
        // BTTV Pro has no provider of its own and goes last.
        merged.sort_by_key(|key| {
            let source = ExternalSource::of_key(key);
            (source.is_none(), source)
        });
        if merged != *keys {
            changed = true;
            *keys = merged;
        }
    };
    map.retain(|user, keys| {
        replace(keys, next.remove(user).unwrap_or_default());
        !keys.is_empty()
    });
    for (user, added) in next {
        replace(&mut map.entry(user).or_default(), added);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const TTL: Duration = Duration::from_secs(60 * 60);

    fn batch(assignments: &[(&str, &str)]) -> ProviderBadgeBatch {
        let mut batch = ProviderBadgeBatch::default();
        for (user_id, key) in assignments {
            let key: Arc<str> = Arc::from(*key);
            batch
                .urls
                .insert(key.to_string(), Arc::from("https://badge"));
            batch
                .by_user_id
                .entry(user_id.to_string())
                .or_default()
                .push(key);
        }
        batch
    }

    fn badges(cache: &TwitchBadgeCache, user_id: &str) -> Vec<String> {
        cache.get_external_badge_keys_for_user_sync("channel", "viewer", Some(user_id))
    }

    #[test]
    fn publishing_one_provider_leaves_the_others_alone() {
        use ExternalSource::{Chatsen, DankChat, Ffz};
        let cache = TwitchBadgeCache::new();
        assert!(cache.publish_external_badges(vec![
            (Chatsen, batch(&[("1", "chatsen:dev")])),
            (Ffz, batch(&[("1", "ffz:supporter"), ("2", "ffz-bot:bot")])),
        ]));
        assert_eq!(badges(&cache, "1"), ["ffz:supporter", "chatsen:dev"]);

        // The same badges again are no change.
        assert!(!cache.publish_external_badges(vec![(Chatsen, batch(&[("1", "chatsen:dev")]))]));
        assert!(!cache.publish_external_badges(Vec::new()));

        // A late provider's badges go to their place in the order.
        assert!(cache.publish_external_badges(vec![(DankChat, batch(&[("1", "dankchat:dev")]))]));
        assert_eq!(
            badges(&cache, "1"),
            ["ffz:supporter", "dankchat:dev", "chatsen:dev"]
        );

        // A refresh removes only what its own provider no longer lists.
        assert!(cache.publish_external_badges(vec![(Ffz, batch(&[("3", "ffz:supporter")]))]));
        assert_eq!(badges(&cache, "1"), ["dankchat:dev", "chatsen:dev"]);
        assert!(badges(&cache, "2").is_empty());
        assert!(!cache.external_by_user_id.contains_key("2"));
        assert!(!cache.external_badge_urls.contains_key("ffz-bot:bot"));
        assert!(cache.external_badge_urls.contains_key("chatsen:dev"));
    }

    #[test]
    fn a_looked_up_bttv_pro_badge_survives_a_bttv_refresh() {
        let cache = TwitchBadgeCache::new();
        let pro = super::super::BTTV_PRO_BADGE_KEY;
        cache.set_external_badge_url(pro, &Arc::from("https://pro"));
        cache.add_external_badge_assignment("viewer", pro);
        let mut bttv = ProviderBadgeBatch::default();
        bttv.by_login.insert(
            "viewer".to_string(),
            smallvec::smallvec![Arc::from("bttv:developer")],
        );
        assert!(cache.publish_external_badges(vec![(ExternalSource::Bttv, bttv)]));
        assert_eq!(badges(&cache, "1"), ["bttv:developer", pro]);
        cache.publish_external_badges(vec![(ExternalSource::Bttv, ProviderBadgeBatch::default())]);
        assert_eq!(badges(&cache, "1"), [pro]);
        assert!(cache.external_badge_urls.contains_key(pro));
    }

    #[test]
    fn only_missing_or_failed_providers_are_claimed() {
        use ExternalSource::{Bttv, Chatsen, Ffz};
        let sources = ExternalSources::default();
        assert_eq!(
            sources.claim(Claim::Due, [Ffz, Chatsen], TTL),
            [Ffz, Chatsen]
        );
        // One switched on meanwhile does not wait for those in flight.
        assert_eq!(sources.claim(Claim::Due, [Ffz, Bttv], TTL), [Bttv]);
        sources.finish(Ffz, true);
        sources.finish(Chatsen, false);
        sources.finish(Bttv, true);
        assert!(sources.any_failed([Ffz, Bttv, Chatsen]));
        assert!(!sources.any_failed([Ffz, Bttv]), "switched off");
        assert_eq!(
            sources.claim(Claim::Failed, [Ffz, Bttv, Chatsen], TTL),
            [Chatsen]
        );
        sources.finish(Chatsen, true);
        assert!(!sources.any_failed([Chatsen]));
        assert!(
            sources
                .claim(Claim::Due, [Ffz, Bttv, Chatsen], TTL)
                .is_empty()
        );
        assert_eq!(sources.claim(Claim::Due, [Ffz], Duration::ZERO), [Ffz]);
    }

    #[test]
    fn a_hanging_provider_does_not_hold_back_the_rest() {
        use ExternalSource::{Chatsen, Ffz};
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let cache = TwitchBadgeCache::new();
        let published = std::cell::RefCell::new(Vec::new());
        runtime.block_on(async {
            let fetches = [
                (Ffz, Duration::ZERO),
                (Chatsen, EARLY_PUBLISH_AFTER + Duration::from_millis(200)),
            ]
            .into_iter()
            .map(|(source, delay)| async move {
                tokio::time::sleep(delay).await;
                let key = if source == Ffz {
                    "ffz:supporter"
                } else {
                    "chatsen:dev"
                };
                (source, Ok(batch(&[("1", key)])))
            })
            .collect::<FuturesUnordered<_>>();
            cache
                .publish_as_loaded(Box::pin(fetches), || {
                    published.borrow_mut().push(badges(&cache, "1"));
                })
                .await;
        });
        assert_eq!(
            published.into_inner(),
            [vec!["ffz:supporter"], vec!["ffz:supporter", "chatsen:dev"]]
        );
    }
}
