//! Echo `ChatMessage` adapter for message search.

pub use super::search_core::{SearchMessage, compile_search_query, compile_search_query_with_case};

use super::models::ChatMessage;
use super::slots::{ResolvedSlot, SlotResolver};
use crate::backend::lock_utils::RwLockExt;
use rustc_hash::{FxHashMap, FxHashSet};
use std::borrow::Cow;
use std::sync::{LazyLock, RwLock};

/// Matching message IDs by channel, for the scroll-map markers.
pub type SearchMarkerIds = FxHashMap<String, FxHashSet<String>>;

#[derive(Default)]
struct ActiveSearchMarkers {
    version: u64,
    by_channel: SearchMarkerIds,
}

impl ActiveSearchMarkers {
    /// A new version makes every visible scroll map classify its rows again,
    /// so an unchanged set keeps the current one.
    fn replace(&mut self, next: SearchMarkerIds) {
        if self.by_channel != next {
            self.by_channel = next;
            self.version = self.version.wrapping_add(1);
        }
    }

    /// The matches a split of `channel` holds. Mentions lists rows of every
    /// channel, each kept here under its own.
    fn ids_for(&self, channel: &str) -> FxHashSet<String> {
        if echo_core::channel_identity::is_mentions_channel(channel) {
            return self.by_channel.values().flatten().cloned().collect();
        }
        self.by_channel.get(channel).cloned().unwrap_or_default()
    }
}

static ACTIVE_SEARCH_MARKERS: LazyLock<RwLock<ActiveSearchMarkers>> =
    LazyLock::new(|| RwLock::new(ActiveSearchMarkers::default()));

/// The scroll-map markers for a set of search results.
pub fn search_marker_ids(results: &[ChatMessage]) -> SearchMarkerIds {
    let mut by_channel = SearchMarkerIds::default();
    for msg in results {
        by_channel
            .entry(msg.channel.to_string())
            .or_default()
            .insert(msg.id.to_string());
    }
    by_channel
}

/// Replace the active search-result marker set shown in chat scroll maps.
///
/// Search results are retained after the modal closes so the user can still see
/// where the last search matched while navigating the landed channel.
pub fn set_active_search_markers(markers: SearchMarkerIds) {
    ACTIVE_SEARCH_MARKERS.write_or_recover().replace(markers);
}

/// Clear active search-result markers from chat scroll maps.
pub fn clear_active_search_markers() {
    set_active_search_markers(SearchMarkerIds::default());
}

/// Monotonic version for active search-result scroll-map markers.
pub fn active_search_markers_version() -> u64 {
    ACTIVE_SEARCH_MARKERS.read_or_recover().version
}

/// Snapshot active search-result message IDs for the rows of one channel.
pub fn active_search_marker_ids(channel: &str) -> FxHashSet<String> {
    ACTIVE_SEARCH_MARKERS.read_or_recover().ids_for(channel)
}

pub fn resolved_search_text(msg: &ChatMessage) -> Option<String> {
    if msg.flags.is_system || msg.slots.is_empty() {
        return None;
    }

    let resolver = SlotResolver::new(msg.channel.as_ref());
    let text = msg
        .slots
        .iter()
        .map(|slot| match resolver.resolve(slot) {
            ResolvedSlot::Text(text) => text.to_string(),
            ResolvedSlot::Emote(emote) => emote.name.to_string(),
            ResolvedSlot::Url { url, .. } => url.to_string(),
            ResolvedSlot::Mention(username) => format!("@{}", username),
            ResolvedSlot::Emoji { emoji, .. } => emoji.to_string(),
            ResolvedSlot::TwitchGif { alt_text, .. } => alt_text.to_string(),
            ResolvedSlot::Cheermote(cheer) => cheer.text.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ");

    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Root search adapter that preserves resolver-backed searchable text while
/// delegating every other predicate to the canonical core message model.
pub struct ResolvedSearchMessage<'a> {
    message: &'a ChatMessage,
    searchable_text: Option<String>,
}

impl<'a> ResolvedSearchMessage<'a> {
    pub fn new(message: &'a ChatMessage) -> Self {
        Self {
            message,
            searchable_text: resolved_search_text(message),
        }
    }
}

impl SearchMessage for ResolvedSearchMessage<'_> {
    fn content(&self) -> &str {
        self.message.content()
    }

    fn searchable_text(&self) -> Option<Cow<'_, str>> {
        self.searchable_text.as_deref().map(Cow::Borrowed)
    }

    fn sender(&self) -> &str {
        self.message.sender()
    }

    fn display_name(&self) -> &str {
        self.message.display_name()
    }

    fn channel(&self) -> &str {
        self.message.channel()
    }

    fn has_link(&self) -> bool {
        self.message.has_link()
    }

    fn has_emote(&self) -> bool {
        self.message.has_emote()
    }

    fn has_emoji(&self) -> bool {
        self.message.has_emoji()
    }

    fn has_mention(&self) -> bool {
        self.message.has_mention()
    }

    fn has_any_badge(&self) -> bool {
        self.message.has_any_badge()
    }

    fn has_badge(&self, badge: &str) -> bool {
        self.message.has_badge(badge)
    }

    fn has_subtier(&self, tier: &str) -> bool {
        self.message.has_subtier(tier)
    }

    fn has_type(&self, value: &str) -> bool {
        self.message.has_type(value)
    }

    fn client_origin(&self) -> Option<&str> {
        self.message.client_origin()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn markers(ids: &[&str]) -> SearchMarkerIds {
        SearchMarkerIds::from_iter([(
            "chan".to_string(),
            ids.iter().map(|id| id.to_string()).collect(),
        )])
    }

    #[test]
    fn marker_version_moves_only_when_the_matches_change() {
        let mut active = ActiveSearchMarkers::default();
        active.replace(SearchMarkerIds::default());
        assert_eq!(active.version, 0);

        active.replace(markers(&["a", "b"]));
        assert_eq!(active.version, 1);
        active.replace(markers(&["b", "a"]));
        assert_eq!(active.version, 1);

        active.replace(markers(&["a"]));
        assert_eq!(active.version, 2);
        active.replace(SearchMarkerIds::default());
        assert_eq!(active.version, 3);
    }

    #[test]
    fn a_list_of_mentions_marks_the_matches_of_every_channel() {
        let ids =
            |ids: &[&str]| -> FxHashSet<String> { ids.iter().map(|id| id.to_string()).collect() };
        let row = |id: &str, channel: &str| ChatMessage {
            id: id.into(),
            channel: channel.into(),
            ..Default::default()
        };
        let mut active = ActiveSearchMarkers::default();
        active.replace(search_marker_ids(&[row("a", "luna"), row("b", "alice")]));
        assert_eq!(active.ids_for("luna"), ids(&["a"]));
        assert_eq!(active.ids_for("mentions"), ids(&[]));
        assert_eq!(
            active.ids_for(echo_core::channel_identity::MENTIONS_CHANNEL),
            ids(&["a", "b"])
        );
    }
}
