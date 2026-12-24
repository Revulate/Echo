//! Streamer Overlay Window
//!
//! Borderless, transparent overlay window for streamers to monitor chat while gaming.
//!
//! Features:
//! - The channel's real chat rows over a see-through background
//! - Removed messages never stay readable, whatever the split setting is
//! - Click-through mode (passthrough) on supported platforms
//! - Minimal "ghost" mode with a lighter backdrop for readability
//! - Persisted window position and size
//! - Smart idle fade with configurable timing and opacity

mod window;

pub use window::*;
