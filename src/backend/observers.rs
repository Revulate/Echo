//! Compatibility facade for the channel observer system.

pub use echo_core::observers::*;

/// Tell the views of `channel` that badges or names in its rows look different
/// now, and an open Mentions split, which shows rows of any channel.
pub fn notify_decorations_changed(channel: &str, event: ChannelEvent) {
    notify_mentions_decorations_changed(event.clone());
    get_observer_registry().notify(channel, event);
}

/// The Mentions split's share of [`notify_decorations_changed`], for a change
/// reported to several channels at once.
pub fn notify_mentions_decorations_changed(event: ChannelEvent) {
    get_observer_registry().notify(echo_core::channel_identity::MENTIONS_CHANNEL, event);
}
