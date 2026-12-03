//! Echo Logo Component
//!
//! Renders the lightweight, reactive Echo logo with situation-aware coloring
//! and scene-only `TimedTransformation` pulses (no view re-render loops).
//! Uses SVG asset with `currentColor`, colored via `text_color`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::*;

use crate::backend::ConnectionStatus;
use crate::theme::colors;

/// Max scene-present FPS for urgent connectivity/mention pulses.
const PULSE_MAX_FPS: f32 = 20.0;
/// Ultra-lightweight max scene-present FPS for calm ambient idle breathing.
const AMBIENT_MAX_FPS: f32 = 10.0;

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

    fn timing(self) -> (&'static str, Duration, f32, f32) {
        match self {
            Self::Disconnected => (
                "echo-logo-disconnected",
                Duration::from_millis(1500),
                0.30,
                PULSE_MAX_FPS,
            ),
            Self::Reconnecting => (
                "echo-logo-reconnecting",
                Duration::from_millis(2000),
                0.40,
                PULSE_MAX_FPS,
            ),
            Self::Attention => (
                "echo-logo-attention",
                Duration::from_millis(1600),
                0.52,
                PULSE_MAX_FPS,
            ),
            Self::StreamerMode => (
                "echo-logo-streamer",
                Duration::from_millis(4200),
                0.72,
                AMBIENT_MAX_FPS,
            ),
            Self::ConnectedIdle => (
                "echo-logo-idle",
                Duration::from_millis(5600),
                0.76,
                AMBIENT_MAX_FPS,
            ),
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
    let (id, period, min_opacity, max_fps) = mood.timing();

    let svg = svg().path("icons/echo-logo.svg");
    let logo_element = if reduce_motion {
        let resting = match mood {
            LogoMood::ConnectedIdle | LogoMood::StreamerMode => 1.0,
            _ => (1.0 + min_opacity) / 2.0,
        };
        svg.size(px(size))
            .text_color(color)
            .with_transformation(Transformation::alpha(resting))
    } else {
        let pulse = TimedTransformation::new(period)
            .from(Transformation::alpha(1.0))
            .to(Transformation::alpha(min_opacity))
            .alternate()
            .with_max_fps(max_fps);
        svg.size(px(size))
            .text_color(color)
            .with_timed_transformation(pulse)
    };

    div()
        .id(id)
        .relative()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .child(logo_element)
        .into_any_element()
}
