//! Echo Logo Component
//!
//! Renders the lightweight, reactive Echo logo with situation-aware coloring
//! and scene-only `TimedTransformation` pulses (no view re-render loops). Only
//! moods that ask for attention pulse: a running pulse presents the window for
//! as long as it is on screen, so the resting moods hold still.
//! Uses SVG asset with `currentColor`, colored via `text_color`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::*;

use crate::backend::ConnectionStatus;
use crate::theme::colors;

/// Max scene-present FPS for connectivity and mention pulses.
const PULSE_MAX_FPS: f32 = 20.0;

/// Visual mood for the Echo logo, prioritized from most urgent to calm idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogoContext {
    pub has_mentions_or_whispers: bool,
    pub streamer_mode_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogoMood {
    Disconnected,
    Reconnecting,
    Attention,
    StreamerMode,
    ConnectedIdle,
}

impl LogoMood {
    fn resolve(status: &ConnectionStatus, ctx: LogoContext) -> Self {
        match status {
            ConnectionStatus::Disconnected => Self::Disconnected,
            ConnectionStatus::Reconnecting => Self::Reconnecting,
            ConnectionStatus::Connected => {
                if ctx.has_mentions_or_whispers {
                    Self::Attention
                } else if ctx.streamer_mode_active {
                    Self::StreamerMode
                } else {
                    Self::ConnectedIdle
                }
            }
        }
    }

    fn color(self) -> Hsla {
        match self {
            Self::Disconnected => colors::signal_red(),
            Self::Reconnecting => colors::warning(),
            Self::Attention => colors::accent(),
            Self::StreamerMode => colors::twitch_purple(),
            Self::ConnectedIdle => {
                // Subtle, deterministic ambient tint shift across 45-second
                // windows whenever the top bar naturally repaints—gives a
                // lively feel with zero extra timers or background tasks.
                let bucket = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| (d.as_secs() / 45) % 4)
                    .unwrap_or(0);
                let base = colors::interactive_foreground();
                match bucket {
                    0 => base.blend(colors::accent().opacity(0.35)),
                    1 => colors::accent(),
                    2 => base.blend(colors::twitch_purple().opacity(0.45)),
                    _ => base.blend(colors::accent_hover().opacity(0.40)),
                }
            }
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Self::Disconnected => "echo-logo-disconnected",
            Self::Reconnecting => "echo-logo-reconnecting",
            Self::Attention => "echo-logo-attention",
            Self::StreamerMode => "echo-logo-streamer",
            Self::ConnectedIdle => "echo-logo-idle",
        }
    }

    /// Period and lowest opacity of the mood's pulse, or `None` for the resting
    /// moods, which draw at full opacity and need no frames.
    fn pulse(self) -> Option<(Duration, f32)> {
        match self {
            Self::Disconnected => Some((Duration::from_millis(1500), 0.30)),
            Self::Reconnecting => Some((Duration::from_millis(2000), 0.40)),
            Self::Attention => Some((Duration::from_millis(1600), 0.52)),
            Self::StreamerMode | Self::ConnectedIdle => None,
        }
    }
}

/// Render the Echo logo SVG with situation-aware coloring and lightweight
/// scene-only animation (no view re-renders).
pub fn render_logo(
    connection_status: &ConnectionStatus,
    context: LogoContext,
    size: f32,
    reduce_motion: bool,
) -> AnyElement {
    let mood = LogoMood::resolve(connection_status, context);
    let color = mood.color();

    let svg = svg()
        .path("icons/echo-logo.svg")
        .size(px(size))
        .text_color(color);
    let logo_element = match mood.pulse() {
        Some((period, min_opacity)) if !reduce_motion => svg.with_timed_transformation(
            TimedTransformation::new(period)
                .from(Transformation::alpha(1.0))
                .to(Transformation::alpha(min_opacity))
                .alternate()
                .with_max_fps(PULSE_MAX_FPS),
        ),
        Some((_, min_opacity)) => {
            svg.with_transformation(Transformation::alpha((1.0 + min_opacity) / 2.0))
        }
        None => svg,
    };

    div()
        .id(mood.element_id())
        .relative()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .child(logo_element)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn mood(status: ConnectionStatus, mentions: bool, streamer: bool) -> LogoMood {
        LogoMood::resolve(
            &status,
            LogoContext {
                has_mentions_or_whispers: mentions,
                streamer_mode_active: streamer,
            },
        )
    }

    #[test]
    fn connected_logo_holds_still_until_something_needs_attention() {
        for streamer in [false, true] {
            let resting = mood(ConnectionStatus::Connected, false, streamer);
            assert_eq!(resting.pulse(), None, "{resting:?}");
        }
        assert!(
            mood(ConnectionStatus::Connected, true, false)
                .pulse()
                .is_some()
        );
        for status in [
            ConnectionStatus::Disconnected,
            ConnectionStatus::Reconnecting,
        ] {
            assert!(mood(status, false, false).pulse().is_some());
        }
    }
}
