//! Compatibility facade for channel lifecycle management.
//!
//! The lifecycle state machine is GPUI-free and lives in `echo-core`; the
//! process-global manager stays here.

use std::sync::LazyLock;

pub use echo_core::channel_lifecycle::*;

static CHANNEL_LIFECYCLE: LazyLock<ChannelLifecycleManager> =
    LazyLock::new(ChannelLifecycleManager::new);

/// Get the global channel lifecycle manager
pub fn get_lifecycle_manager() -> &'static ChannelLifecycleManager {
    &CHANNEL_LIFECYCLE
}
