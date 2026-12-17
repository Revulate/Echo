//! Colour values, alpha modes and colour text parsing.

use gpui::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ColorValue {
    red: u8,
    green: u8,
    blue: u8,
    pub(super) alpha: u8,
}

impl ColorValue {
    const OPAQUE_FALLBACK: Self = Self {
        red: 124,
        green: 58,
        blue: 237,
        alpha: 255,
    };

    pub(super) fn from_persisted(value: &str, mode: ColorAlphaMode) -> Option<Self> {
        let (red, green, blue, alpha) = crate::backend::settings::hex_to_rgba(value)?;
        Some(Self {
            red,
            green,
            blue,
            alpha: alpha.unwrap_or_else(|| mode.default_alpha()),
        })
    }

    pub(super) fn from_text(value: &str, mode: ColorAlphaMode) -> Option<Self> {
        let value = value.trim();
        if let Some(parsed) = parse_css_rgba(value) {
            return Some(Self {
                alpha: if mode.allows_alpha() {
                    parsed.alpha
                } else {
                    255
                },
                ..parsed
            });
        }

        Self::from_persisted(value, mode).map(|mut parsed| {
            if !mode.allows_alpha() {
                parsed.alpha = 255;
            }
            parsed
        })
    }

    pub(super) fn to_hsla(self) -> Hsla {
        let (hue, saturation, value) = self.to_hsv();
        hsv_to_hsla(hue, saturation, value, self.alpha)
    }

    pub(super) fn to_hsv(self) -> (f32, f32, f32) {
        let red = self.red as f32 / 255.0;
        let green = self.green as f32 / 255.0;
        let blue = self.blue as f32 / 255.0;
        let max = red.max(green).max(blue);
        let min = red.min(green).min(blue);
        let delta = max - min;

        let hue = if delta <= f32::EPSILON {
            0.0
        } else if (max - red).abs() <= f32::EPSILON {
            ((green - blue) / delta).rem_euclid(6.0) / 6.0
        } else if (max - green).abs() <= f32::EPSILON {
            ((blue - red) / delta + 2.0) / 6.0
        } else {
            ((red - green) / delta + 4.0) / 6.0
        };

        let saturation = if max <= f32::EPSILON {
            0.0
        } else {
            delta / max
        };
        (hue, saturation, max)
    }

    pub(super) fn from_hsv(hue: f32, saturation: f32, value: f32, alpha: u8) -> Self {
        let hue = hue.rem_euclid(1.0) * 6.0;
        let saturation = saturation.clamp(0.0, 1.0);
        let value = value.clamp(0.0, 1.0);
        let chroma = value * saturation;
        let secondary = chroma * (1.0 - ((hue.rem_euclid(2.0)) - 1.0).abs());
        let match_value = value - chroma;
        let (red, green, blue) = match hue.floor() as i32 {
            0 => (chroma, secondary, 0.0),
            1 => (secondary, chroma, 0.0),
            2 => (0.0, chroma, secondary),
            3 => (0.0, secondary, chroma),
            4 => (secondary, 0.0, chroma),
            _ => (chroma, 0.0, secondary),
        };

        Self {
            red: ((red + match_value) * 255.0).round() as u8,
            green: ((green + match_value) * 255.0).round() as u8,
            blue: ((blue + match_value) * 255.0).round() as u8,
            alpha,
        }
    }

    pub(super) fn to_hex(self, mode: ColorAlphaMode) -> String {
        if mode.allows_alpha() {
            format!(
                "#{:02X}{:02X}{:02X}{:02X}",
                self.alpha, self.red, self.green, self.blue
            )
        } else {
            format!("#{:02X}{:02X}{:02X}", self.red, self.green, self.blue)
        }
    }

    pub(super) fn to_rgb_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.red, self.green, self.blue)
    }
}

/// Whether a color target consumes an alpha channel.
///
/// Theme palettes and accent resolution are intentionally opaque today. In
/// contrast, message highlights honor `#AARRGGBB` values, so their picker
/// exposes a real alpha control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorAlphaMode {
    Opaque,
    Highlight { default_alpha: u8 },
}

pub fn setting_colors_match(left: &str, right: &str, mode: ColorAlphaMode) -> bool {
    match (
        ColorValue::from_persisted(left.trim(), mode),
        ColorValue::from_persisted(right.trim(), mode),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => left.trim().eq_ignore_ascii_case(right.trim()),
    }
}

impl ColorAlphaMode {
    pub(super) fn allows_alpha(self) -> bool {
        matches!(self, Self::Highlight { .. })
    }

    pub(super) fn default_alpha(self) -> u8 {
        match self {
            Self::Opaque => 255,
            Self::Highlight { default_alpha } => default_alpha,
        }
    }
}

pub(super) fn default_editor_color(value: Option<&str>, mode: ColorAlphaMode) -> ColorValue {
    value
        .and_then(|value| ColorValue::from_text(value, mode))
        .unwrap_or_else(|| ColorValue {
            alpha: mode.default_alpha(),
            ..ColorValue::OPAQUE_FALLBACK
        })
}

pub(super) fn color_text_has_explicit_alpha(value: &str) -> bool {
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("rgba(") {
        return true;
    }
    let hex = value.strip_prefix('#').unwrap_or(value);
    hex.len() == 8 && hex.chars().all(|character| character.is_ascii_hexdigit())
}

fn parse_css_rgba(value: &str) -> Option<ColorValue> {
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    let (name, inner) = if let Some(inner) = lower.strip_prefix("rgba(") {
        ("rgba", inner.strip_suffix(')')?)
    } else {
        let inner = lower.strip_prefix("rgb(")?;
        ("rgb", inner.strip_suffix(')')?)
    };
    let parts = inner.split(',').map(str::trim).collect::<Vec<_>>();
    if (name == "rgb" && parts.len() != 3) || (name == "rgba" && parts.len() != 4) {
        return None;
    }
    let red = parse_rgb_channel(parts[0])?;
    let green = parse_rgb_channel(parts[1])?;
    let blue = parse_rgb_channel(parts[2])?;
    let alpha = if name == "rgba" {
        parse_alpha_channel(parts[3])?
    } else {
        255
    };
    Some(ColorValue {
        red,
        green,
        blue,
        alpha,
    })
}

fn parse_rgb_channel(value: &str) -> Option<u8> {
    if let Some(percent) = value.strip_suffix('%') {
        let percent = percent.trim().parse::<f32>().ok()?;
        return (0.0..=100.0)
            .contains(&percent)
            .then(|| (percent * 2.55).round() as u8);
    }
    let channel = value.parse::<f32>().ok()?;
    (0.0..=255.0)
        .contains(&channel)
        .then(|| channel.round() as u8)
}

fn parse_alpha_channel(value: &str) -> Option<u8> {
    if let Some(percent) = value.strip_suffix('%') {
        let percent = percent.trim().parse::<f32>().ok()?;
        return (0.0..=100.0)
            .contains(&percent)
            .then(|| (percent * 2.55).round() as u8);
    }
    let alpha = value.parse::<f32>().ok()?;
    if (0.0..=1.0).contains(&alpha) {
        Some((alpha * 255.0).round() as u8)
    } else {
        (0.0..=255.0).contains(&alpha).then(|| alpha.round() as u8)
    }
}

fn hsv_to_hsla(hue: f32, saturation: f32, value: f32, alpha: u8) -> Hsla {
    let lightness = value * (1.0 - saturation / 2.0);
    let hsl_saturation = if lightness <= f32::EPSILON || lightness >= 1.0 - f32::EPSILON {
        0.0
    } else {
        (value - lightness) / lightness.min(1.0 - lightness)
    };
    hsla(
        hue.rem_euclid(1.0),
        hsl_saturation.clamp(0.0, 1.0),
        lightness.clamp(0.0, 1.0),
        alpha as f32 / 255.0,
    )
}
