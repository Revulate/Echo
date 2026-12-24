//! Opt-in post-send Twitch username color cycler using official Helix
//! `PUT https://api.twitch.tv/helix/chat/color`, strictly rate-limited.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::backend::twitch_api::{HelixAuthExt, TWITCH_HTTP_CLIENT, send_helix_idempotent};

const MIN_CYCLE_INTERVAL_MS: u64 = 1_200;

/// Standard Twitch named colors accepted by `PUT /helix/chat/color` for all accounts.
pub const DEFAULT_TWITCH_COLORS: &[&str] = &[
    "blue",
    "blue_violet",
    "cadet_blue",
    "chocolate",
    "coral",
    "dodger_blue",
    "firebrick",
    "golden_rod",
    "green",
    "hot_pink",
    "orange_red",
    "red",
    "sea_green",
    "spring_green",
    "yellow_green",
];

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChatColorCycleMode {
    #[default]
    Sequential,
    Random,
    Rainbow,
}

impl ChatColorCycleMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::Random => "random",
            Self::Rainbow => "rainbow",
        }
    }

    pub fn from_str_value(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "random" => Self::Random,
            "rainbow" => Self::Rainbow,
            _ => Self::Sequential,
        }
    }
}

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
static LAST_CYCLE_MS: AtomicU64 = AtomicU64::new(0);
static NEXT_INDEX: AtomicUsize = AtomicUsize::new(0);
static RAINBOW_STEP: AtomicUsize = AtomicUsize::new(0);

/// The credential generation Twitch refused the color scope for. Requests stop
/// until a login or account switch replaces it.
static SCOPE_REJECTED_GENERATION: AtomicU64 = AtomicU64::new(u64::MAX);

fn next_color(mode: ChatColorCycleMode, custom_palette: &[String]) -> String {
    match mode {
        ChatColorCycleMode::Rainbow => {
            let step = RAINBOW_STEP.fetch_add(1, Ordering::Relaxed);
            let hue = ((step * 24) % 360) as f32;
            hsl_to_hex(hue, 0.82, 0.58)
        }
        ChatColorCycleMode::Sequential => {
            let palette = effective_palette(custom_palette);
            let idx = NEXT_INDEX.fetch_add(1, Ordering::Relaxed) % palette.len();
            palette[idx].clone()
        }
        ChatColorCycleMode::Random => {
            let palette = effective_palette(custom_palette);
            let seed = EPOCH.elapsed().as_nanos() as usize
                ^ NEXT_INDEX
                    .fetch_add(1, Ordering::Relaxed)
                    .wrapping_mul(2654435761);
            palette[seed % palette.len()].clone()
        }
    }
}

fn effective_palette(custom_palette: &[String]) -> Vec<String> {
    let valid: Vec<String> = custom_palette
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if valid.is_empty() {
        DEFAULT_TWITCH_COLORS
            .iter()
            .map(|c| (*c).to_string())
            .collect()
    } else {
        valid
    }
}

fn hsl_to_hex(h: f32, s: f32, l: f32) -> String {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h as u32) / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    format!("#{:02X}{:02X}{:02X}", to_u8(r), to_u8(g), to_u8(b))
}

/// Schedule a rate-limited Helix chat color update after sending a chat message.
pub fn on_chat_message_sent() {
    if !crate::backend::settings::get_chat_color_cycle_enabled()
        || crate::backend::settings::get_anonymous_mode()
    {
        return;
    }
    let credential_generation = crate::backend::auth::credential_generation();
    if SCOPE_REJECTED_GENERATION.load(Ordering::Relaxed) == credential_generation {
        return;
    }

    let now_ms = EPOCH.elapsed().as_millis() as u64 + 1;
    let prev = LAST_CYCLE_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < MIN_CYCLE_INTERVAL_MS {
        return;
    }
    if LAST_CYCLE_MS
        .compare_exchange(prev, now_ms, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    let mode = crate::backend::settings::get_chat_color_cycle_mode();
    let palette = crate::backend::settings::get_chat_color_cycle_palette();
    let color = next_color(mode, &palette);

    crate::backend::bridge::get_runtime().spawn(async move {
        // Small post-send pause so the sent message finishes before rotating color.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let Some(token) = crate::backend::settings::get_token() else {
            return;
        };
        let Some(username) =
            crate::backend::settings::get_username().filter(|name| !name.trim().is_empty())
        else {
            return;
        };
        let Ok(user_id) = crate::backend::twitch_api::get_user_id_cached(&username).await else {
            return;
        };
        let body = serde_json::json!({
            "user_id": user_id,
            "color": color,
        });
        let response = send_helix_idempotent(&token, |token| {
            TWITCH_HTTP_CLIENT
                .put("https://api.twitch.tv/helix/chat/color")
                .helix_auth(token)
                .json(&body)
        })
        .await;
        match response {
            Ok(response) if response.status().is_success() => {}
            Ok(response) => {
                let status = response.status();
                let text = crate::backend::http::error_body(response).await;
                match crate::backend::auth::missing_scope_advice(status.as_u16(), &text) {
                    Some(advice) => stop_until_next_login(credential_generation, advice),
                    None => {
                        crate::log_net!(debug, "Name color cycling was rejected ({})", status)
                    }
                }
            }
            Err(error) => crate::log_net!(
                debug,
                "Name color cycling request failed: {}",
                crate::backend::http::error_kind(&error)
            ),
        }
    });
}

/// Stop cycling for the login that lacks the scope, telling the user once.
fn stop_until_next_login(credential_generation: u64, advice: &str) {
    if SCOPE_REJECTED_GENERATION.swap(credential_generation, Ordering::Relaxed)
        == credential_generation
    {
        return;
    }
    crate::log_net!(
        warn,
        "Name color cycling stopped: the login lacks the scope"
    );
    crate::backend::push_ui_action(crate::backend::UiAction::ShowWarningToast {
        message: "Name color cycling stopped".to_string(),
        detail: Some(format!("Echo cannot change your name color: {advice}")),
    });
}
